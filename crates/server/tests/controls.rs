//! G04: preview, request overrides and the emergency bypass.

use std::{
    collections::BTreeSet,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use serde_json::{Value, json};
use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
use tempfile::TempDir;
use tokio::sync::{Notify, Semaphore, mpsc};
use zipthink_accounting::{Ledger, RateSheet, Reservation, Unbounded};
use zipthink_core::{
    Admission, BoxFuture, Clock, EndpointId, ErrorCode, Event, EventKind, Fingerprint,
    InstallationConfig, Limit, LimitScope, NativeEnvelope, Operation, PageRequest, PrincipalId,
    ProjectId, Protocol, RunError, RunId, RunStore, TaskId, TraceId, builtin_registry,
    config::DEFAULT_DATA_CLASS, policy::Usd,
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::{CancellationToken, Transport, header::HeaderMap};
use zipthink_runtime::{Call, Coordinator, Kind, Permit, RunSpec};
use zipthink_server::{
    Authenticator, Controls, ControlsParts, Gateway, MAX_CONCURRENT_CALLS, MESSAGES_PATH, Messages,
    MessagesParts, Plan, Planner, Shutdown, SystemClock, bind, control_api, messages_routes,
};
use zipthink_store::{Persistence, SqliteStore, resolve};
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const KEY: &str = "zt-test-project-key-0123456789";
/// A call without a named location needs a price at each.
const PRICES: &str = r#"{"version":"synthetic-both","synthetic":true,"rows":[
    {"connection":"mock","model":"mock-small","currency":"USD","tier":"standard","location":"global","effective_from":"2026-01-01","per_mtok":{"input":"2","cache_read":"1","cache_write":"3","output":"5"}},
    {"connection":"mock","model":"mock-small","currency":"USD","tier":"standard","location":"us","effective_from":"2026-01-01","per_mtok":{"input":"2","cache_read":"1","cache_write":"3","output":"5"}}]}"#;
const STREAM: &str = include_str!("../../../fixtures/anthropic/sse/message.sse");
const SECRET: &str = "the launch code is heron-7";
const PREVIEW: &str = "/zipthink/v1/preview";
const BYPASS: &str = "/zipthink/v1/bypass";

fn project() -> ProjectId {
    ProjectId::new("prj_test").unwrap()
}

fn request() -> String {
    let text = format!("{SECRET}. Why did the build fail?");
    json!({"model": "mock-small", "max_tokens": 64,
        "messages": [{"role": "user", "content": text}]})
    .to_string()
}

struct Harness {
    addr: String,
    config: InstallationConfig,
    controls: Arc<Controls>,
    store: Arc<SqliteStore>,
    ledger: Ledger,
    script: Arc<Script>,
    /// The mock holds delayed chunks until this is advanced.
    upstream_clock: FakeClock,
    /// Each live request's plan.
    plans: mpsc::UnboundedReceiver<Plan>,
    viewer: Arc<AtomicBool>,
    data: PathBuf,
    _upstream: MockServer,
    _directory: TempDir,
}

/// The controls of a gateway that starts on `store`.
async fn controls(config: &InstallationConfig, store: &Arc<SqliteStore>) -> Controls {
    let clock = Arc::new(SystemClock::default());
    let planner = Planner::new(
        config,
        builtin_registry().unwrap(),
        RateSheet::parse(PRICES).unwrap(),
        "mock",
        clock.clone(),
    )
    .unwrap();
    Controls::open(ControlsParts {
        project: project(),
        policy: config.effective_policy().clone(),
        planner,
        store: Some(store.clone()),
        clock,
    })
    .await
}

async fn serve(gateway: impl FnOnce(Gateway) -> Gateway) -> String {
    let auth = Authenticator::new(project(), Arc::new(FakeClock::new()));
    let auth = Arc::new(auth.with_project_key(KEY).unwrap());
    let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.addr().to_string();
    let gateway = gateway(Gateway::new(auth));
    tokio::spawn(gateway.serve(listener, Shutdown::new()));
    addr
}

/// A gateway over a mock that answers with each list of `(delay_ms, text)`.
async fn harness(replies: &[&[(u64, &str)]]) -> Harness {
    let steps: Vec<Value> = replies
        .iter()
        .enumerate()
        .map(|(number, chunks)| {
            let chunks: Vec<Value> = chunks
                .iter()
                .map(|(delay, text)| json!({"delay_ms": delay, "text": text}))
                .collect();
            // More than one chunk is a stream.
            let kind = if chunks.len() > 1 {
                "text/event-stream"
            } else {
                "application/json"
            };
            json!({"id": format!("s{number}"), "method": "POST", "path": "/v1/messages",
                "response": {"headers": {"content-type": kind}, "chunks": chunks}})
        })
        .collect();
    let scenario = json!({"version": 1, "name": "g04", "steps": steps});
    let scenario: Scenario = serde_json::from_value(scenario).unwrap();
    let script = Script::new(scenario).unwrap();
    script.record_requests();
    let upstream_clock = FakeClock::new();
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let upstream = MockServer::bind(script.clone(), Arc::new(upstream_clock.clone()), addr)
        .await
        .unwrap();
    let yaml = format!(
        r#"
version: 1
project: prj_test
selected: mock
connections:
  - alias: mock
    provider: mock
    base_url: "http://{}"
    auth: {{kind: none}}
    models: [mock-small]
policy:
  version: 1
  mode: observe
  limits:
    max_extra_calls: 2
    deadline_ms: 30000
    max_spend_usd: "1"
  privacy:
    allowed_connections: [mock]
"#,
        upstream.addr()
    );
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let policy = config.effective_policy().policy().clone();
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let Ok(Persistence::Metadata(store, _)) = resolve(&policy, &data, None, clock.clone()).await
    else {
        panic!("expected metadata storage")
    };
    let ledger = Ledger::open(store.clone(), clock.clone()).await.unwrap();
    let cap = Limit::Cap(Usd::from_nanos(1_000_000_000).unwrap());
    ledger
        .set_limit(project(), LimitScope::Project, cap)
        .await
        .unwrap();
    let viewer = Arc::new(AtomicBool::new(false));
    let is_viewer = viewer.clone();
    let (planned, plans) = mpsc::unbounded_channel();
    let controls = controls(&config, &store)
        .await
        .with_operations(move |_| match is_viewer.load(Ordering::SeqCst) {
            true => BTreeSet::from([Operation::Run]),
            false => BTreeSet::from([Operation::Run, Operation::Bypass]),
        })
        .observed_by(move |_, plan| {
            let _ = planned.send(plan.clone());
        });
    let controls = Arc::new(controls);
    let transport = Transport::new(config.connection("mock").unwrap(), Arc::new(|_| None));
    let parts = MessagesParts {
        coordinator: Coordinator::new(clock.clone(), Some(ledger.clone())),
        store: store.clone(),
        capture: None,
        transport: Some(transport.unwrap()),
        provider: "mock".into(),
        prices: RateSheet::parse(PRICES).unwrap(),
        price_connection: "mock".into(),
        policy,
        registry: builtin_registry().unwrap(),
        sink: None,
        clock,
        permits: Arc::new(Semaphore::new(MAX_CONCURRENT_CALLS)),
    };
    let messages = Messages::controlled(parts, controls.clone());
    let routes = control_api(controls.clone());
    let addr = serve(|gateway| {
        gateway
            .native_routes(messages_routes(messages))
            .local_routes(routes)
    })
    .await;
    Harness {
        addr,
        config,
        controls,
        store,
        ledger,
        script,
        upstream_clock,
        plans,
        viewer,
        data,
        _upstream: upstream,
        _directory: directory,
    }
}

const ANSWER: &[(u64, &str)] = &[(
    0,
    r#"{"type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":7,"output_tokens":7}}"#,
)];

async fn call(
    addr: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let mut all = vec![("x-api-key", KEY), ("content-type", "application/json")];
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

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

async fn set(addr: &str, enabled: bool, revision: u64) -> (u16, String) {
    let body = json!({"enabled": enabled, "reason_code": "cost_spike", "revision": revision});
    call(addr, "PUT", BYPASS, &[], &body.to_string()).await
}

async fn switch(addr: &str) -> Value {
    parsed(&call(addr, "GET", BYPASS, &[], "").await.1)
}

impl Harness {
    async fn post(&self, headers: &[(&str, &str)]) -> (u16, String) {
        call(&self.addr, "POST", MESSAGES_PATH, headers, &request()).await
    }

    async fn runs(&self) -> usize {
        let page = PageRequest::first(PageRequest::MAX_LIMIT);
        self.store.runs(project(), page).await.unwrap().len()
    }
}

#[tokio::test]
async fn test_g04_1() {
    let mut harness = harness(&[ANSWER]).await;
    let body = format!(r#"{{"request":{},"options":{{}}}}"#, request());
    let (status, text) = call(&harness.addr, "POST", PREVIEW, &[], &body).await;
    assert_eq!(status, 200, "{text}");
    assert!(!text.contains("heron"), "{text}");
    let preview = parsed(&text);
    assert_eq!(preview["selected"]["id"], "direct");
    assert_eq!(preview["candidates"].as_array().unwrap().len(), 2);
    assert!(preview["protected_counts"]["blocks"].as_u64().unwrap() > 0);
    assert!(preview["revision"]["policy"].is_string());
    // Nothing was sent, admitted or kept.
    assert_eq!((harness.script.sends(), harness.runs().await), (0, 0));

    let (status, _) = harness.post(&[("anthropic-version", "2023-06-01")]).await;
    assert_eq!(status, 200);
    let observed = within(harness.plans.recv()).await.unwrap();
    let observed = serde_json::to_value(observed).unwrap();
    for field in [
        "candidates",
        "primary_reason",
        "revision",
        "protected_counts",
    ] {
        assert_eq!(observed[field], preview[field], "{field}");
    }
    // One call, the request as it came.
    assert_eq!(harness.script.sends(), 1);
    assert_eq!(harness.script.requests()[0].body, request().as_bytes());

    // A refused option is named, never repeated.
    let body = format!(
        r#"{{"request":{},"options":{{"mode":"heron"}}}}"#,
        request()
    );
    let (status, text) = call(&harness.addr, "POST", PREVIEW, &[], &body).await;
    assert_eq!(status, 400);
    assert!(
        text.contains("options.mode") && !text.contains("heron"),
        "{text}"
    );
}

#[tokio::test]
async fn test_g04_2() {
    let harness = harness(&[ANSWER]).await;
    let (first, second) = tokio::join!(set(&harness.addr, true, 0), set(&harness.addr, true, 0));
    let mut statuses = [first.0, second.0];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 409]);
    assert_eq!(switch(&harness.addr).await["revision"], 1);

    harness.viewer.store(true, Ordering::SeqCst);
    assert_eq!(set(&harness.addr, false, 1).await.0, 403);
    assert_eq!(switch(&harness.addr).await["enabled"], true);

    for headers in [
        &[("x-zipthink-mode", "heron")][..],
        &[("x-zipthink-mode", "active")],
        &[("x-zipthink-heron", "1")],
        &[
            ("x-zipthink-strategy", "direct"),
            ("x-zipthink-strategy", "direct"),
        ],
    ] {
        let (status, text) = harness.post(headers).await;
        assert_eq!(status, 400, "{headers:?} {text}");
        assert!(text.contains(headers[0].0), "{text}");
        assert!(!text.contains("\"heron\""), "{text}");
    }
    assert_eq!(harness.script.sends(), 0);

    // Accepted controls and bypass: one call, and none of them leaves.
    let headers = [
        ("x-zipthink-mode", "observe"),
        ("x-zipthink-strategy", "direct"),
        ("x-zipthink-max-spend-usd", "0.5"),
        ("x-zipthink-deadline-ms", "20000"),
    ];
    assert_eq!(harness.post(&headers).await.0, 200);
    assert_eq!(harness.script.sends(), 1);
    let sent = &harness.script.requests()[0];
    assert!(
        sent.headers
            .iter()
            .all(|(name, _)| !name.to_ascii_lowercase().starts_with("x-zipthink"))
    );

    // A restart reads the last switch.
    let restarted = Arc::new(controls(&harness.config, &harness.store).await);
    assert!(restarted.switch().is_on());
    let routes = control_api(restarted);
    let addr = serve(|gateway| gateway.local_routes(routes)).await;
    let state = switch(&addr).await;
    assert_eq!(
        (&state["enabled"], &state["revision"], &state["reason_code"]),
        (&json!(true), &json!(1), &json!("cost_spike"))
    );
    assert_eq!(state["actor"], "prn_local_client");
    assert_eq!(set(&addr, false, 1).await.0, 200);
    assert!(
        !controls(&harness.config, &harness.store)
            .await
            .switch()
            .is_on()
    );

    // A switch that cannot be read is on, and can still be replaced.
    let database = SqliteConnectOptions::new().filename(harness.data.join("zipthink.db"));
    let mut database = SqliteConnection::connect_with(&database).await.unwrap();
    sqlx::query("INSERT INTO bypass_changes VALUES ('prj_test', 9, 0, 'not a code', 'someone', 0)")
        .execute(&mut database)
        .await
        .unwrap();
    let damaged = controls(&harness.config, &harness.store).await;
    assert!(damaged.switch().is_on());
    let routes = control_api(Arc::new(damaged));
    let addr = serve(|gateway| gateway.local_routes(routes)).await;
    let state = switch(&addr).await;
    assert_eq!(state["reason_code"], "state_unreadable");
    assert_eq!(set(&addr, false, 9).await.0, 200);
}

fn free(_: &NativeEnvelope) -> Result<Reservation, Unbounded> {
    Ok(Reservation {
        amount: Usd::default(),
        currency: "USD".into(),
        rate_version: "test".into(),
    })
}

/// Gives a closure the signature of a call's queue.
fn queue<'a, F>(admit: F) -> F
where
    F: Fn() -> BoxFuture<'a, Result<Permit, RunError>>,
{
    admit
}

#[tokio::test]
async fn test_g04_3() {
    let (head, tail) = STREAM.split_at(STREAM.find("event: some_future_event").unwrap());
    let held: &[(u64, &str)] = &[(0, head), (1_000, tail)];
    let harness = harness(&[held]).await;

    // A helper waits for its connection while the switch is turned on.
    let coordinator = Coordinator::new(
        Arc::new(SystemClock::default()),
        Some(harness.ledger.clone()),
    )
    .with_switch(harness.controls.switch());
    let spec = RunSpec {
        project: project(),
        run: RunId::new("run_helper").unwrap(),
        job: None,
        trace: TraceId::new("trc_helper").unwrap(),
    };
    harness
        .store
        .admit(Admission {
            project_id: project(),
            principal_id: PrincipalId::new("prn_local_client").unwrap(),
            session_id: None,
            task_id: TaskId::new("task_helper").unwrap(),
            resumes_task: false,
            run_id: spec.run.clone(),
            trace_id: spec.trace.clone(),
            endpoint: EndpointId::new("v1.messages").unwrap(),
            key: None,
            fingerprint: Fingerprint::of(&[]),
        })
        .await
        .unwrap();
    let policy = Arc::new(harness.config.effective_policy().policy().clone());
    let budget = coordinator
        .budget(spec, policy, &CancellationToken::new())
        .unwrap();
    let transport = Transport::new(
        harness.config.connection("mock").unwrap(),
        Arc::new(|_| None),
    )
    .unwrap();
    let native =
        NativeEnvelope::parse(Protocol::AnthropicMessages, request().into_bytes()).unwrap();
    let headers = HeaderMap::new();
    let bound = free(&native);
    let (queued, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (reached, go) = (queued.clone(), release.clone());
    let admit = queue(move || {
        let (reached, go) = (reached.clone(), go.clone());
        Box::pin(async move {
            reached.notify_one();
            go.notified().await;
            Ok(Box::new(()) as Permit)
        })
    });
    let helper = coordinator.dispatch(
        &budget,
        Call {
            kind: Kind::Compressor,
            transport: &transport,
            native: &native,
            headers: &headers,
            data_class: DEFAULT_DATA_CLASS,
            origin: None,
            bound: &bound,
            admit: Some(&admit),
        },
    );
    let (outcome, ()) = within(async {
        tokio::join!(helper, async {
            queued.notified().await;
            assert_eq!(set(&harness.addr, true, 0).await.0, 200);
            release.notify_one();
        })
    })
    .await;
    let Err(error) = outcome else {
        panic!("the queued helper was sent")
    };
    assert_eq!(error.safe().code, ErrorCode::Conflict);
    assert_eq!(harness.script.sends(), 0);
    assert_eq!(set(&harness.addr, false, 1).await.0, 200);

    // An answer that has begun ends once, as itself, when the switch is set.
    let headers = [("x-api-key", KEY), ("content-type", "application/json")];
    let body = request().replace("\"max_tokens\"", "\"stream\":true,\"max_tokens\"");
    let send = LoopbackClient::send_with(
        &harness.addr,
        "POST",
        MESSAGES_PATH,
        &headers,
        body.as_bytes(),
    );
    let mut client = within(send).await.unwrap();
    let mut answer = within(client.chunk()).await.unwrap().unwrap().to_vec();
    assert_eq!(set(&harness.addr, true, 2).await.0, 200);
    harness.upstream_clock.wait_for_pending(1).await;
    harness.upstream_clock.advance_to(1_000);
    within(async {
        while let Some(chunk) = client.chunk().await.unwrap() {
            answer.extend(chunk);
        }
    })
    .await;
    assert_eq!(answer, STREAM.as_bytes());
    let page = PageRequest::first(PageRequest::MAX_LIMIT);
    let mut outcomes = Vec::new();
    for run in harness.store.runs(project(), page).await.unwrap() {
        let events = harness.store.events(project(), run.id, 0, 100).await;
        let ends = events.unwrap().into_iter().map(|(_, e): (_, Event)| e.kind);
        outcomes.extend(ends.filter(|k| matches!(k, EventKind::Delivered | EventKind::Failed)));
    }
    assert_eq!(outcomes, [EventKind::Delivered]);

    // Bypass lifts no limit.
    let (status, text) = harness
        .post(&[("x-zipthink-max-spend-usd", "0.000000001")])
        .await;
    assert!(status >= 400 && text.contains("budget_exceeded"), "{text}");
    assert_eq!(harness.script.sends(), 1);
}
