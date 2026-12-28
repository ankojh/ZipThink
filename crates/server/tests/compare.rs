//! Comparison jobs over the control API: the event stream, cancellation and the
//! report of a stopped job.

use std::{net::SocketAddr, path::Path, sync::Arc};

use serde_json::{Value, json};
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{
    BoxFuture, InstallationConfig, Limit, LimitScope, NativeEnvelope, ProjectId, Protocol,
    RunError, policy::Alias, policy::Usd,
};
use zipthink_eval::{
    Suite,
    jobs::{
        JobMode, JobQueue, Jobs, JobsParts, PaidCell, PaidDeps, SuiteSource, TrialKey, Variant,
        Variants,
    },
};
use zipthink_fixtures::{MockServer, Script};
use zipthink_providers::{Transport, header::HeaderMap};
use zipthink_runtime::{Coordinator, Kind};
use zipthink_server::{Authenticator, Gateway, Shutdown, bind, compare_routes};
use zipthink_store::SqliteStore;
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const EXAMPLE: &str = include_str!("../../../config/example.yaml");
const PRICES: &str = r#"{"version":"test-1","synthetic":true,"rows":[{"connection":"mock",
"model":"mock-small","currency":"USD","tier":"standard","location":"global",
"effective_from":"2020-01-01",
"per_mtok":{"input":"2","cache_read":"1","cache_write":"3","output":"5"}}]}"#;
/// The provider takes the call and never answers.
const STALL: &str = r#"{"version":1,"name":"d03","steps":[{"id":"s","method":"POST",
"path":"/v1/responses","fault":"stall"}]}"#;

struct Probe;

impl Variant for Probe {
    fn id(&self) -> &str {
        "probe"
    }

    fn modes(&self) -> &[JobMode] {
        &[JobMode::Paid]
    }

    fn paid_model(&self) -> Option<&str> {
        Some("mock-small")
    }

    fn run_paid<'a>(
        &'a self,
        _trial: &'a TrialKey,
        cell: &'a mut PaidCell<'_>,
    ) -> BoxFuture<'a, Result<(), RunError>> {
        Box::pin(async move {
            let body =
                br#"{"model":"mock-small","max_output_tokens":1000,"store":false,"service_tier":"default","input":[]}"#;
            let native = NativeEnvelope::parse(Protocol::OpenaiResponses, body.to_vec());
            let native = native.expect("a valid body");
            let attempt = cell.send(Kind::Main, &native, &HeaderMap::new()).await?;
            attempt.finish(None).await.map(drop)
        })
    }
}

fn project(name: &str) -> ProjectId {
    ProjectId::new(name).unwrap()
}

/// A signed-in browser of one project's gateway.
struct Browser {
    addr: String,
    origin: String,
    cookie: String,
    csrf: String,
}

impl Browser {
    async fn sign_in(name: &str, clock: &FakeClock, routes: axum::Router) -> Self {
        let auth = Arc::new(Authenticator::new(project(name), Arc::new(clock.clone())));
        let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let addr = listener.addr().to_string();
        let origin = format!("http://{addr}");
        let gateway = Gateway::new(auth.clone()).control_routes(routes);
        tokio::spawn(gateway.serve(listener, Shutdown::new()));
        let code = json!({ "code": auth.issue_code().unwrap().expose() }).to_string();
        let headers = [("origin", origin.as_str())];
        let path = "/zipthink/v1/session";
        let mut client = LoopbackClient::send_with(&addr, "POST", path, &headers, code.as_bytes())
            .await
            .unwrap();
        let session = body(&mut client).await;
        let cookie = client.header("set-cookie").unwrap();
        Self {
            cookie: cookie.split(';').next().unwrap().into(),
            csrf: session["csrf_token"].as_str().unwrap().into(),
            addr,
            origin,
        }
    }

    async fn open(
        &self,
        method: &str,
        path: &str,
        extra: &[(&str, &str)],
        sent: &str,
    ) -> LoopbackClient {
        let path = format!("/zipthink/v1{path}");
        let mut headers = vec![("cookie", self.cookie.as_str())];
        if method == "POST" {
            headers.push(("origin", self.origin.as_str()));
            headers.push(("x-zipthink-csrf", self.csrf.as_str()));
        }
        headers.extend_from_slice(extra);
        let sending =
            LoopbackClient::send_with(&self.addr, method, &path, &headers, sent.as_bytes());
        within(sending).await.unwrap()
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        let mut client = self.open("GET", path, &[], "").await;
        let body = body(&mut client).await;
        (client.status(), body)
    }

    async fn post(&self, path: &str, extra: &[(&str, &str)], sent: &str) -> (u16, Value) {
        let mut client = self.open("POST", path, extra, sent).await;
        let body = body(&mut client).await;
        (client.status(), body)
    }
}

async fn body(client: &mut LoopbackClient) -> Value {
    let mut bytes = Vec::new();
    while let Some(chunk) = within(client.chunk()).await.unwrap() {
        bytes.extend(chunk);
    }
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// The event IDs of a stream, up to `count` of them or its end.
async fn event_ids(client: &mut LoopbackClient, count: usize) -> Vec<u64> {
    let mut text = String::new();
    while text.matches("\n\n").count() < count {
        match within(client.chunk()).await.unwrap() {
            Some(chunk) => text.push_str(std::str::from_utf8(&chunk).unwrap()),
            None => break,
        }
    }
    text.lines()
        .filter_map(|line| line.strip_prefix("id: "))
        .map(|id| id.parse().unwrap())
        .collect()
}

#[tokio::test]
async fn test_d03_3() {
    let clock = FakeClock::new();
    let shared: Arc<FakeClock> = Arc::new(clock.clone());
    let script = Script::new(serde_json::from_str(STALL).unwrap()).unwrap();
    let address = SocketAddr::from(([127, 0, 0, 1], 0));
    let server = MockServer::bind(script.clone(), shared.clone(), address)
        .await
        .unwrap();
    let base = format!(
        "provider: mock\n    base_url: \"http://{}\"\n",
        server.addr()
    );
    let yaml = EXAMPLE.replacen("provider: mock\n", &base, 1).replacen(
        "max_spend_usd: \"0.00\"",
        "max_spend_usd: \"1\"",
        1,
    );
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let store = Arc::new(SqliteStore::open(&data, shared.clone()).await.unwrap());
    let ledger = Ledger::open(store.clone(), shared.clone()).await.unwrap();
    let limit = Limit::Cap(Usd::parse("1").unwrap());
    let own_project = project("mock-project");
    ledger
        .set_limit(own_project.clone(), LimitScope::Project, limit)
        .await
        .unwrap();
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/suites/core");
    let digest = Suite::load(&directory).unwrap().digest().to_owned();
    let mut variants = Variants::builtin();
    variants.register(Arc::new(Probe));
    let connection = config.connection("mock").unwrap();
    let paid = PaidDeps {
        coordinator: Coordinator::new(shared.clone(), Some(ledger.clone())),
        ledger,
        runs: store.clone(),
        transport: Transport::new(connection, Arc::new(|_| None)).unwrap(),
        prices: RateSheet::parse(PRICES).unwrap(),
        price_connection: "mock".into(),
        connection: Alias::new("mock").unwrap(),
        policy: Arc::new(config.effective_policy().policy().clone()),
    };
    let jobs = Arc::new(Jobs::new(JobsParts {
        project: own_project,
        queue: JobQueue::durable(store, shared.clone()),
        suites: vec![SuiteSource {
            directory,
            digest: digest.clone(),
        }],
        variants,
        paid: Some(paid),
        clock: shared,
    }));
    let own = Browser::sign_in("mock-project", &clock, compare_routes(jobs.clone())).await;
    let other = Browser::sign_in("prj_b", &clock, compare_routes(jobs.clone())).await;

    let listed = own.get("/suites").await.1;
    assert_eq!(listed["suites"][0]["digest"], digest.as_str());
    assert!(!listed.to_string().contains("required_facts"), "{listed}");

    let request = json!({"suite_digest": digest, "variants": ["probe"], "repeats": 1,
        "mode": "paid", "cap": "1", "price_revision": "test-1"})
    .to_string();
    let key = [("idempotency-key", "k1")];
    let (status, created) = own.post("/compare", &key, &request).await;
    assert_eq!((status, &created["cells"]), (202, &json!(22)), "{created}");
    let job = format!("/compare/{}", created["job_id"].as_str().unwrap());
    let claim = jobs.claim().await.unwrap().unwrap();

    let mut stream = own.open("GET", &format!("{job}/events"), &[], "").await;
    assert_eq!(event_ids(&mut stream, 3).await, [1, 2, 3]);
    drop(stream);
    let worker = tokio::spawn({
        let jobs = jobs.clone();
        async move { jobs.run(claim).await }
    });
    within(async {
        while script.sends() < 1 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let last = [("last-event-id", "3")];
    let mut stream = own.open("GET", &format!("{job}/events"), &last, "").await;
    assert_eq!(event_ids(&mut stream, 1).await, [4]);

    // Twice, while the call is in flight.
    let cancel = format!("{job}/cancel");
    assert_eq!(own.post(&cancel, &[], "").await.0, 200);
    assert_eq!(own.post(&cancel, &[], "").await.0, 200);
    within(worker).await.unwrap().unwrap();
    assert!(!jobs.work_one().await.unwrap());
    assert_eq!(script.sends(), 1);

    // The open stream goes on without a gap and ends with the job.
    let report = own.get(&job).await.1;
    let end = report["last_event_id"].as_u64().unwrap();
    let rest = event_ids(&mut stream, usize::MAX).await;
    assert_eq!(rest, (5..=end).collect::<Vec<_>>());
    assert_eq!(report["state"], "cancelled");
    assert_eq!(report["counts"]["unresolved"], 1);
    assert_eq!(report["counts"]["cancelled"], 21);
    assert_eq!(report["cost"]["settled_usd"], "0.00");
    assert_ne!(report["cost"]["unresolved_usd"], "0.00");
    assert_eq!(own.get(&job).await.1, report);

    // Another project's job reads like one that does not exist.
    let foreign = other.get(&job).await;
    let mut missing = other.get("/compare/job_none").await;
    missing.1["error"]["trace_id"] = foreign.1["error"]["trace_id"].clone();
    assert_eq!((foreign.0, &foreign), (404, &missing));
    assert_eq!(other.post(&cancel, &[], "").await.0, 404);
    assert_eq!(other.get(&format!("{job}/events")).await.0, 404);
}
