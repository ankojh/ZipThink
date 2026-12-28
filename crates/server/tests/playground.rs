//! H07: previewing and running a request from the browser.

use std::{net::SocketAddr, sync::Arc};

use serde_json::{Value, json};
use sqlx::{Connection as _, SqliteConnection, sqlite::SqliteConnectOptions};
use tempfile::TempDir;
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{
    Clock, InstallationConfig, Limit, LimitScope, ProjectId, builtin_registry, policy::Usd,
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::Transport;
use zipthink_runtime::{Coordinator, Limits, Scheduler};
use zipthink_server::{
    Authenticator, Controls, ControlsParts, Gateway, NativeRoute, Planner, Playground,
    PlaygroundParts, Policies, RESPONSES_PATH, RouteParts, SelectedTarget, Shutdown, SystemClock,
    bind, control_api, playground_routes,
};
use zipthink_store::{Persistence, resolve};
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const PRICES: &str = r#"{"version":"synthetic","synthetic":true,"rows":[
    {"connection":"mock","model":"mock-small","currency":"USD","tier":"standard","location":"global","effective_from":"2026-01-01","per_mtok":{"input":"2","cache_read":"1","cache_write":"3","output":"5"}}]}"#;
const ANSWER: &str = r#"{"object":"response","model":"mock-small","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ok"}]}],"usage":{"input_tokens":7,"output_tokens":7}}"#;

fn project() -> ProjectId {
    ProjectId::new("prj_test").unwrap()
}

/// A mock answering `replies` in turn, each `(status, body)`, after `delay_ms`.
async fn mock(replies: &[(u16, &str)], delay_ms: u64, repeat: bool) -> (MockServer, Arc<Script>) {
    let steps: Vec<Value> = replies
        .iter()
        .enumerate()
        .map(|(number, (status, text))| {
            json!({"id": format!("s{number}"), "required": false, "method": "POST",
                "path": RESPONSES_PATH, "delay_ms": delay_ms,
                "response": {"status": status, "headers": {"content-type": "application/json"},
                    "chunks": [{"text": text}]}})
        })
        .collect();
    let scenario = json!({"version": 1, "name": "h07", "repeat": repeat, "steps": steps});
    let scenario: Scenario = serde_json::from_value(scenario).unwrap();
    let script = Script::new(scenario).unwrap();
    script.record_requests();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let server = MockServer::bind(script.clone(), clock, addr).await.unwrap();
    (server, script)
}

struct Browser {
    addr: String,
    origin: String,
    cookie: String,
    csrf: String,
    database: SqliteConnectOptions,
    _example: MockServer,
    _directory: TempDir,
}

impl Browser {
    async fn open(
        &self,
        method: &str,
        path: &str,
        extra: &[(&str, &str)],
        sent: &str,
    ) -> (u16, Value, Option<String>) {
        let path = format!("/zipthink/v1{path}");
        let mut headers = vec![("cookie", self.cookie.as_str())];
        if method == "POST" {
            headers.push(("origin", self.origin.as_str()));
            headers.push(("x-zipthink-csrf", self.csrf.as_str()));
            headers.push(("content-type", "application/json"));
        }
        headers.extend_from_slice(extra);
        within(async {
            let mut client =
                LoopbackClient::send_with(&self.addr, method, &path, &headers, sent.as_bytes())
                    .await
                    .unwrap();
            let mut bytes = Vec::new();
            while let Some(chunk) = client.chunk().await.unwrap() {
                bytes.extend(chunk);
            }
            let trace = client.header("x-zipthink-trace-id").map(str::to_owned);
            let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            (client.status(), body, trace)
        })
        .await
    }

    async fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        let (status, answer, _) = self.open("POST", path, &[], &body.to_string()).await;
        (status, answer)
    }

    /// Previews `draft` and gives the body that runs it.
    async fn previewed(&self, draft: &Value) -> Value {
        let (status, preview) = self.post("/playground/preview", draft).await;
        assert_eq!(status, 200, "{preview}");
        let mut run = draft.clone();
        run["preview_revision"] = preview["revision"].clone();
        run
    }

    async fn run(&self, key: &str, run: &Value) -> (u16, Value, Option<String>) {
        let key = [("idempotency-key", key)];
        self.open("POST", "/playground/runs", &key, &run.to_string())
            .await
    }

    async fn count(&self, sql: &'static str) -> i64 {
        let mut database = SqliteConnection::connect_with(&self.database)
            .await
            .unwrap();
        sqlx::query_scalar(sql)
            .fetch_one(&mut database)
            .await
            .unwrap()
    }
}

/// A signed-in browser on a gateway whose selected connection is `selected`, a
/// connection line of the configuration with no credential in the environment.
async fn gateway(selected: &str, limit: &str) -> Browser {
    let yaml = format!(
        r#"
version: 1
project: prj_test
selected: mock
spending: {{project_limit_usd: "{limit}"}}
connections:
  - {selected}
policy:
  version: 1
  mode: active
  limits: {{deadline_ms: 30000, max_spend_usd: "1"}}
  privacy: {{capture_content: false, allowed_connections: [mock]}}
"#
    );
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let connection = config.connection("mock").unwrap().clone();
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let policy = config.effective_policy().policy();
    let Ok(Persistence::Metadata(store, _)) = resolve(policy, &data, None, clock.clone()).await
    else {
        panic!("expected metadata storage")
    };
    let ledger = Ledger::open(store.clone(), clock.clone()).await.unwrap();
    let cap = Limit::Cap(Usd::parse(limit).unwrap());
    ledger
        .set_limit(project(), LimitScope::Project, cap)
        .await
        .unwrap();
    let registry = builtin_registry().unwrap();
    let prices = RateSheet::parse(PRICES).unwrap();
    let planner = Planner::new(&config, registry.clone(), prices, "mock", clock.clone());
    let policies = Policies::open(&config, registry.clone(), store.clone(), clock.clone());
    let controls = Controls::open(ControlsParts {
        project: project(),
        policy: config.effective_policy().clone(),
        planner: planner.unwrap(),
        store: Some(store.clone()),
        clock: clock.clone(),
    })
    .await
    .with_policies(Arc::new(policies.await.unwrap()));
    let controls = Arc::new(controls);
    let transport = Transport::new(&connection, Arc::new(|_| None)).unwrap();
    let route = NativeRoute::controlled(
        RouteParts {
            coordinator: Coordinator::new(clock.clone(), Some(ledger.clone())),
            store: store.clone(),
            capture: None,
            transport: Some(transport),
            provider: connection.provider.as_str().into(),
            prices: RateSheet::parse(PRICES).unwrap(),
            price_connection: "mock".into(),
            policy: policy.clone(),
            registry: registry.clone(),
            sink: None,
            clock: clock.clone(),
        },
        controls.clone(),
    );
    let (example, _) = mock(&[(200, ANSWER)], 0, true).await;
    let playground = Playground::new(PlaygroundParts {
        scheduler: Scheduler::new(clock.clone(), Limits::default()),
        controls: controls.clone(),
        registry,
        clock: clock.clone(),
        store: store.clone(),
        ledger: Some(ledger),
        capture: None,
        example: [example.addr(), example.addr()],
        selected: Some(SelectedTarget {
            connection,
            route,
            prices: RateSheet::parse(PRICES).unwrap(),
            billing: "mock".into(),
            secrets: Arc::new(|_| None),
        }),
    })
    .unwrap();

    let auth = Arc::new(Authenticator::new(project(), Arc::new(FakeClock::new())));
    let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.addr().to_string();
    let origin = format!("http://{addr}");
    let routes = playground_routes(playground).merge(control_api(controls));
    let gateway = Gateway::new(auth.clone()).control_routes(routes);
    tokio::spawn(gateway.serve(listener, Shutdown::new()));
    let code = json!({ "code": auth.issue_code().unwrap().expose() }).to_string();
    let headers = [("origin", origin.as_str())];
    let path = "/zipthink/v1/session";
    let mut client = LoopbackClient::send_with(&addr, "POST", path, &headers, code.as_bytes())
        .await
        .unwrap();
    let session: Value = serde_json::from_slice(&client.chunk().await.unwrap().unwrap()).unwrap();
    let cookie = client.header("set-cookie").unwrap();
    Browser {
        cookie: cookie.split(';').next().unwrap().into(),
        csrf: session["csrf_token"].as_str().unwrap().into(),
        addr,
        origin,
        database: SqliteConnectOptions::new().filename(data.join("zipthink.db")),
        _example: example,
        _directory: directory,
    }
}

fn draft(target: &str, model: &str) -> Value {
    json!({"target": target, "model": model, "stream": false, "cap": "0.50",
        "messages": [{"role": "user", "text": "Why did CI fail?"}],
        "attachments": [{"name": "ci.log", "text": "Error: API_BASE_URL is unset\n"}]})
}

#[tokio::test]
async fn test_h07_2() {
    let refused =
        r#"{"error":{"type":"invalid_request_error","code":"invalid_api_key","message":"no"}}"#;
    let (upstream, script) = mock(&[(200, ANSWER), (401, refused)], 200, false).await;
    let connection = format!(
        "{{alias: mock, provider: mock, base_url: \"http://{}\", auth: {{kind: none}}, models: [mock-small]}}",
        upstream.addr()
    );
    let browser = gateway(&connection, "1.00").await;
    for (revision, deadline) in [("first", 20000), ("second", 10000)] {
        let document = json!({"version": 1, "limits": {"deadline_ms": deadline}});
        let path = "/policies/build/revisions";
        let (status, stored) = browser.post(path, &document).await;
        assert_eq!(status, 200, "{revision}: {stored}");
    }
    let (_, listed, _) = browser.open("GET", "/policies/build", &[], "").await;
    let revisions = listed["revisions"].as_array().unwrap();
    let id = |deadline: usize| revisions[deadline]["revision"].clone();
    let activate = |revision: Value, expected: Value| {
        let body = json!({"revision": revision, "expected_active": expected});
        let browser = &browser;
        async move {
            let (status, answer) = browser.post("/policies/build/activate", &body).await;
            assert_eq!(status, 200, "{answer}");
        }
    };
    activate(id(0), Value::Null).await;

    // A preview neither records nor sends.
    let mut selected = draft("selected", "mock-small");
    selected["policy"] = json!("build");
    let stale = browser.previewed(&selected).await;
    assert_eq!(script.sends(), 0);
    assert_eq!(browser.count("SELECT COUNT(*) FROM runs").await, 0);

    // The policy changes: the old preview runs nothing.
    activate(id(1), id(0)).await;
    let (status, answer, _) = browser.run("key-stale", &stale).await;
    assert_eq!(status, 409, "{answer}");
    assert_eq!(answer["error"]["fields"][0]["reason"], "stale");
    assert_eq!(script.sends(), 0);
    assert_eq!(browser.count("SELECT COUNT(*) FROM runs").await, 0);

    // A double click: the same key, at once.
    let run = browser.previewed(&selected).await;
    let (one, two) = tokio::join!(browser.run("key-1", &run), browser.run("key-1", &run));
    let (sent, again) = if one.0 == 200 { (one, two) } else { (two, one) };
    assert_eq!((sent.0, again.0), (200, 409), "{} {}", sent.1, again.1);
    assert_eq!(again.1["error"]["fields"][0]["reason"], "already_submitted");
    assert_eq!(script.sends(), 1);
    assert_eq!(browser.count("SELECT COUNT(*) FROM runs").await, 1);
    let other = browser.previewed(&draft("selected", "mock-small")).await;
    let (status, answer, _) = browser.run("key-1", &other).await;
    assert_eq!(status, 409, "{answer}");
    let reason = &answer["error"]["fields"][0]["reason"];
    assert_eq!(reason, "used_with_different_input");
    assert_eq!(script.sends(), 1);

    // Nothing of the browser's own request reaches the provider.
    let request = &script.requests()[0];
    for (name, _) in &request.headers {
        let private = ["cookie", "origin", "x-zipthink-csrf", "idempotency-key"];
        assert!(!private.contains(&name.as_str()), "{name}");
    }

    // A provider refusing the key must not end the browser's session.
    let (status, _, _) = browser.run("key-2", &other).await;
    assert_eq!(status, 502);

    // Without the credential the selected connection is off, and the example
    // still runs with nothing to spend.
    let connection = "{alias: mock, provider: openai, base_url: \"https://api.openai.com\", \
                      auth: {kind: bearer, env: ZIPTHINK_TEST_UNSET}, models: [mock-small]}";
    let browser = gateway(connection, "0.00").await;
    let (_, offered, _) = browser.open("GET", "/playground", &[], "").await;
    assert_eq!(offered["targets"][0]["reason"], Value::Null);
    assert_eq!(offered["targets"][1]["reason"], "missing_credential");
    let off = draft("selected", "mock-small");
    let (status, answer) = browser.post("/playground/preview", &off).await;
    assert_ne!(status, 200, "{answer}");
    let example = draft("example", "built-in-example");
    let run = browser.previewed(&example).await;
    let (status, answer, trace) = browser.run("key-3", &run).await;
    assert_eq!(status, 200, "{answer}");
    assert!(trace.is_some());
}
