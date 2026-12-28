use std::{
    net::SocketAddr,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
};

use serde_json::{Value, json};
use zipthink_fixtures::{MockProvider, MockServer, Scenario, Script};
use zipthink_providers::Transport;
use zipthink_runtime::Coordinator;
use zipthink_sdk::*;
use zipthink_server::{
    Authenticator, Gateway, NativeRoute, RESPONSES_PATH, RouteParts, Shutdown, bind,
    responses_routes,
};
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const KEY: &str = "zt-test-project-key-0123456789";
const PRICES: &str = include_str!("../../../config/prices/synthetic.json");
/// The mock costs nothing, so no ledger is needed.
const FREE: &str = r#"{"version":"free-1","synthetic":true,"rows":[{"connection":"mock",
"model":"mock-small","currency":"USD","tier":"standard","location":"global",
"effective_from":"2020-01-01",
"per_mtok":{"input":"0","cache_read":"0","cache_write":"0","output":"0"}}]}"#;
const CI: &str = include_str!("../../../fixtures/suites/core/shared/ci-01.txt");
const ASK: &str = "Do not edit any files. Explain why CI failed. Tell me if the fix is confirmed.";
const CONTRACT: &str = include_str!("../../../contracts/v1/sdk/sdk.json");
const ERRORS: &str = include_str!("../../../contracts/v1/error.schema.json");
const ANSWER: &str = r#"{"id":"resp_1","object":"response","model":"mock-small","status":"completed","output":[{"id":"msg_1","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"A missing file.","annotations":[]}]}],"usage":{"input_tokens":40,"output_tokens":12}}"#;

fn root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn config(base_url: Option<SocketAddr>) -> InstallationConfig {
    let base_url = base_url.map_or(String::new(), |addr| {
        format!("base_url: \"http://{addr}\", ")
    });
    let yaml = format!(
        r#"
version: 1
project: prj_test
selected: mock
connections:
  - {{alias: mock, provider: mock, {base_url}auth: {{kind: none}}, models: [mock-small]}}
policy:
  version: 1
  mode: observe
  limits: {{deadline_ms: 30000, max_spend_usd: "1"}}
  privacy: {{allowed_connections: [mock], source_retention: request}}
"#
    );
    InstallationConfig::from_yaml(yaml.as_bytes()).unwrap()
}

fn scope(operations: &[Operation]) -> Principal {
    Principal {
        principal: PrincipalId::new("prn_app").unwrap(),
        project: ProjectId::new("prj_test").unwrap(),
        operations: operations.iter().copied().collect(),
    }
}

/// A whole answer, then a stream whose second chunk never comes on a
/// [`FakeClock`].
fn scenario() -> Scenario {
    let step = |id: &str, kind: &str, chunks: Value| {
        json!({"id": id, "method": "POST", "path": RESPONSES_PATH, "response": {
            "status": 200, "headers": {"content-type": kind}, "chunks": chunks}})
    };
    serde_json::from_value(json!({"version": 1, "name": "ci-01", "steps": [
        step("answer", "application/json", json!([{"text": ANSWER}])),
        step("stream", "text/event-stream", json!([
            {"text": "event: response.created\ndata: {\"type\":\"response.created\"}\n\n"},
            {"delay_ms": 60000, "text": "never"},
        ])),
    ]}))
    .unwrap()
}

fn ci_body(stream: bool) -> String {
    let content = format!("{CI}\n{ASK}");
    json!({"model": "mock-small", "max_output_tokens": 64, "store": false,
        "stream": stream, "input": [{"role": "user", "content": content}]})
    .to_string()
}

#[derive(Default)]
struct Recorder(Mutex<Vec<Event>>);

impl EventSink for Recorder {
    fn emit(&self, event: Event) -> Result<(), SinkError> {
        self.0.lock().unwrap().push(event);
        Ok(())
    }
}

impl Recorder {
    fn events(&self) -> Vec<Event> {
        self.0.lock().unwrap().clone()
    }

    async fn failed(&self) {
        within(async {
            while !self.events().iter().any(|e| e.kind == EventKind::Failed) {
                tokio::task::yield_now().await;
            }
        })
        .await;
    }
}

async fn ledger(directory: &Path, clock: Arc<dyn Clock>) -> (Arc<SqliteStore>, Ledger) {
    let store = Arc::new(SqliteStore::open(directory, clock.clone()).await.unwrap());
    let ledger = Ledger::open(store.clone(), clock).await.unwrap();
    let limit = Limit::Cap(Usd::from_nanos(1_000_000_000).unwrap());
    let project = ProjectId::new("prj_test").unwrap();
    ledger
        .set_limit(project, LimitScope::Project, limit)
        .await
        .unwrap();
    (store, ledger)
}

/// What the two sides must agree on: everything but clocks and generated IDs.
async fn normalized(ledger: &Ledger, events: &[Event]) -> (Vec<String>, Vec<String>) {
    let stages = events
        .iter()
        .map(|e| {
            format!(
                "{:?} {:?} {:?} {:?} {:?}",
                e.stage, e.kind, e.reason_code, e.delivery, e.usage
            )
        })
        .collect();
    let mut attempts: Vec<AttemptId> = events.iter().filter_map(|e| e.attempt_id.clone()).collect();
    attempts.dedup();
    let mut amounts = Vec::new();
    for attempt in attempts {
        let project = ProjectId::new("prj_test").unwrap();
        let c = ledger.charge(project, attempt).await.unwrap();
        amounts.push(format!(
            "{:?} {:?} {:?} {} {}",
            c.bound, c.paid, c.state, c.currency, c.rate_version
        ));
    }
    (stages, amounts)
}

#[tokio::test]
async fn test_i03_1() {
    // No listener or HTTP client crate is in the default build.
    let tree = Command::new(env!("CARGO"))
        .args(["tree", "-p", "zipthink-sdk", "--no-default-features"])
        .args(["-e", "normal", "--prefix", "none", "--offline"])
        .current_dir(root())
        .output()
        .unwrap();
    assert!(tree.status.success());
    let tree = String::from_utf8(tree.stdout).unwrap();
    assert!(tree.contains("zipthink-engine "));
    for name in ["reqwest ", "hyper", "axum", "rustls", "tower"] {
        assert!(!tree.lines().any(|line| line.starts_with(name)), "{name}");
    }

    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let script = Script::new(scenario()).unwrap();
    let provider = Arc::new(MockProvider::new(script.clone(), clock.clone()));
    let config = config(None);
    let connection = config.connection("mock").unwrap().clone();
    let store = Arc::new(MemoryStore::new(clock.clone()));
    let builder = || {
        ClientBuilder::new()
            .store(store.clone())
            .clock(clock.clone())
            .policy(config.effective_policy().clone())
            .prices(RateSheet::parse(FREE).unwrap(), "mock")
    };
    assert_eq!(
        builder().build().unwrap_err(),
        BuildError::Missing("provider")
    );
    assert_eq!(
        ClientBuilder::new()
            .provider(connection.clone(), provider.clone())
            .build()
            .unwrap_err(),
        BuildError::Missing("store")
    );
    assert_eq!(script.sends(), 0);

    let client = builder().provider(connection, provider).build().unwrap();
    let app = scope(&[Operation::Run, Operation::ReadTraces]);
    let input = Input::responses(ci_body(false));
    let mut answer = client
        .run(&app, input, RunOptions::default())
        .await
        .unwrap();
    assert_eq!(answer.read_to_end(4096).await.unwrap(), ANSWER.as_bytes());
    client.shutdown().await;
    let seen = client.inspect(&app, answer.run().clone()).await.unwrap();
    assert_eq!(
        seen.events.last().unwrap().1.kind,
        EventKind::Delivered,
        "{:#?}",
        seen.events
    );
    assert!(seen.charges.is_empty(), "no ledger: the cost is unknown");

    // The published contract says what the code does.
    let contract: Value = serde_json::from_str(CONTRACT).unwrap();
    assert_eq!(contract["sdk_contract_version"], SDK_CONTRACT_VERSION);
    assert_eq!(contract["run_contract_version"], CONTRACT_VERSION);
    assert_eq!(contract["handoff_version"], HANDOFF_VERSION);
    let manifest = include_str!("../Cargo.toml");
    let features = manifest.split("\n[features]\n").nth(1).unwrap();
    let features = features.split("\n\n").next().unwrap();
    let declared: Vec<_> = features
        .lines()
        .filter_map(|l| l.split(" = ").next())
        .collect();
    assert_eq!(
        declared
            .iter()
            .filter(|n| !n.starts_with('#'))
            .collect::<Vec<_>>(),
        [&"default", &"http"]
    );
    assert!(features.contains("default = []"));
    assert_eq!(
        contract["features"],
        json!({"default": [], "optional": ["http"]})
    );
    let errors: Value = serde_json::from_str(ERRORS).unwrap();
    assert_eq!(
        contract["error_codes"],
        errors["properties"]["code"]["enum"]
    );
}

#[tokio::test]
async fn test_i03_2() {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let held: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let directory = tempfile::tempdir().unwrap();

    // Embedded: the mock is the provider.
    let script = Script::new(scenario()).unwrap();
    let provider = Arc::new(MockProvider::new(script.clone(), held.clone()));
    let local = config(None);
    let (store, money) = ledger(&directory.path().join("embedded"), clock.clone()).await;
    let events = Arc::new(Recorder::default());
    let client = ClientBuilder::new()
        .provider(local.connection("mock").unwrap().clone(), provider)
        .store(store)
        .clock(clock.clone())
        .policy(local.effective_policy().clone())
        .prices(RateSheet::parse(PRICES).unwrap(), "mock")
        .ledger(money.clone())
        .events(events.clone())
        .build()
        .unwrap();

    // The gateway: the same mock behind loopback HTTP, the same settings.
    let upstream_script = Script::new(scenario()).unwrap();
    let any = SocketAddr::from(([127, 0, 0, 1], 0));
    let upstream = MockServer::bind(upstream_script.clone(), held, any)
        .await
        .unwrap();
    let remote = config(Some(upstream.addr()));
    let (gateway_store, gateway_money) =
        ledger(&directory.path().join("gateway"), clock.clone()).await;
    let gateway_events = Arc::new(Recorder::default());
    let transport = Transport::new(remote.connection("mock").unwrap(), Arc::new(|_| None));
    let route = NativeRoute::new(RouteParts {
        coordinator: Coordinator::new(clock.clone(), Some(gateway_money.clone())),
        store: gateway_store,
        capture: None,
        transport: Some(transport.unwrap()),
        provider: "mock".into(),
        prices: RateSheet::parse(PRICES).unwrap(),
        price_connection: "mock".into(),
        policy: remote.effective_policy().policy().clone(),
        registry: zipthink_core::builtin_registry().unwrap(),
        sink: Some(gateway_events.clone()),
        clock: clock.clone(),
    })
    .emitting();
    let auth = Authenticator::new(ProjectId::new("prj_test").unwrap(), clock.clone());
    let auth = Arc::new(auth.with_project_key(KEY).unwrap());
    let listener = bind(any).await.unwrap();
    let gateway = listener.addr().to_string();
    let routes = Gateway::new(auth).native_routes(responses_routes(route.clone()));
    tokio::spawn(routes.serve(listener, Shutdown::new()));
    let call = |stream: bool| {
        let body = ci_body(stream);
        let gateway = gateway.clone();
        async move {
            let headers = [("x-api-key", KEY), ("content-type", "application/json")];
            LoopbackClient::send_with(&gateway, "POST", RESPONSES_PATH, &headers, body.as_bytes())
                .await
                .unwrap()
        }
    };

    let app = scope(&[Operation::Run]);
    let input = |stream| Input::responses(ci_body(stream));
    let mut answer = client
        .run(&app, input(false), RunOptions::default())
        .await
        .unwrap();
    let body = answer.read_to_end(4096).await.unwrap();
    let remote_body = within(async {
        let mut response = call(false).await;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.unwrap() {
            body.extend(chunk);
        }
        assert_eq!(response.status(), answer.status());
        body
    })
    .await;
    assert_eq!(body, remote_body);
    client.shutdown().await;
    route.drain().await;
    let ours = normalized(&money, &events.events()).await;
    assert!(ours.0.len() >= 3 && ours.1.len() == 1, "{ours:#?}");
    assert_eq!(
        ours,
        normalized(&gateway_money, &gateway_events.events()).await
    );

    // Both streams are dropped after their first chunk.
    let seen = (events.events().len(), gateway_events.events().len());
    let options = RunOptions {
        originals: vec![Original {
            allowed: SourceMapping {
                source: "ci-log".into(),
                revision: 1,
                ranges: vec![ByteRange::new(0, CI.len() as u64)],
            },
            text: CI.into(),
        }],
        ..RunOptions::default()
    };
    let mut stream = client.run(&app, input(true), options).await.unwrap();
    within(stream.chunk()).await.unwrap().unwrap();
    let sources = stream.sources().unwrap();
    let handle = sources.handles()[0].clone();
    let range = || vec![ByteRange::new(0, 1)];
    assert!(sources.resolve(&handle, 1, range()).await.is_ok());
    drop(stream);
    assert!(sources.resolve(&handle, 1, range()).await.is_err());
    let mut response = call(true).await;
    within(response.chunk()).await.unwrap().unwrap();
    drop(response);
    events.failed().await;
    gateway_events.failed().await;
    client.shutdown().await;
    route.drain().await;
    let ours = normalized(&money, &events.events()[seen.0..]).await;
    assert_eq!(ours.1.len(), 1, "one attempt, not retried");
    assert!(ours.0.last().unwrap().contains("client_disconnected"));
    assert_eq!(
        ours,
        normalized(&gateway_money, &gateway_events.events()[seen.1..]).await
    );
    assert_eq!((script.sends(), upstream_script.sends()), (2, 2));

    // Refused before anything is paid for.
    let contract = ClientContract {
        audience: Audience::Agent,
        versions: vec![1],
        strict_schema: Asked::No,
        json_only: Asked::No,
        executable_output: Asked::No,
        tools: Asked::No,
    };
    let options = RunOptions {
        recipient: Some(Recipient {
            task: Task::ExplainCiFailure,
            offer: ClientOffer {
                contract: &contract,
                audience: "agent",
                handoff_versions: &["2"],
                delivery: Delivery::Buffered,
            },
        }),
        ..RunOptions::default()
    };
    let refused = client.run(&app, input(false), options).await.unwrap_err();
    assert_eq!(refused.safe().code, ErrorCode::UnsupportedVersion);
    let reader = scope(&[Operation::ReadTraces]);
    let refused = client
        .run(&reader, input(false), RunOptions::default())
        .await;
    assert_eq!(refused.unwrap_err().safe().code, ErrorCode::Denied);
    assert_eq!(script.sends(), 2);
}

/// The packaged crates, used by an application outside this workspace.
#[test]
fn test_i03_3() {
    let scratch = tempfile::tempdir().unwrap();
    let package = scratch.path().join("package");
    let packaged = Command::new("bash")
        .arg("scripts/package-sdk.sh")
        .arg(&package)
        .current_dir(root())
        .status()
        .unwrap();
    assert!(packaged.success());

    let app = scratch.path().join("app");
    std::fs::create_dir_all(app.join("src")).unwrap();
    let manifest = format!(
        r#"[package]
name = "consumer"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
zipthink-sdk = {{ path = "{0}/crates/zipthink-sdk", default-features = false }}
zipthink-fixtures = {{ path = "{0}/crates/fixtures", default-features = false }}
serde_json = "=1.0.157"
tokio = {{ version = "=1.55.0", features = ["macros", "rt"] }}

[workspace]
"#,
        package.display()
    );
    std::fs::write(app.join("Cargo.toml"), manifest).unwrap();
    std::fs::write(app.join("src/main.rs"), include_str!("consumer/app.rs")).unwrap();
    std::fs::copy(package.join("Cargo.lock"), app.join("Cargo.lock")).unwrap();
    let suite = root().join("fixtures/replay/suite").canonicalize().unwrap();
    let digest = zipthink_eval::Suite::load(&suite)
        .unwrap()
        .digest()
        .to_string();
    let run = Command::new(env!("CARGO"))
        .args(["run", "--offline", "--quiet"])
        .current_dir(&app)
        .env("CARGO_TARGET_DIR", root().join("target/sdk-consumer"))
        .env("SUITE_DIR", suite)
        .env("SUITE_DIGEST", digest)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&run.stdout), "consumer ok\n");
}
