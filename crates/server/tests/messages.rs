//! Native Messages forwarding over real sockets, against the mock provider.

use std::{net::SocketAddr, sync::Arc};

use serde_json::{Value, json};
use tempfile::TempDir;
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{
    Event, InstallationConfig, Limit, LimitScope, PageRequest, ProjectId, RunStore,
    builtin_registry, policy::Usd,
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::Transport;
use zipthink_runtime::Coordinator;
use zipthink_server::{
    Authenticator, Gateway, MESSAGES_PATH, Messages, MessagesParts, Shutdown, SystemClock,
    TRACE_HEADER, bind, content_routes, messages_routes,
};
use zipthink_store::{Persistence, resolve};
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const KEY: &str = "zt-test-project-key-0123456789";
const REQUEST: &str = include_str!("../../../fixtures/anthropic/request.json");
const SCENARIO: &str = include_str!("../../../fixtures/anthropic/messages.json");
const PRICES: &str = include_str!("../../../config/prices/synthetic.json");

struct Harness {
    addr: String,
    auth: Arc<Authenticator>,
    store: Arc<dyn RunStore>,
    ledger: Ledger,
    script: Arc<Script>,
    scenario: Scenario,
    content: Arc<zipthink_store::ContentStore>,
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
    // Price rows are dated, so the route needs the real date.
    let clock = Arc::new(SystemClock::default());
    let scenario: Scenario = serde_json::from_str(SCENARIO).unwrap();
    let script = Script::new(scenario.clone()).unwrap();
    script.record_requests();
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let upstream = MockServer::bind(script.clone(), clock.clone(), addr)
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
    let messages = Messages::new(MessagesParts {
        coordinator: Coordinator::new(clock.clone(), Some(ledger.clone())),
        store: store.clone(),
        capture: None,
        transport: Some(transport.unwrap()),
        provider: "mock".into(),
        prices: RateSheet::parse(PRICES).unwrap(),
        price_connection: "mock".into(),
        policy,
        registry: builtin_registry().unwrap(),
        clock,
    });
    let control = content_routes(content.clone());
    let (addr, auth) = serve(project(), |gateway| {
        gateway
            .native_routes(messages_routes(messages))
            .control_routes(control)
    })
    .await;
    Harness {
        addr,
        auth,
        store,
        ledger,
        script,
        scenario,
        content,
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
    let streaming = r#"{"model":"mock-small","max_tokens":8,"stream":true,"messages":[]}"#;
    let blocked = r#"{"model":"mock-large","max_tokens":8,"messages":[]}"#;
    for (body, field) in [
        (without_model, "model"),
        (duplicate, "body"),
        (streaming, "stream"),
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
