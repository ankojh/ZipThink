//! What a run records about its send, and the paged read of captured content.

use std::{sync::Arc, time::Duration};

use serde_json::{Value, json};
use tokio::sync::Semaphore;
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{
    InstallationConfig, Limit, LimitScope, ProjectId, builtin_registry, policy::Usd,
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::Transport;
use zipthink_runtime::Coordinator;
use zipthink_server::{
    Authenticator, Gateway, MAX_CONCURRENT_CALLS, MESSAGES_PATH, Messages, MessagesParts, Shutdown,
    SystemClock, TRACE_HEADER, bind, content_routes, messages_routes, trace_routes,
};
use zipthink_store::{CaptureSettings, Persistence, resolve};
use zipthink_test_support::{LoopbackClient, within};

const KEY: &str = "zt-test-project-key-0123456789";
const PRICES: &str = include_str!("../../../config/prices/synthetic.json");
const WARNING: &str = "warning: cache entry ignored because its digest is stale";

struct Gate {
    addr: String,
    origin: String,
    auth: Arc<Authenticator>,
    _upstream: MockServer,
    _directory: tempfile::TempDir,
}

/// A gateway whose Messages route shortens input, with or without capture.
async fn gateway(capture: bool) -> Gate {
    let clock = Arc::new(SystemClock::default());
    let reply = json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": "mock-small",
        "content": [{"type": "text", "text": "The address was unset."}],
        "stop_reason": "end_turn", "usage": {"input_tokens": 40, "output_tokens": 12},
    });
    let scenario = json!({"version": 1, "name": "one", "steps": [{
        "id": "text", "method": "POST", "path": "/v1/messages",
        "response": {"status": 200, "headers": {"content-type": "application/json"},
                     "chunks": [{"text": reply.to_string()}]},
    }]});
    let script = Script::new(serde_json::from_value::<Scenario>(scenario).unwrap()).unwrap();
    let upstream = MockServer::bind(script, clock.clone(), ([127, 0, 0, 1], 0).into())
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
    capture_content: {capture}
"#,
        upstream.addr()
    );
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let policy = config.effective_policy().policy().clone();
    let directory = tempfile::tempdir().unwrap();
    let settings = capture.then(|| CaptureSettings {
        key_ref: "CONTENT_KEY".into(),
        keys: Arc::new(|_| Some("7a".repeat(32).into())),
        ttl: Duration::from_secs(600),
        secrets: Vec::new(),
    });
    let data = directory.path().join("data");
    let (store, content) = match resolve(&policy, &data, settings, clock.clone()).await {
        Ok(Persistence::Metadata(store, content) | Persistence::Capture(store, content)) => {
            (store, content)
        }
        _ => panic!("expected a database"),
    };
    let ledger = Ledger::open(store.clone(), clock.clone()).await.unwrap();
    let project = ProjectId::new("prj_test").unwrap();
    let limit = Limit::Cap(Usd::from_nanos(1_000_000_000).unwrap());
    ledger
        .set_limit(project.clone(), LimitScope::Project, limit)
        .await
        .unwrap();
    let transport = Transport::new(config.connection("mock").unwrap(), Arc::new(|_| None));
    let messages = Messages::with_local_input(MessagesParts {
        coordinator: Coordinator::new(clock.clone(), Some(ledger)),
        store: store.clone(),
        capture: capture.then_some(content.clone()),
        transport: Some(transport.unwrap()),
        provider: "mock".into(),
        prices: RateSheet::parse(PRICES).unwrap(),
        price_connection: "mock".into(),
        policy,
        registry: builtin_registry().unwrap(),
        sink: None,
        clock: clock.clone(),
        permits: Arc::new(Semaphore::new(MAX_CONCURRENT_CALLS)),
    });
    let control = content_routes(content).merge(trace_routes(Some(store), clock.clone()).unwrap());
    let auth = Authenticator::new(project, clock);
    let auth = Arc::new(auth.with_project_key(KEY).unwrap());
    let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.addr().to_string();
    let gateway = Gateway::new(auth.clone())
        .native_routes(messages_routes(messages))
        .control_routes(control);
    tokio::spawn(gateway.serve(listener, Shutdown::new()));
    Gate {
        origin: format!("http://{addr}"),
        addr,
        auth,
        _upstream: upstream,
        _directory: directory,
    }
}

struct Reply {
    status: u16,
    cookie: Option<String>,
    cache: Option<String>,
    trace: Option<String>,
    body: Value,
}

async fn send(
    gate: &Gate,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Reply {
    within(async {
        let body = body.as_bytes();
        let mut client = LoopbackClient::send_with(&gate.addr, method, path, headers, body)
            .await
            .unwrap();
        let mut bytes = Vec::new();
        while let Some(chunk) = client.chunk().await.unwrap() {
            bytes.extend(chunk);
        }
        Reply {
            status: client.status(),
            cookie: client.header("set-cookie").map(str::to_owned),
            cache: client.header("cache-control").map(str::to_owned),
            trace: client.header(TRACE_HEADER).map(str::to_owned),
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    })
    .await
}

/// A CI log with many equal warnings around one error.
fn request() -> String {
    let mut log = format!("{WARNING}\n").repeat(200);
    log.push_str("étape 🚀 error: API_BASE_URL is not set\n");
    log.push_str(&format!("{WARNING}\n").repeat(200));
    json!({"model": "mock-small", "max_tokens": 100, "messages": [
        {"role": "user", "content": "Run the tests."},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "run", "input": {}}]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": log}]},
        {"role": "assistant", "content": "The run finished."},
        {"role": "user", "content": "Why did CI fail?"},
    ]})
    .to_string()
}

/// Sends the request, signs a browser in and returns the run's trace.
async fn run(gate: &Gate) -> (String, String, String, Value) {
    let headers = [("x-api-key", KEY), ("content-type", "application/json")];
    let answer = send(gate, "POST", MESSAGES_PATH, &headers, &request()).await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    let trace = answer.trace.unwrap();
    let code = json!({ "code": gate.auth.issue_code().unwrap().expose() }).to_string();
    let origin = [("origin", gate.origin.as_str())];
    let session = send(gate, "POST", "/zipthink/v1/session", &origin, &code).await;
    let cookie = session
        .cookie
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let csrf = session.body["csrf_token"].as_str().unwrap().to_owned();
    let path = format!("/zipthink/v1/traces/{trace}");
    let detail = send(gate, "GET", &path, &[("cookie", &cookie)], "").await;
    assert_eq!(detail.status, 200, "{}", detail.body);
    (path, cookie, csrf, detail.body)
}

#[tokio::test]
async fn test_h04_1() {
    let (held, bare) = (gateway(true).await, gateway(false).await);
    let (path, cookie, csrf, with) = run(&held).await;
    let (bare_path, bare_cookie, _, without) = run(&bare).await;

    // The metadata counts agree, whether or not content was kept.
    let counted = |trace: &Value| {
        let mut record = trace["changes"].clone();
        record.as_object_mut().unwrap().remove("attempt_id");
        record
    };
    assert_eq!(counted(&with), counted(&without));
    let record = &with["changes"];
    assert_eq!(record["sent"], "reduced");
    assert_eq!(record["decision"], "not_made");
    assert_eq!(record["attempt_id"], with["attempts"][0]["attempt_id"]);
    assert!(record["sent_size"].as_u64() < record["original_size"].as_u64());
    assert!(!record["changes"].as_array().unwrap().is_empty());
    assert!(!record.to_string().contains("warning"));
    assert_eq!(with["capture"]["sent"], "captured");
    assert_eq!(with["capture"]["decision"], "not_captured");
    assert_eq!(without["capture"]["sent"], "not_captured");

    let signed = [("cookie", cookie.as_str())];
    let read = |query: String| {
        let path = format!("{path}/content?{query}");
        let held = &held;
        async move { send(held, "GET", &path, &signed, "").await }
    };
    let first = read("stage=request".into()).await;
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.cache.as_deref(), Some("private, no-store"));
    // Each range is exactly what was replaced or relied on.
    let text = first.body["text"].as_str().unwrap();
    let range = &first.body["ranges"][0];
    let at = |name: &str| usize::try_from(range[name].as_u64().unwrap()).unwrap();
    assert!(text[at("start")..at("end")].contains(WARNING));
    assert_eq!(first.body["unlocated"], json!([]));
    let cursor = first.body["next_cursor"].as_str().unwrap().to_owned();
    let next = format!("stage=request&cursor={cursor}");
    assert_eq!(read(next.clone()).await.status, 200);
    // A cursor serves its own stage only.
    let other = read(format!("stage=sent&cursor={cursor}")).await;
    assert_eq!(other.status, 404);
    let sent = read("stage=sent".into()).await.body;
    assert_ne!(sent["text"], first.body["text"]);
    let answer = read("stage=response".into()).await.body;
    assert!(
        answer["text"]
            .as_str()
            .unwrap()
            .contains("address was unset")
    );

    // The project key reads nothing, and a run without capture has nothing.
    let url = format!("{path}/content?stage=request");
    let keyed = send(&held, "GET", &url, &[("x-api-key", KEY)], "").await;
    assert!(matches!(keyed.status, 401 | 403), "{}", keyed.status);
    let url = format!("{bare_path}/content?stage=request");
    let none = send(&bare, "GET", &url, &[("cookie", &bare_cookie)], "").await;
    assert_eq!(none.status, 404);

    let headers = [
        ("cookie", cookie.as_str()),
        ("origin", held.origin.as_str()),
        ("x-zipthink-csrf", csrf.as_str()),
    ];
    let url = format!("{path}/content");
    let deleted = send(&held, "DELETE", &url, &headers, "").await;
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    let late = read(next).await;
    assert_eq!(late.status, 404);
    assert!(!late.body.to_string().contains(WARNING));
}
