//! Comparison jobs: the cell grid, the submission key, the job cap and the
//! leases of two workers over one cell.

use std::{fs, net::SocketAddr, path::Path, sync::Arc};

use serde_json::{Value, json};
use tempfile::TempDir;
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{
    BoxFuture, IdempotencyKey, InstallationConfig, Limit, LimitScope, NativeEnvelope, PrincipalId,
    ProjectId, Protocol, RunError, Scope, policy::Alias, policy::Usd, run::Operation,
};
use zipthink_eval::{
    Suite, freeze,
    jobs::{
        CellState, JobError, JobMode, JobQueue, JobRequest, Jobs, JobsParts, PaidCell, PaidDeps,
        SuiteSource, TrialKey, Variant, Variants,
    },
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::{Transport, header::HeaderMap};
use zipthink_runtime::{Coordinator, Kind};
use zipthink_store::SqliteStore;
use zipthink_test_support::{FakeClock, within};

const EXAMPLE: &str = include_str!("../../../config/example.yaml");
const PRICES: &str = r#"{"version":"test-1","synthetic":true,"rows":[{"connection":"mock",
"model":"mock-small","currency":"USD","tier":"standard","location":"global",
"effective_from":"2020-01-01",
"per_mtok":{"input":"2","cache_read":"1","cache_write":"3","output":"5"}}]}"#;
const OK: &str = r#""response":{"chunks":[{"text":"{}"}]}"#;
const STALL: &str = r#""fault":"stall""#;

/// One paid call that reports no usage, so its cost stays unknown.
struct Probe(&'static str);

impl Variant for Probe {
    fn id(&self) -> &str {
        self.0
    }

    fn modes(&self) -> &[JobMode] {
        &[JobMode::Offline, JobMode::Paid]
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
            let body = br#"{"model":"mock-small","max_tokens":1000,"messages":[]}"#;
            let native = NativeEnvelope::parse(Protocol::AnthropicMessages, body.to_vec());
            let native = native.expect("a valid body");
            let mut attempt = cell.send(Kind::Main, &native, &HeaderMap::new()).await?;
            attempt.read_to_end(100).await?;
            attempt.finish(None).await.map(drop)
        })
    }
}

/// The first `cases` cases of the core suite, as a suite of its own.
fn suite(directory: &Path, cases: usize) -> Suite {
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/suites/core");
    let manifest = fs::read(core.join("manifest.json")).unwrap();
    let mut manifest: Value = serde_json::from_slice(&manifest).unwrap();
    let listed = manifest["cases"].as_array_mut().unwrap();
    listed.truncate(cases);
    fs::create_dir_all(directory.join("cases")).unwrap();
    fs::create_dir_all(directory.join("shared")).unwrap();
    for case in listed {
        let path = case["path"].as_str().unwrap();
        fs::copy(core.join(path), directory.join(path)).unwrap();
        let case: Value = serde_json::from_slice(&fs::read(core.join(path)).unwrap()).unwrap();
        let parts = case["public"]["messages"].as_array().unwrap().iter();
        for part in parts.flat_map(|m| m["parts"].as_array().unwrap()) {
            if let Some(file) = part["path"].as_str() {
                fs::copy(core.join(file), directory.join(file)).unwrap();
            }
        }
    }
    fs::write(directory.join("manifest.json"), manifest.to_string()).unwrap();
    freeze(directory).unwrap()
}

struct Harness {
    store: Arc<SqliteStore>,
    ledger: Ledger,
    clock: FakeClock,
    script: Arc<Script>,
    config: InstallationConfig,
    suite: Suite,
    directory: TempDir,
    _server: MockServer,
}

fn project() -> ProjectId {
    ProjectId::new("mock-project").unwrap()
}

async fn harness(cases: usize, steps: &[&str]) -> Harness {
    let steps: Vec<String> = steps
        .iter()
        .enumerate()
        .map(|(i, step)| format!(r#"{{"id":"s{i}","method":"POST","path":"/v1/messages",{step}}}"#))
        .collect();
    let steps = steps.join(",");
    let scenario = format!(r#"{{"version":1,"name":"d03","steps":[{steps}]}}"#);
    let script = Script::new(serde_json::from_str::<Scenario>(&scenario).unwrap()).unwrap();
    let clock = FakeClock::new();
    let store_clock = Arc::new(FakeClock::new());
    let address = SocketAddr::from(([127, 0, 0, 1], 0));
    let server = MockServer::bind(script.clone(), Arc::new(clock.clone()), address)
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
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let store = Arc::new(SqliteStore::open(&data, store_clock.clone()).await.unwrap());
    let ledger = Ledger::open(store.clone(), store_clock).await.unwrap();
    let limit = Limit::Cap(Usd::parse("1").unwrap());
    ledger
        .set_limit(project(), LimitScope::Project, limit)
        .await
        .unwrap();
    let suite = suite(&directory.path().join("suite"), cases);
    Harness {
        store,
        ledger,
        clock,
        script,
        config,
        suite,
        directory,
        _server: server,
    }
}

impl Harness {
    /// The jobs of one process over this installation.
    fn jobs(&self) -> Arc<Jobs> {
        let clock = Arc::new(self.clock.clone());
        let connection = self.config.connection("mock").unwrap();
        let mut variants = Variants::default();
        for name in ["direct", "brevity", "cheap"] {
            variants.register(Arc::new(Probe(name)));
        }
        let paid = PaidDeps {
            coordinator: Coordinator::new(clock.clone(), Some(self.ledger.clone())),
            ledger: self.ledger.clone(),
            runs: self.store.clone(),
            transport: Transport::new(connection, Arc::new(|_| None)).unwrap(),
            prices: RateSheet::parse(PRICES).unwrap(),
            price_connection: "mock".into(),
            connection: Alias::new("mock").unwrap(),
            policy: Arc::new(self.config.effective_policy().policy().clone()),
        };
        Arc::new(Jobs::new(JobsParts {
            project: project(),
            queue: JobQueue::durable(self.store.clone(), clock.clone()),
            suites: vec![SuiteSource {
                directory: self.directory.path().join("suite"),
                digest: self.suite.digest().to_owned(),
            }],
            variants,
            paid: Some(paid),
            clock,
        }))
    }

    fn request(&self, variants: &[&str], repeats: u32, cap: Option<&str>) -> JobRequest {
        let mut body = json!({"suite_digest": self.suite.digest(), "variants": variants,
            "repeats": repeats, "mode": "offline"});
        if let Some(cap) = cap {
            body["mode"] = json!("paid");
            body["cap"] = json!(cap);
            body["price_revision"] = json!("test-1");
        }
        serde_json::from_value(body).unwrap()
    }
}

fn scope() -> Scope {
    Scope {
        principal: PrincipalId::new("operator").unwrap(),
        project: project(),
        operations: [Operation::Compare, Operation::Run].into(),
    }
}

fn key(text: &str) -> IdempotencyKey {
    IdempotencyKey::new(text).unwrap()
}

#[tokio::test]
async fn test_d03_1() {
    let h = harness(2, &[OK]).await;
    let jobs = h.jobs();
    let three = ["direct", "brevity", "cheap"];
    let submit = async |name: &str, request| jobs.create(&scope(), &key(name), request).await;

    let first = submit("a", h.request(&three, 2, None)).await.unwrap();
    assert_eq!(first.cells, 12);
    let again = submit("a", h.request(&three, 2, None)).await.unwrap();
    assert_eq!(again.job_id, first.job_id);
    let altered = submit("a", h.request(&["direct", "brevity"], 2, None)).await;
    assert_eq!(altered.unwrap_err(), JobError::KeyReused);
    let status = jobs.status(&project(), first.job_id).await.unwrap();
    assert_eq!(status.job.cells.len(), 12);

    let mut uncapped = h.request(&three, 2, Some("1"));
    uncapped.cap = None;
    let refused = submit("b", uncapped).await.unwrap_err();
    assert!(matches!(refused, JobError::Invalid { field: "cap", .. }));
    // Nothing was stored under the key of the refused request.
    assert!(submit("b", h.request(&["direct"], 1, None)).await.is_ok());
    assert_eq!(h.script.sends(), 0);
}

#[tokio::test]
async fn test_d03_2() {
    let h = harness(1, &[OK, STALL]).await;
    let jobs = h.jobs();
    let request = h.request(&["direct"], 1, Some("1"));
    let first = jobs.create(&scope(), &key("a"), request).await.unwrap();

    // Two workers ask for the one cell. The holder lets its lease run out
    // before sending, a second worker takes over, and then both proceed.
    let (one, two) = tokio::join!(jobs.claim(), jobs.claim());
    let stale = match (one.unwrap(), two.unwrap()) {
        (Some(claim), None) | (None, Some(claim)) => claim,
        other => panic!("one worker holds the cell: {other:?}"),
    };
    h.clock.advance_to(60_000);
    let fresh = jobs.claim().await.unwrap().unwrap();
    assert_eq!(fresh.generation, stale.generation + 1);
    let (lost, won) = within(async { tokio::join!(jobs.run(stale), jobs.run(fresh)) }).await;
    lost.unwrap();
    won.unwrap();
    assert_eq!(h.script.sends(), 1);
    let status = jobs.status(&project(), first.job_id).await.unwrap();
    assert_eq!(status.job.cells[0].state, CellState::Unresolved);
    assert_eq!(status.job.cells[0].attempts.len(), 1);
    let one_hold = status.cost.unresolved;
    assert!(one_hold.nanos() > 0 && status.cost.held.nanos() == 0);

    // A worker dies after its call left.
    let request = h.request(&["direct"], 1, Some("1"));
    let second = jobs.create(&scope(), &key("b"), request).await.unwrap();
    let claim = jobs.claim().await.unwrap().unwrap();
    let worker = tokio::spawn({
        let jobs = jobs.clone();
        async move { jobs.run(claim).await }
    });
    within(async {
        while h.script.sends() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
    h.clock.advance_to(120_000);
    assert!(jobs.claim().await.unwrap().is_none());
    // Nor does a restarted process send it again.
    let restarted = h.jobs();
    restarted.start().await.unwrap();
    within(restarted.stop()).await;
    jobs.stop().await;
    assert_eq!(h.script.sends(), 2);
    let status = restarted.status(&project(), second.job_id).await.unwrap();
    assert_eq!(status.job.cells[0].state, CellState::Unresolved);
    let exposure = status.cost.held.nanos() + status.cost.unresolved.nanos();
    assert_eq!(exposure, one_hold.nanos());
}

/// The job cap holds under two workers that reserve at the same time.
#[tokio::test]
async fn two_workers_cannot_pass_the_job_cap() {
    let h = harness(1, &[OK, OK]).await;
    let jobs = h.jobs();
    // Room for one call's bound, not for two.
    let request = h.request(&["direct"], 2, Some("0.012"));
    let job = jobs.create(&scope(), &key("a"), request).await.unwrap();
    let one = jobs.claim().await.unwrap().unwrap();
    let two = jobs.claim().await.unwrap().unwrap();
    let (one, two) = within(async { tokio::join!(jobs.run(one), jobs.run(two)) }).await;
    one.unwrap();
    two.unwrap();
    assert_eq!(h.script.sends(), 1);
    let status = jobs.status(&project(), job.job_id).await.unwrap();
    let reasons: Vec<_> = status
        .job
        .cells
        .iter()
        .filter_map(|c| c.reason.as_deref())
        .collect();
    assert!(reasons.contains(&"budget_exceeded"), "{reasons:?}");
    let exposure = status.cost.held.nanos() + status.cost.unresolved.nanos();
    assert!(exposure > 0 && exposure <= 12_000_000, "{exposure}");
}
