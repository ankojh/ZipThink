//! H05: workload policy revisions, activation and rollback.

use std::{
    collections::BTreeSet,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};
use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
use tempfile::TempDir;
use tokio::sync::Semaphore;
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{
    Clock, InstallationConfig, Limit, LimitScope, Operation, ProjectId, builtin_registry,
    policy::Usd,
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::Transport;
use zipthink_runtime::Coordinator;
use zipthink_server::{
    Authenticator, Controls, ControlsParts, Gateway, MAX_CONCURRENT_CALLS, MESSAGES_PATH, Messages,
    MessagesParts, Planner, Policies, Shutdown, SystemClock, bind, control_api, messages_routes,
};
use zipthink_store::{CaptureSettings, ContentStore, Persistence, SqliteStore, resolve};
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const KEY: &str = "zt-test-project-key-0123456789";
const PRICES: &str = r#"{"version":"synthetic-both","synthetic":true,"rows":[
    {"connection":"mock","model":"mock-small","currency":"USD","tier":"standard","location":"global","effective_from":"2026-01-01","per_mtok":{"input":"2","cache_read":"1","cache_write":"3","output":"5"}},
    {"connection":"mock","model":"mock-small","currency":"USD","tier":"standard","location":"us","effective_from":"2026-01-01","per_mtok":{"input":"2","cache_read":"1","cache_write":"3","output":"5"}}]}"#;
const STREAM: &str = include_str!("../../../fixtures/anthropic/sse/message.sse");
const SECRET: &str = "sk-heron-7-do-not-repeat";
const ANSWER: &[(u64, &str)] = &[(
    0,
    r#"{"type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":7,"output_tokens":7}}"#,
)];

fn project() -> ProjectId {
    ProjectId::new("prj_test").unwrap()
}

/// An installation in active mode that keeps content, with or without the
/// helper connection.
fn config(upstream: SocketAddr, helper: bool) -> InstallationConfig {
    let (second, allowed) = if helper {
        let second = format!(
            "  - alias: helper\n    provider: mock\n    base_url: \"http://{upstream}\"\n    \
             auth: {{kind: none}}\n    models: [mock-helper]\n"
        );
        (second, "mock, helper")
    } else {
        (String::new(), "mock")
    };
    let yaml = format!(
        r#"
version: 1
project: prj_test
selected: mock
connections:
  - alias: mock
    provider: mock
    base_url: "http://{upstream}"
    auth: {{kind: none}}
    models: [mock-small]
{second}policy:
  version: 1
  mode: active
  strategy: adaptive
  models: {{allowed: [mock-small, mock-helper, mock-ghost]}}
  limits:
    deadline_ms: 30000
    max_spend_usd: "1"
  privacy:
    capture_content: true
    allowed_connections: [{allowed}]
"#
    );
    InstallationConfig::from_yaml(yaml.as_bytes()).unwrap()
}

struct Harness {
    addr: String,
    store: Arc<SqliteStore>,
    content: Arc<ContentStore>,
    ledger: Ledger,
    script: Arc<Script>,
    upstream_clock: FakeClock,
    upstream: MockServer,
    viewer: Arc<AtomicBool>,
    data: PathBuf,
    _directory: TempDir,
}

impl Harness {
    /// Starts a gateway on the same data, as a restart would.
    async fn gateway(&self, config: &InstallationConfig) -> String {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
        let registry = builtin_registry().unwrap();
        let prices = RateSheet::parse(PRICES).unwrap();
        let planner = Planner::new(config, registry.clone(), prices, "mock", clock.clone());
        let policies = Policies::open(config, registry, self.store.clone(), clock.clone());
        let viewer = self.viewer.clone();
        let controls = Controls::open(ControlsParts {
            project: project(),
            policy: config.effective_policy().clone(),
            planner: planner.unwrap(),
            store: Some(self.store.clone()),
            clock: clock.clone(),
        })
        .await
        .with_policies(Arc::new(policies.await.unwrap()))
        .with_operations(move |_| match viewer.load(Ordering::SeqCst) {
            true => BTreeSet::from([Operation::Run]),
            false => BTreeSet::from([Operation::Run, Operation::ManagePolicies]),
        });
        let controls = Arc::new(controls);
        let transport = Transport::new(config.connection("mock").unwrap(), Arc::new(|_| None));
        let messages = Messages::controlled(
            MessagesParts {
                coordinator: Coordinator::new(clock.clone(), Some(self.ledger.clone())),
                store: self.store.clone(),
                capture: Some(self.content.clone()),
                transport: Some(transport.unwrap()),
                provider: "mock".into(),
                prices: RateSheet::parse(PRICES).unwrap(),
                price_connection: "mock".into(),
                policy: config.effective_policy().policy().clone(),
                registry: builtin_registry().unwrap(),
                sink: None,
                clock,
                permits: Arc::new(Semaphore::new(MAX_CONCURRENT_CALLS)),
            },
            controls.clone(),
        );
        let auth = Authenticator::new(project(), Arc::new(FakeClock::new()));
        let auth = Arc::new(auth.with_project_key(KEY).unwrap());
        let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let addr = listener.addr().to_string();
        let gateway = Gateway::new(auth)
            .native_routes(messages_routes(messages))
            .local_routes(control_api(controls));
        tokio::spawn(gateway.serve(listener, Shutdown::new()));
        addr
    }

    async fn database(&self) -> SqliteConnection {
        let database = SqliteConnectOptions::new().filename(self.data.join("zipthink.db"));
        SqliteConnection::connect_with(&database).await.unwrap()
    }

    async fn count(&self, sql: &'static str) -> i64 {
        let mut database = self.database().await;
        sqlx::query_scalar(sql)
            .fetch_one(&mut database)
            .await
            .unwrap()
    }

    /// The policy revision each run recorded, oldest first.
    async fn routes(&self) -> Vec<String> {
        let mut database = self.database().await;
        sqlx::query_scalar("SELECT policy_revision FROM run_routes ORDER BY rowid")
            .fetch_all(&mut database)
            .await
            .unwrap()
    }
}

/// A gateway over a mock that answers with each list of `(delay_ms, text)`.
async fn harness(replies: &[&[(u64, &str)]]) -> Harness {
    let steps: Vec<Value> = replies
        .iter()
        .enumerate()
        .map(|(number, chunks)| {
            let kind = if chunks.len() > 1 {
                "text/event-stream"
            } else {
                "application/json"
            };
            let chunks: Vec<Value> = chunks
                .iter()
                .map(|(delay, text)| json!({"delay_ms": delay, "text": text}))
                .collect();
            json!({"id": format!("s{number}"), "method": "POST", "path": "/v1/messages",
                "response": {"headers": {"content-type": kind}, "chunks": chunks}})
        })
        .collect();
    let scenario = json!({"version": 1, "name": "h05", "steps": steps});
    let scenario: Scenario = serde_json::from_value(scenario).unwrap();
    let script = Script::new(scenario).unwrap();
    script.record_requests();
    let upstream_clock = FakeClock::new();
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let upstream = MockServer::bind(script.clone(), Arc::new(upstream_clock.clone()), addr)
        .await
        .unwrap();
    let config = config(upstream.addr(), true);
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let settings = CaptureSettings {
        key_ref: "CONTENT_KEY".into(),
        keys: Arc::new(|_| Some("7a".repeat(32).into())),
        ttl: Duration::from_secs(600),
        secrets: Vec::new(),
    };
    let policy = config.effective_policy().policy();
    let Ok(Persistence::Capture(store, content)) =
        resolve(policy, &data, Some(settings), clock.clone()).await
    else {
        panic!("expected capture")
    };
    let ledger = Ledger::open(store.clone(), clock.clone()).await.unwrap();
    let cap = Limit::Cap(Usd::from_nanos(1_000_000_000).unwrap());
    ledger
        .set_limit(project(), LimitScope::Project, cap)
        .await
        .unwrap();
    let mut harness = Harness {
        addr: String::new(),
        store,
        content,
        ledger,
        script,
        upstream_clock,
        upstream,
        viewer: Arc::default(),
        data,
        _directory: directory,
    };
    harness.addr = harness.gateway(&config).await;
    harness
}

async fn call(
    addr: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let mut all = vec![("x-api-key", KEY)];
    if !headers.iter().any(|(name, _)| *name == "content-type") {
        all.push(("content-type", "application/json"));
    }
    all.extend_from_slice(headers);
    within(async {
        let mut client = LoopbackClient::send_with(addr, method, path, &all, body.as_bytes())
            .await
            .unwrap();
        let mut bytes = Vec::new();
        while let Some(chunk) = client.chunk().await.unwrap() {
            bytes.extend(chunk);
        }
        (client.status(), String::from_utf8(bytes).unwrap())
    })
    .await
}

async fn get(addr: &str, path: &str) -> (u16, Value) {
    let path = format!("/zipthink/v1/policies{path}");
    let (status, text) = call(addr, "GET", &path, &[], "").await;
    (status, serde_json::from_str(&text).unwrap())
}

async fn post(addr: &str, path: &str, kind: &str, body: &str) -> (u16, Value) {
    let path = format!("/zipthink/v1/policies{path}");
    let kind = [("content-type", kind)];
    let (status, text) = call(addr, "POST", &path, &kind, body).await;
    assert!(!text.contains(SECRET), "{text}");
    (status, serde_json::from_str(&text).unwrap())
}

/// Stores a document and gives its revision.
async fn import(addr: &str, id: &str, document: Value) -> String {
    let path = format!("/{id}/revisions");
    let (status, answer) = post(addr, &path, "application/json", &document.to_string()).await;
    assert_eq!(status, 200, "{answer}");
    answer["revision"].as_str().unwrap().to_owned()
}

/// `activate` or `rollback`.
async fn change(
    addr: &str,
    action: &str,
    id: &str,
    revision: &str,
    expected: Option<&str>,
) -> (u16, Value) {
    let body = json!({"revision": revision, "expected_active": expected});
    let path = format!("/{id}/{action}");
    post(addr, &path, "application/json", &body.to_string()).await
}

async fn message(addr: &str, policy: Option<&str>, stream: bool) -> (u16, String) {
    let body = json!({"model": "mock-small", "max_tokens": 64, "stream": stream,
        "messages": [{"role": "user", "content": "Why did the build fail?"}]});
    let headers: Vec<_> = policy.iter().map(|id| ("x-zipthink-policy", *id)).collect();
    call(addr, "POST", MESSAGES_PATH, &headers, &body.to_string()).await
}

fn observing(deadline_ms: u64) -> Value {
    json!({"version": 1, "mode": "observe", "limits": {"deadline_ms": deadline_ms}})
}

#[tokio::test]
async fn test_h05_1() {
    let harness = harness(&[]).await;
    let addr = &harness.addr;
    let json = json!({"version": 1, "mode": "observe",
        "limits": {"max_spend_usd": "0.50", "max_repairs": 0},
        "privacy": {"allowed_connections": ["mock"], "capture_content": false}});
    let yaml = "privacy:\n  capture_content: false\n  allowed_connections: [mock]\n\
                limits: {max_repairs: 0, max_spend_usd: \"0.5\"}\nmode: observe\nversion: 1\n";
    let first = import(addr, "build", json).await;
    let (status, again) = post(addr, "/build/revisions", "application/yaml", yaml).await;
    assert_eq!(
        (status, &again["revision"], &again["created"]),
        (200, &json!(first), &json!(false))
    );
    assert_eq!(change(addr, "activate", "build", &first, None).await.0, 200);

    for (document, reason) in [
        (format!("version: 1\napi_key: {SECRET}\n"), "unknown_key"),
        (
            format!("version: 1\nprivacy: {{allowed_connections: [\"{SECRET}\"]}}\n"),
            "unknown_connection",
        ),
        (
            "version: 1\nmodels: {compressor: mock-unknown}\n".into(),
            "model_not_allowed",
        ),
        // Allowed by name, and no connection serves it.
        (
            "version: 1\nmodels: {compressor: mock-ghost}\n".into(),
            "model_unavailable",
        ),
        (
            "version: 1\nprivacy: {storage: none}\n".into(),
            "set_for_the_whole_installation",
        ),
    ] {
        for action in ["validate", "revisions"] {
            let path = format!("/build/{action}");
            let (status, answer) = post(addr, &path, "application/yaml", &document).await;
            assert_eq!(status, 400, "{document} {answer}");
            let found = answer["error"]["fields"][0]["reason"].as_str().unwrap();
            assert!(found.contains(reason), "{found} {reason}");
        }
    }
    let (_, shown) = get(addr, "/build").await;
    assert_eq!(shown["revisions"].as_array().unwrap().len(), 1);
    assert_eq!(shown["active"], json!(first));
    let stored = "SELECT count(*) FROM policy_revisions WHERE instr(document, 'heron') > 0";
    assert_eq!(harness.count(stored).await, 0);

    // The export holds what was set, and imports as the same revision.
    let (status, exported) = get(addr, "/build/export").await;
    assert_eq!(status, 200);
    assert_eq!(exported["limits"]["max_repairs"], 0);
    assert_eq!(exported["privacy"]["capture_content"], false);
    assert_eq!(import(addr, "build", exported).await, first);

    // Another project's policy is not there, and this needs the permission.
    let mut database = harness.database().await;
    sqlx::query(
        "INSERT INTO policy_revisions VALUES ('prj_other', 'theirs', 'sha256:00', \
         '{\"version\":1}', NULL, 'someone', 'x', 0)",
    )
    .execute(&mut database)
    .await
    .unwrap();
    assert_eq!(get(addr, "/theirs").await.0, 404);
    assert_eq!(get(addr, "/theirs/export?revision=sha256:00").await.0, 404);
    assert_eq!(
        change(addr, "activate", "build", "sha256:00", Some(&first))
            .await
            .0,
        404
    );
    assert_eq!(message(addr, Some("theirs"), false).await.0, 400);
    // H06: a stored, inactive revision can be previewed only by who may manage
    // policies, and no live request can name one.
    let inactive = import(addr, "build", observing(7_000)).await;
    let preview = json!({
        "request": {"model": "mock-small", "max_tokens": 8,
            "messages": [{"role": "user", "content": "hi"}]},
        "options": {"policy": "build", "policy_revision": inactive},
    })
    .to_string();
    let preview_path = "/zipthink/v1/preview";
    let asked = call(addr, "POST", preview_path, &[], &preview).await;
    assert_eq!(asked.0, 200, "{}", asked.1);
    let header = [("x-zipthink-policy-revision", inactive.as_str())];
    let live = call(addr, "POST", MESSAGES_PATH, &header, "{}").await;
    assert_eq!(live.0, 400);
    assert!(live.1.contains("unknown_control"), "{}", live.1);
    harness.viewer.store(true, Ordering::SeqCst);
    assert_eq!(get(addr, "").await.0, 403);
    let asked = call(addr, "POST", preview_path, &[], &preview).await;
    assert_eq!(asked.0, 403, "{}", asked.1);
    let second = change(addr, "activate", "build", &first, Some(&first)).await;
    assert_eq!(second.0, 403);
    assert_eq!(harness.script.sends(), 0);
}

#[tokio::test]
async fn test_h05_2() {
    let harness = harness(&[ANSWER]).await;
    let addr = &harness.addr;
    let a = import(addr, "build", observing(20_000)).await;
    let b = import(addr, "build", observing(10_000)).await;
    let (first, second) = tokio::join!(
        change(addr, "activate", "build", &a, None),
        change(addr, "activate", "build", &b, None),
    );
    let (won, lost) = if first.0 == 200 {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!((won.0, lost.0), (200, 409), "{won:?} {lost:?}");
    assert_eq!(lost.1["active"], won.1["active"]);
    let active = won.1["active"].as_str().unwrap();
    let other = if active == a { &b } else { &a };

    // Active optimization has no approval, inherited or stated. Direct needs
    // none.
    for document in [
        json!({"version": 1}),
        json!({"version": 1, "mode": "active"}),
    ] {
        let revision = import(addr, "build", document).await;
        let (status, answer) = change(addr, "activate", "build", &revision, Some(active)).await;
        assert_eq!(status, 422, "{answer}");
        assert_eq!(
            answer["error"]["fields"][0]["reason"],
            "promotion_not_approved"
        );
    }
    let direct = import(addr, "direct", json!({"version": 1, "strategy": "direct"})).await;
    assert_eq!(
        change(addr, "activate", "direct", &direct, None).await.0,
        200
    );

    // The audit event cannot be written: the pointer does not move either.
    let mut database = harness.database().await;
    sqlx::query(
        "CREATE TRIGGER broken BEFORE INSERT ON policy_events \
         BEGIN SELECT RAISE(ABORT, 'broken'); END",
    )
    .execute(&mut database)
    .await
    .unwrap();
    let (_, before) = get(addr, "/build").await;
    let (status, answer) = change(addr, "activate", "build", other, Some(active)).await;
    assert_eq!(status, 503, "{answer}");
    let (_, after) = get(addr, "/build").await;
    assert_eq!(after, before);
    assert_eq!(after["active"], json!(active));
    assert_eq!(after["history"].as_array().unwrap().len(), 1);
    // Requests still run under it.
    assert_eq!(message(addr, Some("build"), false).await.0, 200);
    assert_eq!(
        json!(harness.routes().await[0]),
        after["history"][0]["effective_revision"]
    );
}

#[tokio::test]
async fn test_h05_3() {
    let (head, tail) = STREAM.split_at(STREAM.find("event: some_future_event").unwrap());
    let held: &[(u64, &str)] = &[(0, head), (1_000, tail)];
    let harness = harness(&[held, ANSWER, ANSWER]).await;
    let addr = harness.addr.clone();
    let mut a_document = observing(20_000);
    a_document["privacy"] = json!({"allowed_connections": ["mock", "helper"]});
    a_document["models"] = json!({"compressor": "mock-helper"});
    let mut b_document = observing(10_000);
    b_document["privacy"] = json!({"allowed_connections": ["mock"], "capture_content": false});
    let a = import(&addr, "build", a_document).await;
    let b = import(&addr, "build", b_document).await;
    // Only a revision that was active can be rolled back to.
    assert_eq!(change(&addr, "activate", "build", &a, None).await.0, 200);
    assert_eq!(
        change(&addr, "rollback", "build", &b, Some(&a)).await.0,
        400
    );
    assert_eq!(
        change(&addr, "activate", "build", &b, Some(&a)).await.0,
        200
    );

    // A run that started under B keeps it while A is restored.
    let target = addr.clone();
    let running = tokio::spawn(async move { message(&target, Some("build"), true).await });
    within(async {
        while harness.script.sends() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let (status, restored) = change(&addr, "rollback", "build", &a, Some(&b)).await;
    assert_eq!(status, 200, "{restored}");
    harness.upstream_clock.advance_to(1_000);
    assert_eq!(within(running).await.unwrap().0, 200);
    // B keeps no content, so none was.
    let content = "SELECT count(*) FROM content";
    assert_eq!(harness.count(content).await, 0);
    let failed = "SELECT count(*) FROM events WHERE reason_code = 'capture_failed'";
    assert_eq!(harness.count(failed).await, 0);
    assert_eq!(message(&addr, Some("build"), false).await.0, 200);
    assert!(harness.count(content).await > 0);

    let (_, shown) = get(&addr, "/build").await;
    let history = shown["history"].as_array().unwrap();
    assert_eq!(history.len(), 3, "{history:?}");
    assert_eq!(history[0]["action"], "rollback");
    assert_eq!(history[0]["audit_id"], restored["audit_id"]);
    assert_eq!(history[0]["previous"], json!(b));
    let used = [
        history[1]["effective_revision"].as_str().unwrap(),
        history[0]["effective_revision"].as_str().unwrap(),
    ];
    assert_eq!(harness.routes().await, used);
    let (_, exported) = get(&addr, &format!("/build/export?revision={a}")).await;
    let text = exported.to_string();
    assert!(!text.contains(KEY) && !text.contains("127.0.0.1"), "{text}");

    // Back to B, then the helper is taken out of the installation.
    assert_eq!(
        change(&addr, "rollback", "build", &b, Some(&a)).await.0,
        200
    );
    let c = import(&addr, "other", observing(5_000)).await;
    assert_eq!(change(&addr, "activate", "other", &c, None).await.0, 200);
    let revoked = config(harness.upstream.addr(), false);
    let restarted = harness.gateway(&revoked).await;
    let (status, answer) = change(&restarted, "rollback", "build", &a, Some(&b)).await;
    assert_eq!(status, 422, "{answer}");
    assert_eq!(answer["error"]["fields"][0]["reason"], "unknown_connection");
    assert_eq!(get(&restarted, "/build").await.1["active"], json!(b));

    // An active policy that needs it is refused, not loosened.
    assert_eq!(
        change(&addr, "rollback", "build", &a, Some(&b)).await.0,
        200
    );
    let restarted = harness.gateway(&revoked).await;
    let sends = harness.script.sends();
    let (status, text) = message(&restarted, Some("build"), false).await;
    assert_eq!(status, 422, "{text}");
    assert!(text.contains("stored_policy_not_valid"), "{text}");
    assert_eq!(harness.script.sends(), sends);
    let (_, listed) = get(&restarted, "").await;
    assert_eq!(
        listed["policies"][0]["problem"]["reason"],
        "unknown_connection"
    );
    // The other policy still serves.
    assert_eq!(message(&restarted, Some("other"), false).await.0, 200);
}
