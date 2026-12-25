//! Native Chat Completions over real sockets, against the mock provider.

use std::{net::SocketAddr, sync::Arc};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Semaphore;
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{
    Event, EventKind, InstallationConfig, Limit, LimitScope, NativeEnvelope, PageRequest,
    ProjectId, Protocol, RunStore, builtin_registry,
    capability::{NativeFeatures, Target, resolve_capabilities},
    policy::Usd,
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::{Transport, openai::chat};
use zipthink_runtime::Coordinator;
use zipthink_server::{
    Authenticator, CHAT_PATH, Gateway, MAX_CONCURRENT_CALLS, Messages, MessagesParts, Shutdown,
    SystemClock, bind, chat_routes,
};
use zipthink_store::{Persistence, resolve};
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const KEY: &str = "zt-test-project-key-0123456789";
const REQUEST: &str = include_str!("../../../fixtures/openai/chat/request.json");
const RESPONSE: &str = include_str!("../../../fixtures/openai/chat/response.json");
const TOOLS: &str = include_str!("../../../fixtures/openai/chat/tools.sse");
const PRICES: &str = include_str!("../../../config/prices/synthetic.json");
const STREAMING: &str =
    r#"{"model":"mock-small","n":2,"max_completion_tokens":64,"stream":true,"messages":[]}"#;

struct Harness {
    addr: String,
    store: Arc<dyn RunStore>,
    ledger: Ledger,
    script: Arc<Script>,
    _upstream: MockServer,
    _directory: TempDir,
}

fn project() -> ProjectId {
    ProjectId::new("prj_test").unwrap()
}

/// One scripted answer of the mock per `(content type, chunks)`.
fn answers(steps: &[(&str, &[(u64, &str)])]) -> Scenario {
    let steps: Vec<Value> = steps
        .iter()
        .enumerate()
        .map(|(number, (kind, chunks))| {
            let chunks: Vec<Value> = chunks
                .iter()
                .map(|(delay, text)| json!({ "delay_ms": delay, "text": text }))
                .collect();
            json!({
                "id": format!("s{number}"),
                "method": "POST",
                "path": CHAT_PATH,
                "response": { "headers": { "content-type": kind }, "chunks": chunks },
            })
        })
        .collect();
    serde_json::from_value(json!({ "version": 1, "name": "chat", "steps": steps })).unwrap()
}

/// A gateway whose chat route, if `configured`, is the mock, under a policy
/// that allows the connections in `allowed`.
async fn harness(scenario: Scenario, configured: bool, allowed: &str) -> Harness {
    let clock = Arc::new(SystemClock::default());
    let script = Script::new(scenario).unwrap();
    script.record_requests();
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let upstream = MockServer::bind(script.clone(), Arc::new(SystemClock::default()), addr)
        .await
        .unwrap();
    let yaml = format!(
        r#"
version: 1
project: prj_test
selected: claude
connections:
  - alias: claude
    provider: mock
    base_url: "http://{address}"
    auth: {{kind: none}}
    models: [mock-small]
  - alias: mock
    provider: mock
    base_url: "http://{address}"
    auth: {{kind: none}}
    models: [mock-small]
openai: mock
policy:
  version: 1
  mode: observe
  limits:
    deadline_ms: 30000
    max_spend_usd: "1"
  privacy:
    allowed_connections: [{allowed}]
"#,
        address = upstream.addr()
    );
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let policy = config.effective_policy().policy().clone();
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let Ok(Persistence::Metadata(store, _)) = resolve(&policy, &data, None, clock.clone()).await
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
    let route = configured.then(|| {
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
        Messages::chat_completions(parts, None)
    });
    let auth = Authenticator::new(project(), Arc::new(FakeClock::new()));
    let auth = Arc::new(auth.with_project_key(KEY).unwrap());
    let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.addr().to_string();
    let gateway = Gateway::new(auth).native_routes(chat_routes(route));
    tokio::spawn(gateway.serve(listener, Shutdown::new()));
    Harness {
        addr,
        store,
        ledger,
        script,
        _upstream: upstream,
        _directory: directory,
    }
}

impl Harness {
    async fn open(&self, body: &str) -> LoopbackClient {
        let bearer = format!("Bearer {KEY}");
        let headers = [
            ("authorization", bearer.as_str()),
            ("content-type", "application/json"),
        ];
        let body = body.as_bytes();
        let send = LoopbackClient::send_with(&self.addr, "POST", CHAT_PATH, &headers, body);
        within(send).await.unwrap()
    }

    async fn post(&self, body: &str) -> (u16, Vec<u8>) {
        let mut client = self.open(body).await;
        let mut bytes = Vec::new();
        within(async {
            while let Ok(Some(chunk)) = client.chunk().await {
                bytes.extend(chunk);
            }
        })
        .await;
        (client.status(), bytes)
    }

    /// Waits for `count` runs to end and returns the reason of each.
    async fn ended(&self, count: usize) -> Vec<String> {
        within(async {
            loop {
                let page = PageRequest::first(PageRequest::MAX_LIMIT);
                let mut last: Vec<Event> = Vec::new();
                for run in self.store.runs(project(), page).await.unwrap() {
                    let events = self.store.events(project(), run.id, 0, 100).await.unwrap();
                    last.extend(events.into_iter().map(|(_, event)| event).next_back());
                }
                last.retain(|e| matches!(e.kind, EventKind::Delivered | EventKind::Failed));
                if last.len() == count {
                    let reason = |e: &Event| e.reason_code.as_ref().unwrap().as_str().to_owned();
                    let mut reasons: Vec<String> = last.iter().map(reason).collect();
                    reasons.sort_unstable();
                    return reasons;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
    }

    /// Money that is held or unresolved, and money that is paid.
    async fn money(&self) -> (u128, u128) {
        let balance = self.ledger.balance(project(), LimitScope::Project);
        let balance = balance.await.unwrap();
        let open = balance.held.nanos() + balance.unresolved.nanos();
        (open.into(), balance.paid.nanos().into())
    }
}

#[tokio::test]
async fn test_i01_1() {
    let scenario = answers(&[("application/json", &[(0, RESPONSE)])]);
    let gateway = harness(scenario.clone(), true, "claude, mock").await;

    // Unbounded cost and provider-side work are refused before anything is sent.
    for (body, field) in [
        (
            r#"{"model":"mock-small","messages":[]}"#,
            "max_completion_tokens",
        ),
        (
            r#"{"model":"mock-small","max_tokens":8,"web_search_options":{},"messages":[]}"#,
            "web_search_options",
        ),
    ] {
        let (status, reply) = gateway.post(body).await;
        let reply: Value = serde_json::from_slice(&reply).unwrap();
        assert_eq!(status / 100, 4, "{body}");
        assert_eq!(reply["error"]["fields"][0]["field"], field, "{body}");
    }
    // On a paid connection the tier that sets the price has to be named.
    let tier = chat::Refusal::Unbounded("service_tier", "set_to_default");
    assert_eq!(chat::Request::read(REQUEST.as_bytes(), true), Err(tier));
    // Nor may it hold a field that the bounds are not known to cover.
    let unlisted = br#"{"max_tokens":8,"service_tier":"default","x_future_option":1}"#;
    let refusal = chat::Refusal::Unbounded("body", "cost_cannot_be_bounded_remove_unlisted_fields");
    assert_eq!(chat::Request::read(unlisted, true), Err(refusal));
    assert_eq!(gateway.script.sends(), 0);

    let (status, reply) = gateway.post(REQUEST).await;
    assert_eq!(status, 200);
    assert_eq!(reply, RESPONSE.as_bytes());
    assert_eq!(gateway.script.sends(), 1);
    let sent = &gateway.script.requests()[0];
    assert_eq!(sent.path, CHAT_PATH);
    assert_eq!(sent.body, REQUEST.as_bytes());
    for (name, value) in &sent.headers {
        assert!(!name.starts_with("anthropic-") && name != "authorization");
        assert!(!value.windows(KEY.len()).any(|w| w == KEY.as_bytes()));
    }
    assert_eq!(gateway.ended(1).await, ["completed_transport"]);

    // The one published capability row: a single-choice text request, unedited.
    let text = r#"{"model":"mock-small","max_completion_tokens":8,
        "messages":[{"role":"user","content":"Why did CI fail?"}]}"#;
    let envelope = NativeEnvelope::opaque(Protocol::OpenaiChatCompletions, text.as_bytes());
    let target = Target {
        provider: "mock",
        endpoint: CHAT_PATH,
        api_version: Some("v1"),
    };
    let registry = builtin_registry().unwrap();
    let row = resolve_capabilities(&registry, &target, &NativeFeatures::of(&envelope));
    assert_eq!(row.fixture_id.as_deref(), Some("mock-chat-text"));
    assert!(row.allowed_ops.is_empty());

    // Neither a missing OpenAI connection nor one the policy does not list
    // falls back to another connection.
    for (configured, allowed) in [(false, "claude, mock"), (true, "claude")] {
        let refused = harness(scenario.clone(), configured, allowed).await;
        let (status, _) = refused.post(REQUEST).await;
        assert_eq!(status / 100, 4, "{configured} {allowed}");
        assert_eq!(refused.script.sends(), 0, "{configured} {allowed}");
    }
}

#[tokio::test]
async fn test_i01_2() {
    // The observer is fed a byte at a time.
    let mut observer = chat::Observer::new(Some(1 << 20));
    let mut usage = 0;
    for byte in TOOLS.as_bytes() {
        let events = observer.observe_chunk(std::slice::from_ref(byte));
        usage += events.iter().filter(|e| e.usage.is_some()).count();
    }
    assert_eq!(usage, 1);
    assert!(observer.is_complete());
    let ids: Vec<String> = observer
        .tool_calls()
        .into_iter()
        .map(|call| {
            assert!(call.complete);
            call.id.unwrap().as_str().to_owned()
        })
        .collect();
    assert_eq!(ids, ["call_a0", "call_a1", "call_b0"]);
    let whole: Value = serde_json::from_slice(&observer.into_message().unwrap()).unwrap();
    let arguments = |choice: usize, call: usize| {
        let call = &whole["choices"][choice]["message"]["tool_calls"][call];
        call["function"]["arguments"].clone()
    };
    assert_eq!(arguments(0, 0), r#"{"city":"Oslo"}"#);
    assert_eq!(arguments(0, 1), r#"{"zone":"CET"}"#);
    assert_eq!(arguments(1, 0), r#"{"city":"Rome"}"#);
    assert_eq!(whole["usage"]["total_tokens"], 70);

    // Cut before the second choice ends: incomplete, though `[DONE]` follows.
    let cut = TOOLS.find(r#"{"index":1,"delta":{},"#).unwrap();
    let cut = TOOLS[..cut].rfind("data: ").unwrap();
    let mut early = chat::Observer::new(None);
    early.observe_chunk(&TOOLS.as_bytes()[..cut]);
    early.observe_chunk(b"data: [DONE]\n\n");
    assert!(!early.is_complete());

    let stream = "text/event-stream";
    let scenario = answers(&[(stream, &[(0, TOOLS)]), (stream, &[(0, &TOOLS[..cut])])]);
    let gateway = harness(scenario, true, "claude, mock").await;
    assert_eq!(gateway.post(STREAMING).await, (200, TOOLS.into()));
    let first = gateway.ended(1).await;
    assert_eq!(first, ["completed_transport"]);
    let (open, paid) = gateway.money().await;
    assert_eq!(open, 0);
    assert!(paid > 0);

    let (_, partial) = gateway.post(STREAMING).await;
    assert_eq!(partial, &TOOLS.as_bytes()[..cut]);
    let reasons = gateway.ended(2).await;
    assert!(
        reasons.contains(&"incomplete_stream".to_owned()),
        "{reasons:?}"
    );
    // The hold stays, and there was no second call to the provider.
    let (open, unchanged) = gateway.money().await;
    assert!(open > 0);
    assert_eq!(unchanged, paid);
    assert_eq!(gateway.script.sends(), 2);
}

#[tokio::test]
async fn test_i01_3() {
    let done = "data: [DONE]\n\n";
    let start = TOOLS.find(r#""choices":[],"#).unwrap();
    let start = TOOLS[..start].rfind("data: ").unwrap();
    let usage = TOOLS[start..].strip_suffix(done).unwrap();
    let repeated = format!("{}{usage}{usage}{done}", &TOOLS[..start]);
    let missing = format!("{}{done}", &TOOLS[..start]);
    let refusal = concat!(
        r#"data: {"id":"chatcmpl-no","choices":[{"index":0,"delta":{"refusal":"No."},"finish_reason":"stop"}]}"#,
        "\n\n",
        r#"data: {"id":"chatcmpl-no","choices":[],"usage":{"prompt_tokens":40,"completion_tokens":30,"total_tokens":70}}"#,
        "\n\ndata: [DONE]\n\n"
    );
    let head = &TOOLS[..start];
    let stream = "text/event-stream";
    let scenario = answers(&[
        (stream, &[(0, TOOLS)]),
        (stream, &[(0, &repeated)]),
        (stream, &[(0, &missing)]),
        (stream, &[(0, refusal)]),
        (stream, &[(0, head), (20_000, done)]),
    ]);
    let gateway = harness(scenario, true, "claude, mock").await;

    // The client sees the provider's IDs, finish reasons and order.
    assert_eq!(gateway.post(STREAMING).await, (200, TOOLS.into()));
    gateway.ended(1).await;
    let (_, once) = gateway.money().await;

    assert_eq!(
        gateway.post(STREAMING).await,
        (200, repeated.clone().into())
    );
    gateway.ended(2).await;
    let (open, twice) = gateway.money().await;
    assert_eq!(open, 0);
    assert_eq!(twice, 2 * once);

    // Without usage nothing is charged and nothing is released.
    assert_eq!(gateway.post(STREAMING).await, (200, missing.clone().into()));
    gateway.ended(3).await;
    let (unknown, paid) = gateway.money().await;
    assert!(unknown > 0);
    assert_eq!(paid, twice);

    assert_eq!(gateway.post(STREAMING).await, (200, refusal.into()));
    assert!(gateway.ended(4).await.contains(&"refusal".to_owned()));

    // The client goes away in the middle of an answer.
    let (held, paid) = gateway.money().await;
    let mut client = gateway.open(STREAMING).await;
    within(client.chunk()).await.unwrap().unwrap();
    drop(client);
    gateway.ended(5).await;
    let (after, unchanged) = gateway.money().await;
    assert!(after > held);
    assert_eq!(unchanged, paid);
    assert_eq!(gateway.script.sends(), 5);
}
