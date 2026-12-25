//! Native Messages forwarding over real sockets, against the mock provider.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Semaphore;
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{
    ActionLog, ActionReport, ActionState, Clock, DeliveryState, ErrorCode, Event, EventKind,
    EventSink, InstallationConfig, Limit, LimitScope, Measure, NativeEnvelope, PageRequest,
    ProjectId, Protocol, RunStore, SinkError, TraceId, Trust, builtin_registry, policy::Usd,
};
use zipthink_fixtures::{MockEventKind, MockServer, Scenario, Script};
use zipthink_providers::{
    Transport,
    anthropic::{blocks, messages::Request},
};
use zipthink_runtime::Coordinator;
use zipthink_server::{
    Authenticator, Gateway, MAX_CONCURRENT_CALLS, MESSAGES_PATH, Messages, MessagesParts, Shutdown,
    SystemClock, TRACE_HEADER, bind, content_routes, messages_routes,
};
use zipthink_store::{Persistence, resolve};
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const KEY: &str = "zt-test-project-key-0123456789";
const REQUEST: &str = include_str!("../../../fixtures/anthropic/request.json");
const SCENARIO: &str = include_str!("../../../fixtures/anthropic/messages.json");
const PRICES: &str = include_str!("../../../config/prices/synthetic.json");

const TOOL_REQUEST: &str = include_str!("../../../fixtures/tools/request.json");
const TOOL_RESPONSE: &str = include_str!("../../../fixtures/tools/response.json");

/// Keeps what reaches the event sink.
#[derive(Default)]
struct Recorder(Mutex<Vec<ActionReport>>);

impl EventSink for Recorder {
    fn emit(&self, _event: Event) -> Result<(), SinkError> {
        Ok(())
    }

    fn actions(&self, report: ActionReport) -> Result<(), SinkError> {
        self.0.lock().unwrap().push(report);
        Ok(())
    }
}

struct Harness {
    reports: Arc<Recorder>,
    addr: String,
    auth: Arc<Authenticator>,
    store: Arc<dyn RunStore>,
    ledger: Ledger,
    script: Arc<Script>,
    scenario: Scenario,
    content: Arc<zipthink_store::ContentStore>,
    permits: Arc<Semaphore>,
    _upstream: MockServer,
    _directory: TempDir,
}

struct Reply {
    status: u16,
    headers: Vec<(&'static str, Option<String>)>,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        let found = self.headers.iter().find(|(n, _)| *n == name)?;
        found.1.as_deref()
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

fn project() -> ProjectId {
    ProjectId::new("prj_test").unwrap()
}

/// A gateway for the project `name` with the routes that `gateway` adds.
async fn serve(
    name: ProjectId,
    gateway: impl FnOnce(Gateway) -> Gateway,
) -> (String, Arc<Authenticator>) {
    let auth = Authenticator::new(name, Arc::new(FakeClock::new()));
    let auth = Arc::new(auth.with_project_key(KEY).unwrap());
    let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.addr().to_string();
    let gateway = gateway(Gateway::new(auth.clone()));
    tokio::spawn(gateway.serve(listener, Shutdown::new()));
    (addr, auth)
}

async fn harness() -> Harness {
    let scenario: Scenario = serde_json::from_str(SCENARIO).unwrap();
    harness_with(scenario, Arc::new(SystemClock::default())).await
}

/// `upstream_clock` times the mock's delays, so that a test can hold a chunk.
async fn harness_with(scenario: Scenario, upstream_clock: Arc<dyn Clock>) -> Harness {
    harness_on(scenario, upstream_clock, Messages::new).await
}

/// `route` builds the Messages route: the closed default or the input seam.
async fn harness_on(
    scenario: Scenario,
    upstream_clock: Arc<dyn Clock>,
    route: fn(MessagesParts) -> Arc<Messages>,
) -> Harness {
    // Price rows are dated, so the route needs the real date.
    let clock = Arc::new(SystemClock::default());
    let script = Script::new(scenario.clone()).unwrap();
    script.record_requests();
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let upstream = MockServer::bind(script.clone(), upstream_clock, addr)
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
    let Ok(Persistence::Metadata(store, content)) =
        resolve(&policy, &data, None, clock.clone()).await
    else {
        panic!("expected metadata storage")
    };
    let ledger = Ledger::open(store.clone(), clock.clone()).await.unwrap();
    let limit = Limit::Cap(Usd::from_nanos(1_000_000_000).unwrap());
    ledger
        .set_limit(project(), LimitScope::Project, limit)
        .await
        .unwrap();
    let transport = Transport::new(config.connection("mock").unwrap(), Arc::new(|_| None));
    let permits = Arc::new(Semaphore::new(MAX_CONCURRENT_CALLS));
    let reports = Arc::new(Recorder::default());
    let messages = route(MessagesParts {
        coordinator: Coordinator::new(clock.clone(), Some(ledger.clone())),
        store: store.clone(),
        capture: None,
        transport: Some(transport.unwrap()),
        provider: "mock".into(),
        prices: RateSheet::parse(PRICES).unwrap(),
        price_connection: "mock".into(),
        policy,
        registry: builtin_registry().unwrap(),
        sink: Some(reports.clone()),
        clock,
        permits: permits.clone(),
    });
    let control = content_routes(content.clone());
    let (addr, auth) = serve(project(), |gateway| {
        gateway
            .native_routes(messages_routes(messages))
            .control_routes(control)
    })
    .await;
    Harness {
        reports,
        addr,
        auth,
        store,
        ledger,
        script,
        scenario,
        content,
        permits,
        _upstream: upstream,
        _directory: directory,
    }
}

async fn request(
    addr: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Reply {
    within(async {
        let mut client = LoopbackClient::send_with(addr, method, path, headers, body.as_bytes())
            .await
            .unwrap();
        let mut bytes = Vec::new();
        while let Some(chunk) = client.chunk().await.unwrap() {
            bytes.extend(chunk);
        }
        let names = [
            TRACE_HEADER,
            "request-id",
            "content-type",
            "anthropic-ratelimit-requests-remaining",
            "set-cookie",
        ];
        Reply {
            status: client.status(),
            headers: names
                .map(|name| (name, client.header(name).map(str::to_owned)))
                .to_vec(),
            body: bytes,
        }
    })
    .await
}

impl Harness {
    async fn post(&self, headers: &[(&str, &str)], body: &str) -> Reply {
        let mut all = vec![("x-api-key", KEY), ("content-type", "application/json")];
        all.extend_from_slice(headers);
        request(&self.addr, "POST", MESSAGES_PATH, &all, body).await
    }

    /// The bytes the mock answers with at step `id`.
    fn answer(&self, id: &str) -> Vec<u8> {
        let step = self.scenario.steps.iter().find(|s| s.id == id).unwrap();
        let chunks = &step.response.as_ref().unwrap().chunks;
        chunks[0].text.clone().unwrap().into_bytes()
    }

    /// Every run's events.
    async fn events(&self) -> Vec<Vec<Event>> {
        let page = PageRequest::first(PageRequest::MAX_LIMIT);
        let runs = self.store.runs(project(), page).await.unwrap();
        let mut all = Vec::new();
        for run in runs {
            let events = self.store.events(project(), run.id, 0, 100).await.unwrap();
            all.push(events.into_iter().map(|(_, event)| event).collect());
        }
        all
    }
}

#[tokio::test]
async fn test_b04_1() {
    let harness = harness().await;
    let without_model = r#"{"max_tokens":8,"messages":[]}"#;
    let duplicate = r#"{"model":"mock-small","model":"other","max_tokens":8,"messages":[]}"#;
    let blocked = r#"{"model":"mock-large","max_tokens":8,"messages":[]}"#;
    for (body, field) in [
        (without_model, "model"),
        (duplicate, "body"),
        (blocked, "model"),
        ("{", "body"),
    ] {
        let reply = harness.post(&[], body).await;
        assert!(reply.status >= 400, "{body}");
        assert_eq!(reply.json()["error"]["fields"][0]["field"], field, "{body}");
    }
    // An unapproved beta can change what a request costs or does.
    let beta = [("anthropic-beta", "context-1m-2025-08-07")];
    assert!(harness.post(&beta, REQUEST).await.status >= 400);
    assert_eq!(harness.script.sends(), 0);

    let approved = [("anthropic-beta", "prompt-caching-2024-07-31")];
    let reply = harness.post(&approved, REQUEST).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body, harness.answer("text"));
    assert_eq!(harness.script.requests()[0].body, REQUEST.as_bytes());
}

#[tokio::test]
async fn test_b04_2() {
    let harness = harness().await;
    let headers = [
        ("anthropic-version", "2023-06-01"),
        ("x-zipthink-mode", "observe"),
    ];
    let reply = harness.post(&headers, REQUEST).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body, harness.answer("text"));
    // The mock assigns its own request ID over the scripted one.
    assert!(reply.header("request-id").is_some());
    let remaining = reply.header("anthropic-ratelimit-requests-remaining");
    assert_eq!(remaining, Some("9"));
    assert_eq!(reply.header("set-cookie"), None);
    let trace = reply.header(TRACE_HEADER).unwrap();

    assert_eq!(harness.script.sends(), 1);
    let sent = &harness.script.requests()[0];
    assert!(sent.headers.iter().any(|(n, _)| n == "anthropic-version"));
    for (name, value) in &sent.headers {
        assert!(
            !name.starts_with("x-zipthink") && name != "x-api-key",
            "{name}"
        );
        assert!(!value.windows(KEY.len()).any(|w| w == KEY.as_bytes()));
    }

    // Another project's browser session cannot delete it; its owner can.
    let path = format!("/zipthink/v1/traces/{trace}/content");
    let content = content_routes(harness.content.clone());
    let other = ProjectId::new("prj_other").unwrap();
    let (other_addr, other_auth) = serve(other, |g| g.control_routes(content)).await;
    let delete = async |addr: &str, auth: &Authenticator| {
        let origin = format!("http://{addr}");
        let code = json!({ "code": auth.issue_code().unwrap().expose() }).to_string();
        let signed = within(async {
            let path = "/zipthink/v1/session";
            let headers = [("origin", origin.as_str())];
            let mut client =
                LoopbackClient::send_with(addr, "POST", path, &headers, code.as_bytes())
                    .await
                    .unwrap();
            let mut bytes = Vec::new();
            while let Some(chunk) = client.chunk().await.unwrap() {
                bytes.extend(chunk);
            }
            let cookie = client.header("set-cookie").unwrap().to_owned();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            (cookie, body["csrf_token"].as_str().unwrap().to_owned())
        })
        .await;
        let headers = [
            ("cookie", signed.0.split(';').next().unwrap()),
            ("origin", origin.as_str()),
            ("x-zipthink-csrf", signed.1.as_str()),
        ];
        request(addr, "DELETE", &path, &headers, "").await.status
    };
    assert_eq!(delete(&other_addr, &other_auth).await, 404);
    assert_eq!(delete(&harness.addr, &harness.auth).await, 200);
}

#[tokio::test]
async fn test_b04_3() {
    let harness = harness().await;
    for (status, id) in [
        (200, "text"),
        (400, "rejected"),
        (200, "refusal"),
        (200, "limit"),
    ] {
        let reply = harness.post(&[], REQUEST).await;
        assert_eq!(reply.status, status, "{id}");
        assert_eq!(reply.body, harness.answer(id), "{id}");
    }
    assert_eq!(harness.script.sends(), 4);

    let runs = harness.events().await;
    let mut outcomes: Vec<&str> = runs
        .iter()
        .map(|events| {
            let last = events.last().unwrap();
            last.reason_code.as_ref().unwrap().as_str()
        })
        .collect();
    // Runs made within one millisecond have no order between them.
    outcomes.sort_unstable();
    let expected = [
        "completed_transport",
        "refusal",
        "truncated",
        "upstream_error",
    ];
    assert_eq!(outcomes, expected);
    assert!(!format!("{runs:?}").contains("synthetic rejection text"));

    // The rejected request holds nothing; the others were charged.
    let balance = harness.ledger.balance(project(), LimitScope::Project);
    let balance = balance.await.unwrap();
    assert_eq!((balance.held, balance.unresolved), Default::default());
    assert!(balance.paid > Usd::default());
}

const STREAM: &str = include_str!("../../../fixtures/anthropic/sse/message.sse");
const STREAMING: &str = r#"{"model":"mock-small","max_tokens":64,"stream":true,"messages":[]}"#;

/// One streamed step per list of `(delay_ms, text)` chunks.
fn streams(steps: &[&[(u64, &str)]]) -> Scenario {
    let steps: Vec<Value> = steps
        .iter()
        .enumerate()
        .map(|(number, chunks)| {
            let chunks: Vec<Value> = chunks
                .iter()
                .map(|(delay, text)| json!({ "delay_ms": delay, "text": text }))
                .collect();
            json!({
                "id": format!("s{number}"),
                "method": "POST",
                "path": "/v1/messages",
                "response": {
                    "headers": { "content-type": "text/event-stream" },
                    "chunks": chunks,
                },
            })
        })
        .collect();
    serde_json::from_value(json!({ "version": 1, "name": "sse", "steps": steps })).unwrap()
}

impl Harness {
    async fn open(&self) -> LoopbackClient {
        let headers = [("x-api-key", KEY), ("content-type", "application/json")];
        let body = STREAMING.as_bytes();
        let send = LoopbackClient::send_with(&self.addr, "POST", MESSAGES_PATH, &headers, body);
        within(send).await.unwrap()
    }

    /// Waits until `count` runs have ended, and returns their last events.
    async fn ended(&self, count: usize) -> Vec<Event> {
        within(async {
            loop {
                let last: Vec<Event> = self
                    .events()
                    .await
                    .into_iter()
                    .filter_map(|mut events| events.pop())
                    .filter(|e| matches!(e.kind, EventKind::Delivered | EventKind::Failed))
                    .collect();
                if last.len() == count {
                    return last;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
    }

    fn sent_chunks(&self) -> usize {
        let events = self.script.events();
        let chunks = events.iter();
        chunks
            .filter(|e| matches!(e.kind, MockEventKind::Chunk { .. }))
            .count()
    }
}

/// Reads until `length` bytes have arrived.
async fn read(client: &mut LoopbackClient, into: &mut Vec<u8>, length: usize) {
    within(async {
        while into.len() < length {
            into.extend(client.chunk().await.unwrap().unwrap());
        }
    })
    .await;
}

#[tokio::test]
async fn test_b05_2() {
    let cut = STREAM.find("event: some_future_event").unwrap();
    let (head, tail) = STREAM.split_at(cut);
    // Far more than the channel and the sockets can hold.
    let filler = format!(": {}\n\n", "x".repeat(256 * 1024));
    let large = vec![(0, filler.as_str()); 256];
    let clock = FakeClock::new();
    let scenario = streams(&[&[(0, head), (1_000, tail)], &large]);
    let harness = harness_with(scenario, Arc::new(clock.clone())).await;

    let mut client = harness.open().await;
    assert_eq!(client.status(), 200);
    assert_eq!(client.header("content-type"), Some("text/event-stream"));
    // The first text is here while the provider still holds the rest.
    let mut body = Vec::new();
    read(&mut client, &mut body, head.len()).await;
    assert_eq!(body, head.as_bytes());
    clock.wait_for_pending(1).await;
    clock.advance_to(1_000);
    within(async {
        while let Some(chunk) = client.chunk().await.unwrap() {
            body.extend(chunk);
        }
    })
    .await;
    assert_eq!(body, STREAM.as_bytes());

    // By the end of the body the run is settled and recorded, once.
    let events = harness.events().await.remove(0);
    assert!(events.iter().any(|e| e.kind == EventKind::FirstContent));
    let last = events.last().unwrap();
    assert_eq!(last.kind, EventKind::Delivered);
    assert_eq!(last.usage.unwrap().output_tokens, Measure::Measured(7));
    let balance = harness.ledger.balance(project(), LimitScope::Project);
    let balance = balance.await.unwrap();
    assert_eq!((balance.held, balance.unresolved), Default::default());
    assert!(balance.paid > Usd::default());

    // A client that does not read stops the provider being read.
    let before = harness.sent_chunks();
    let paused = harness.open().await;
    let mut sent = 0;
    within(async {
        loop {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let now = harness.sent_chunks() - before;
            if now > 0 && now == sent {
                break;
            }
            sent = now;
        }
    })
    .await;
    assert!(sent < large.len(), "{sent} chunks were read");
    drop(paused);
    harness.ended(2).await;
}

#[tokio::test]
async fn test_b05_3() {
    let start = &STREAM[..STREAM.find("event: some_future_event").unwrap()];
    let error =
        "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n";
    let failing = format!("{start}{error}");
    // All the counts, but no terminal event.
    let unended = &STREAM[..STREAM.find("event: message_stop").unwrap()];
    let clock = FakeClock::new();
    let scenario = streams(&[
        &[(0, &failing)],
        &[(0, unended)],
        &[(0, start), (60_000, "never sent")],
    ]);
    let harness = harness_with(scenario, Arc::new(clock.clone())).await;

    let mut held = Usd::default();
    for (number, (body, outcome)) in [
        (failing.as_str(), "stream_error"),
        (unended, "incomplete_stream"),
        (start, "client_disconnected"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut client = harness.open().await;
        let mut received = Vec::new();
        read(&mut client, &mut received, body.len()).await;
        assert_eq!(received, body.as_bytes(), "{outcome}");
        if outcome == "client_disconnected" {
            // The provider is silent; leaving must still close its connection.
            clock.wait_for_pending(1).await;
            drop(client);
            clock.wait_for_pending(0).await;
        } else {
            assert_eq!(within(client.chunk()).await, Ok(None), "{outcome}");
        }

        let runs = harness.ended(number + 1).await;
        let ended = runs.iter().find(|e| {
            let reason = e.reason_code.as_ref().unwrap();
            reason.as_str() == outcome
        });
        let ended = ended.unwrap();
        assert_eq!(ended.kind, EventKind::Failed, "{outcome}");
        assert_eq!(ended.delivery, Some(DeliveryState::Incomplete));
        assert_eq!(ended.usage.unwrap().output_tokens, Measure::Unknown);

        // The whole hold stays, and the connection's permit is free again.
        let balance = harness.ledger.balance(project(), LimitScope::Project);
        let balance = balance.await.unwrap();
        assert_eq!(balance.paid, Usd::default(), "{outcome}");
        assert!(balance.unresolved > held, "{outcome}");
        held = balance.unresolved;
        assert_eq!(harness.permits.available_permits(), MAX_CONCURRENT_CALLS);
        assert_eq!(harness.script.sends(), number as u64 + 1);
    }
}

/// One whole JSON answer per step.
fn answers(bodies: &[&str]) -> Vec<Value> {
    bodies
        .iter()
        .enumerate()
        .map(|(number, body)| {
            json!({
                "id": format!("a{number}"),
                "method": "POST",
                "path": "/v1/messages",
                "response": {
                    "headers": { "content-type": "application/json" },
                    "chunks": [{ "text": body }],
                },
            })
        })
        .collect()
}

fn scenario(steps: Vec<Value>) -> Scenario {
    serde_json::from_value(json!({ "version": 1, "name": "tools", "steps": steps })).unwrap()
}

fn states(report: &ActionReport) -> Vec<(&str, ActionState)> {
    let actions = report.actions.iter();
    actions.map(|a| (a.native_id.as_str(), a.state)).collect()
}

#[tokio::test]
async fn test_b06_2() {
    use ActionState::{Confirmed, Failed, Unresolved};

    // Two calls, then a stream that stops being read before it ends.
    let cut = STREAM.find("event: message_delta").unwrap();
    let clock = FakeClock::new();
    let mut steps = answers(&[TOOL_RESPONSE]);
    let held = json!({
        "id": "held",
        "method": "POST",
        "path": "/v1/messages",
        "response": {
            "headers": { "content-type": "text/event-stream" },
            "chunks": [
                { "text": &STREAM[..cut] },
                { "delay_ms": 60_000, "text": "never sent" },
            ],
        },
    });
    steps.push(held);
    let harness = harness_with(scenario(steps), Arc::new(clock.clone())).await;

    // Results come in reverse order, and the caller's word proves nothing.
    assert_eq!(harness.post(&[], TOOL_REQUEST).await.status, 200);
    let report = harness.reports.0.lock().unwrap()[0].clone();
    let expected = [
        ("toolu_a", Unresolved),
        ("toolu_b", Unresolved),
        ("toolu_c", ActionState::Requested),
    ];
    assert_eq!(states(&report), expected);
    assert_eq!((report.untrusted_results, report.unmatched_results), (3, 1));
    assert!(report.actions.iter().all(|a| a.evidence_ref.is_none()));

    // The same transcript from a caller the server trusts.
    let trace = TraceId::generate().unwrap();
    let body = NativeEnvelope::parse(Protocol::AnthropicMessages, TOOL_REQUEST.as_bytes()).unwrap();
    let mut log = ActionLog::new(project(), None);
    let index = blocks::index(&body, &trace).unwrap();
    index.transcript(&mut log, Trust::TrustedExecutor);
    let trusted = log.report(report.run_id.clone(), trace.clone());
    assert_eq!(
        states(&trusted),
        [("toolu_a", Confirmed), ("toolu_b", Failed)]
    );
    assert_eq!(trusted.unmatched_results, 1);
    // A second result, even the same one, takes the proof away.
    index.transcript(&mut log, Trust::TrustedExecutor);
    assert!(log.actions().all(|a| a.state == Unresolved));

    let mut client = harness.open().await;
    let mut received = Vec::new();
    read(&mut client, &mut received, cut).await;
    clock.wait_for_pending(1).await;
    drop(client);
    clock.wait_for_pending(0).await;
    harness.ended(2).await;
    within(async {
        while harness.reports.0.lock().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let interrupted = harness.reports.0.lock().unwrap()[1].clone();
    assert_eq!(states(&interrupted), [("toolu_synthetic", Unresolved)]);
    assert_eq!(harness.script.sends(), 2);
}

#[tokio::test]
async fn test_b06_3() {
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("ran");
    let response = TOOL_RESPONSE.replace("MARKER", marker.to_str().unwrap());
    let steps = answers(&[&response, &response]);
    let harness = harness_with(scenario(steps), Arc::new(SystemClock::default())).await;

    // Hosted tools are refused before anything is sent.
    for extra in [
        r#""tools":[{"type":"web_search_20250305","name":"web_search"}]"#,
        r#""tools":[{"type":"text_editor_20250124","name":"str_replace_editor"}]"#,
        r#""mcp_servers":[{"type":"url","url":"https://mcp.invalid","name":"m"}]"#,
    ] {
        let body = format!(r#"{{"model":"mock-small","max_tokens":8,"messages":[],{extra}}}"#);
        let reply = harness.post(&[], &body).await;
        assert!(reply.status >= 400, "{extra}");
        let reason = &reply.json()["error"]["fields"][0]["reason"];
        assert_eq!(reason, "hosted_tool_not_approved", "{extra}");
    }
    assert_eq!(harness.script.sends(), 0);

    let reply = harness.post(&[], TOOL_REQUEST).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body, response.as_bytes());
    assert_eq!(harness.script.requests()[0].body, TOOL_REQUEST.as_bytes());

    // A tool the caller runs is sent, with its overhead in the cost bound.
    let bash = r#"{"model":"mock-small","max_tokens":8,"messages":[],"tools":[{"type":"bash_20250124","name":"bash"}]}"#;
    let bound = Request::read(bash.as_bytes()).unwrap().max_input_tokens;
    assert_eq!(bound, Some(bash.len() as u64 + 1_000 + 804 + 325));
    assert_eq!(harness.post(&[], bash).await.status, 200);
    assert_eq!(harness.script.sends(), 2);

    // Only text outside signed history may be changed.
    let trace = TraceId::generate().unwrap();
    let body = NativeEnvelope::parse(Protocol::AnthropicMessages, TOOL_REQUEST.as_bytes()).unwrap();
    let index = blocks::index(&body, &trace).unwrap();
    for block in index.blocks.iter().filter(|b| b.protected) {
        let error = index.check_transform(&block.span, &trace).unwrap_err();
        assert_eq!(error.safe().code, ErrorCode::Unsupported);
    }
    let last = index.blocks.last().unwrap();
    assert!(!last.protected);
    index.check_transform(&last.span, &trace).unwrap();
    let other = NativeEnvelope::opaque(
        Protocol::OpenaiChatCompletions,
        TOOL_REQUEST.as_bytes().to_vec(),
    );
    assert!(blocks::index(&other, &trace).is_err());

    // Nothing but IDs, states and counts reaches the sink, and nothing ran.
    let reports = harness.reports.0.lock().unwrap();
    let told = serde_json::to_string(&*reports).unwrap();
    for private in [
        "PRIVATE",
        "private plan",
        "apply_patch",
        "bash",
        "touch",
        "iVBOR",
    ] {
        assert!(!told.contains(private), "{private}");
    }
    assert!(!marker.exists());
}

#[tokio::test]
async fn caller_handles_group_turns_and_stay_local() {
    let harness = harness().await;
    let handles = [
        ("x-zipthink-session", "ses_caller"),
        ("x-zipthink-task", "task_caller"),
    ];
    let bad = [("x-zipthink-task", "two words")];
    assert_eq!(harness.post(&bad, REQUEST).await.status, 400);
    assert_eq!(harness.script.sends(), 0);
    // The mock answers the first and rejects the second: both are turns.
    for _ in 0..2 {
        harness.post(&handles, REQUEST).await;
    }
    assert_eq!(harness.script.sends(), 2);
    let page = PageRequest::first(PageRequest::MAX_LIMIT);
    let runs = harness.store.runs(project(), page).await.unwrap();
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|r| r.task_id.as_str() == "task_caller"));
    for sent in harness.script.requests() {
        assert!(
            sent.headers
                .iter()
                .all(|(n, _)| !n.starts_with("x-zipthink"))
        );
    }
}

/// The verified shorter input goes out like any native request, and only
/// through the seam that nothing a client sends can open.
#[tokio::test]
async fn test_e08_2() {
    let log = "WARN retrying source map lookup\n".repeat(200);
    let asked = json!({"model": "mock-small", "max_tokens": 64, "stream": true,
        "temperature": 0.5, "messages": [{"role": "user", "content": [
            {"type": "document",
                "source": {"type": "text", "media_type": "text/plain", "data": &log}},
            {"type": "text", "text": "Why did CI fail?"}]}]})
    .to_string();
    // The second answer reads like a request for more of the input.
    let wanting = concat!(
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,",
        "\"delta\":{\"type\":\"text_delta\",\"text\":",
        "\"I need more context: please send lines 2-200 of s1.\"}}\n\n",
    );
    let cut = STREAM.find("event: message_stop").unwrap();
    let (head, last) = STREAM.split_at(cut);
    let headers = [
        ("x-api-key", KEY),
        ("content-type", "application/json"),
        ("anthropic-version", "2023-06-01"),
        // Nothing a client says turns the strategy on.
        ("x-zipthink-input", "local"),
        ("x-zipthink-mode", "compare"),
    ];
    let mut received = Vec::new();
    let open: fn(MessagesParts) -> Arc<Messages> = Messages::with_local_input;
    for (route, reduced) in [(open, true), (Messages::new, false)] {
        let clock = FakeClock::new();
        let scenario = streams(&[&[(0, head), (1_000, last)], &[(0, wanting)]]);
        let harness = harness_on(scenario, Arc::new(clock.clone()), route).await;
        let send = LoopbackClient::send_with(
            &harness.addr,
            "POST",
            MESSAGES_PATH,
            &headers,
            asked.as_bytes(),
        );
        let mut client = within(send).await.unwrap();
        let mut body = Vec::new();
        // The text is here while the provider still holds the last event.
        read(&mut client, &mut body, head.len()).await;
        assert_eq!(body, head.as_bytes());
        clock.wait_for_pending(1).await;
        clock.advance_to(1_000);
        within(async {
            while let Some(chunk) = client.chunk().await.unwrap() {
                body.extend(chunk);
            }
        })
        .await;
        received.push(body);
        harness.ended(1).await;

        let again = harness.post(&[], &asked).await;
        assert_eq!(again.body, wanting.as_bytes());
        harness.ended(2).await;
        // One send for each request: that answer started nothing.
        assert_eq!(harness.script.sends(), 2);

        let sent = &harness.script.requests()[0];
        assert!(sent.headers.iter().any(|(n, _)| n == "anthropic-version"));
        assert!(
            sent.headers
                .iter()
                .all(|(n, _)| !n.starts_with("x-zipthink"))
        );
        if !reduced {
            assert_eq!(sent.body, asked.as_bytes());
            continue;
        }
        assert!(sent.body.len() < asked.len() / 2);
        let mut out: Value = serde_json::from_slice(&sent.body).unwrap();
        let mut full: Value = serde_json::from_str(&asked).unwrap();
        // Only the log differs.
        let data = "/messages/0/content/0/source/data";
        for body in [&mut out, &mut full] {
            *body.pointer_mut(data).unwrap() = Value::Null;
        }
        assert_eq!(out, full);
        let events = harness.events().await;
        let shown = format!("{events:?}");
        assert!(shown.contains("input_reduced") && !shown.contains("source map"));
    }
    assert_eq!(received[0], STREAM.as_bytes());
    assert_eq!(received[0], received[1]);
}
