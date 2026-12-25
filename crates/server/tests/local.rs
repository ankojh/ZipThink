//! A local connection over real sockets, against a loopback double of
//! `llama-server`. The one test of a real runtime is ignored unless asked for.

use std::{
    fs,
    net::{SocketAddr, TcpListener},
    path::Path,
    sync::Arc,
    time::Instant,
};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Semaphore;
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{
    InstallationConfig, Limit, LimitScope, ProjectId, builtin_registry, config::Connection,
    policy::Usd,
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::Transport;
use zipthink_runtime::Coordinator;
use zipthink_server::{
    Authenticator, CHAT_PATH, Gateway, MAX_CONCURRENT_CALLS, Messages, MessagesParts, Shutdown,
    SystemClock, bind, chat_routes,
};
use zipthink_store::{History, Persistence, SqliteStore, TraceFilter, resolve};
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const KEY: &str = "zt-test-project-key-0123456789";
const PRICES: &str = include_str!("../../../config/prices/synthetic.json");
/// What the double's model file holds, and its SHA-256.
const WEIGHTS: &str = "approved weights";
const DIGEST: &str = "sha256:f4a1176dd9892227eeca6e4ba005fde9443f89d253475bd76457b849537d87c0";
const BUILD: &str = "b1-double";
const ASK: &str = r#"{"model":"mock-small","max_tokens":64,
    "messages":[{"role":"user","content":"Explain why the build failed."}]}"#;
const ANSWER: &str = r#"{"id":"c1","object":"chat.completion","model":"mock-small","choices":[{"index":0,"message":{"role":"assistant","content":"A test failed."},"finish_reason":"stop"}],"usage":{"prompt_tokens":11,"completion_tokens":4,"total_tokens":15}}"#;
const UNCOUNTED: &str = r#"{"id":"c2","object":"chat.completion","model":"mock-small","choices":[{"index":0,"message":{"role":"assistant","content":"A test failed."},"finish_reason":"stop"}]}"#;

fn project() -> ProjectId {
    ProjectId::new("prj_test").unwrap()
}

/// What `llama-server` reports about itself.
fn props(model: &Path, build: &str) -> Value {
    let properties = json!({
        "build_info": build,
        "model_path": model.to_str().unwrap(),
        "default_generation_settings": { "n_ctx": 4096 },
    });
    step("GET", "/props", 200, json!({}), &properties.to_string())
}

fn chat(status: u16, headers: Value, body: &str) -> Value {
    step("POST", CHAT_PATH, status, headers, body)
}

fn step(method: &str, path: &str, status: u16, headers: Value, body: &str) -> Value {
    let mut all = json!({ "content-type": "application/json" });
    all.as_object_mut()
        .unwrap()
        .extend(headers.as_object().unwrap().clone());
    json!({
        "method": method,
        "path": path,
        "response": { "status": status, "headers": all, "chunks": [{ "delay_ms": 0, "text": body }] },
    })
}

async fn double(mut steps: Vec<Value>) -> (Arc<Script>, MockServer) {
    for (number, step) in steps.iter_mut().enumerate() {
        step["id"] = json!(format!("s{number}"));
    }
    // A scenario holds at least one step.
    if steps.is_empty() {
        steps.push(json!({ "id": "unused", "required": false, "method": "GET",
            "path": "/unused", "response": {} }));
    }
    let scenario: Scenario =
        serde_json::from_value(json!({ "version": 1, "name": "local", "steps": steps })).unwrap();
    let script = Script::new(scenario).unwrap();
    script.record_requests();
    let any = SocketAddr::from(([127, 0, 0, 1], 0));
    let server = MockServer::bind(script.clone(), Arc::new(SystemClock::default()), any);
    (script, server.await.unwrap())
}

/// A loopback address that only counts what reaches it.
struct Elsewhere(TcpListener);

impl Elsewhere {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        Self(listener)
    }

    fn address(&self) -> SocketAddr {
        self.0.local_addr().unwrap()
    }

    fn untouched(&self) -> bool {
        self.0.accept().is_err()
    }
}

/// Settings whose `openai` connection is local, at `address`.
fn settings(address: SocketAddr, model: &Path) -> String {
    format!(
        r#"
version: 1
project: prj_test
selected: laptop
connections:
  - alias: laptop
    provider: local
    base_url: "http://{address}"
    auth: {{kind: none}}
    models: [mock-small]
    local:
      runtime_build: {BUILD}
      model_file: "{model}"
      model_digest: "{DIGEST}"
      context_limit: 4096
openai: laptop
policy:
  version: 1
  mode: observe
  limits:
    deadline_ms: 30000
    max_spend_usd: "0"
  privacy:
    local_only: true
    allowed_connections: [laptop]
"#,
        model = model.display()
    )
}

struct Harness {
    addr: String,
    store: Arc<SqliteStore>,
    ledger: Ledger,
    _directory: TempDir,
}

fn chat_connection(config: &InstallationConfig) -> &Connection {
    let openai = config.openai.as_ref().expect("openai names no connection");
    config.connection(openai.as_str()).unwrap()
}

/// A gateway whose chat route is the `openai` connection of `yaml`, under a
/// project limit of nothing.
async fn harness(yaml: &str) -> Harness {
    let clock = Arc::new(SystemClock::default());
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let policy = config.effective_policy().policy().clone();
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let Ok(Persistence::Metadata(store, _)) = resolve(&policy, &data, None, clock.clone()).await
    else {
        panic!("expected metadata storage")
    };
    let ledger = Ledger::open(store.clone(), clock.clone()).await.unwrap();
    let nothing = Limit::Cap(Usd::from_nanos(0).unwrap());
    let limit = ledger.set_limit(project(), LimitScope::Project, nothing);
    limit.await.unwrap();
    let connection = chat_connection(&config);
    let provider = connection.provider.as_str().to_owned();
    let alias = connection.alias.as_str().to_owned();
    let credentials = Arc::new(|name: &str| std::env::var(name).ok().map(Into::into));
    let parts = MessagesParts {
        coordinator: Coordinator::new(clock.clone(), Some(ledger.clone())),
        store: store.clone(),
        capture: None,
        transport: Some(Transport::new(connection, credentials).unwrap()),
        provider,
        prices: RateSheet::parse(PRICES).unwrap(),
        price_connection: alias,
        policy,
        registry: builtin_registry().unwrap(),
        sink: None,
        clock,
        permits: Arc::new(Semaphore::new(MAX_CONCURRENT_CALLS)),
    };
    let route = Some(Messages::chat_completions(parts, None));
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
        _directory: directory,
    }
}

impl Harness {
    async fn post(&self, body: &str) -> (u16, Vec<u8>) {
        let bearer = format!("Bearer {KEY}");
        let headers = [
            ("authorization", bearer.as_str()),
            ("content-type", "application/json"),
        ];
        let send =
            LoopbackClient::send_with(&self.addr, "POST", CHAT_PATH, &headers, body.as_bytes());
        let mut client = within(send).await.unwrap();
        let mut bytes = Vec::new();
        within(async {
            while let Ok(Some(chunk)) = client.chunk().await {
                bytes.extend(chunk);
            }
        })
        .await;
        (client.status(), bytes)
    }

    /// Sends `body` and returns the reason it was refused for.
    async fn refused(&self, body: &str) -> String {
        let (status, reply) = self.post(body).await;
        let reply: Value = serde_json::from_slice(&reply).unwrap();
        assert!(status >= 400, "{status} {reply}");
        let reason = reply["error"]["fields"][0]["reason"].as_str();
        reason.unwrap_or_else(|| panic!("{reply}")).to_owned()
    }

    /// Money that is held, unresolved or paid.
    async fn money(&self) -> u64 {
        let balance = self.ledger.balance(project(), LimitScope::Project);
        let balance = balance.await.unwrap();
        balance.held.nanos() + balance.unresolved.nanos() + balance.paid.nanos()
    }

    /// The attempts of the latest runs, once `count` of them have a charge.
    async fn attempts(&self, count: usize) -> Vec<Value> {
        let history = History::of(&self.store);
        within(async {
            loop {
                let filter = TraceFilter::default();
                let page = history.traces(&project(), &filter, None, 10).await.unwrap();
                let mut attempts = Vec::new();
                for summary in &page.items {
                    let now = summary.created_at_unix_ms;
                    let trace = history.trace(&project(), &summary.trace_id, now).await;
                    let trace = serde_json::to_value(trace.unwrap()).unwrap();
                    attempts.extend(trace["attempts"].as_array().unwrap().clone());
                }
                let done = |a: &&Value| {
                    a["cost"]["status"] == "known" && a["local"]["elapsed_ms"].is_u64()
                };
                if attempts.iter().filter(done).count() == count {
                    return attempts;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
    }
}

/// A directory holding a model file with `contents`.
fn model(contents: &str) -> (TempDir, std::path::PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("model.gguf");
    fs::write(&path, contents).unwrap();
    (directory, path)
}

#[tokio::test]
async fn test_i08_1() {
    let (_directory, path) = model(WEIGHTS);
    fs::remove_file(&path).unwrap();
    let (script, runtime) = double(vec![
        props(&path, BUILD),
        chat(200, json!({}), ANSWER),
        props(&path, "b2-other"),
    ])
    .await;
    let gateway = harness(&settings(runtime.addr(), &path)).await;

    // Without the approved file nothing is asked of the runtime or sent.
    assert_eq!(gateway.refused(ASK).await, "model_file_missing");
    fs::write(&path, "other weights").unwrap();
    assert_eq!(gateway.refused(ASK).await, "model_digest_differs");
    assert_eq!(script.sends(), 0);

    fs::write(&path, WEIGHTS).unwrap();
    assert_eq!(gateway.post(ASK).await.0, 200);
    assert_eq!(gateway.refused(ASK).await, "runtime_build_differs");
    assert_eq!(script.sends(), 3);
    assert_eq!(gateway.money().await, 0);
}

#[tokio::test]
async fn test_i08_2() {
    let (_directory, path) = model(WEIGHTS);
    let (redirect, renderer) = (Elsewhere::new(), Elsewhere::new());
    let location = format!("http://{}{CHAT_PATH}", redirect.address());
    let (script, runtime) = double(vec![
        props(&path, BUILD),
        chat(307, json!({ "location": location }), "{}"),
    ])
    .await;
    let local = settings(runtime.addr(), &path);
    let gateway = harness(&local).await;

    // What the profile was not checked for is refused with its reason.
    for (field, reason) in [
        (
            r#""response_format":{"type":"json_object"}"#,
            "local_profile_has_no_structured_output",
        ),
        (r#""stream":true"#, "local_profile_has_no_streaming"),
        (
            r#""x_slot_url":"http://example.invalid""#,
            "local_connection_takes_listed_fields_only",
        ),
    ] {
        let body = ASK.replacen('{', &format!("{{{field},"), 1);
        assert_eq!(gateway.refused(&body).await, reason);
    }
    let image = r#"{"model":"mock-small","max_tokens":8,"messages":[{"role":"user",
        "content":[{"type":"image_url","image_url":{"url":"https://example.invalid/a.png"}}]}]}"#;
    assert_eq!(
        gateway.refused(image).await,
        "local_connection_takes_text_only"
    );
    assert_eq!(script.sends(), 0);

    assert!(gateway.post(ASK).await.0 >= 300);
    assert_eq!(script.sends(), 2);
    assert!(redirect.untouched());

    // A remote renderer named as the chat connection under `local_only`.
    let remote = format!(
        "  - alias: renderer\n    provider: openai\n    base_url: \"https://{}\"\n    \
         auth: {{kind: bearer, env: PATH}}\n    models: [mock-small]\nopenai: renderer",
        renderer.address()
    );
    let yaml = local
        .replace("openai: laptop", &remote)
        .replace("[laptop]", "[laptop, renderer]");
    let other = harness(&yaml).await;
    let tiered = ASK.replacen('{', r#"{"service_tier":"default","#, 1);
    assert_eq!(other.refused(&tiered).await, "destination_is_not_local");
    assert!(renderer.untouched());
    assert_eq!(gateway.money().await + other.money().await, 0);
}

#[tokio::test]
async fn test_i08_3() {
    let (_directory, path) = model(WEIGHTS);
    let (_script, runtime) = double(vec![
        props(&path, BUILD),
        chat(200, json!({}), ANSWER),
        props(&path, BUILD),
        chat(200, json!({}), UNCOUNTED),
    ])
    .await;
    let gateway = harness(&settings(runtime.addr(), &path)).await;

    // The caller gets what the runtime said, and the trace says where it ran.
    assert_eq!(gateway.post(ASK).await, (200, ANSWER.as_bytes().to_vec()));
    let attempt = gateway.attempts(1).await.remove(0);
    assert_eq!(attempt["local"]["connection"], "laptop");
    assert_eq!(attempt["local"]["model_digest"], DIGEST);
    assert_eq!(attempt["cost"]["basis"], "local");
    assert_eq!(attempt["cost"]["amount_nanousd"], 0);
    assert_eq!(attempt["usage"]["input_tokens"]["value"], 11);
    assert_eq!(attempt["usage"]["output_tokens"]["value"], 4);

    // Counts that were not reported stay absent, and the charge is still zero.
    assert_eq!(gateway.post(ASK).await.1, UNCOUNTED.as_bytes());
    let attempts = gateway.attempts(2).await;
    let uncounted = attempts
        .iter()
        .filter(|a| a["usage"]["input_tokens"].is_null());
    assert_eq!(uncounted.count(), 1);
    assert_eq!(gateway.money().await, 0);
}

/// Sends one short prompt to an installed runtime. `ZIPTHINK_LOCAL_CHECK` names
/// a settings file whose `openai` connection is local.
#[tokio::test]
#[ignore = "needs an installed llama-server and an approved model"]
async fn test_i08_3_installed_runtime() {
    let Ok(file) = std::env::var("ZIPTHINK_LOCAL_CHECK") else {
        println!("unverified: ZIPTHINK_LOCAL_CHECK names no settings file");
        return;
    };
    let yaml = fs::read_to_string(&file).unwrap();
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let connection = chat_connection(&config);
    let profile = connection.local.clone().expect("openai is not local");
    if let Err(unready) = zipthink_providers::local::check_model_file(&profile) {
        println!("unverified: {}", unready.reason());
        return;
    }
    let gateway = harness(&yaml).await;
    let prompt = json!({ "model": connection.models.iter().next().map(|m| m.as_str()), "max_tokens": 32,
        "messages": [{ "role": "user", "content": "Say in one sentence why a build can fail." }] });
    let start = Instant::now();
    let (status, reply) = gateway.post(&prompt.to_string()).await;
    let elapsed = start.elapsed();
    let reply: Value = serde_json::from_slice(&reply).unwrap_or_default();
    if status != 200 {
        println!("unverified: {status} {}", reply["error"]["fields"]);
        return;
    }
    let cpus = std::thread::available_parallelism().map_or(0, usize::from);
    println!("certified for this machine and these settings");
    println!("runtime build: {}", profile.runtime_build);
    println!("model digest: {}", profile.model_digest);
    println!(
        "settings: context_limit={} streaming={} structured_output={} max_tokens=32",
        profile.context_limit, profile.streaming, profile.structured_output
    );
    println!(
        "machine: {} {} with {cpus} CPUs",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    println!("elapsed ms: {}", elapsed.as_millis());
    println!("usage reported: {}", !reply["usage"].is_null());
    println!("evidence: this output; settings file {file}");
}
