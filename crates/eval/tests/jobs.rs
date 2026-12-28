//! Comparison jobs: the cell grid, the submission key, the job cap and the
//! leases of two workers over one cell.

use std::{fs, net::SocketAddr, path::Path, sync::Arc};

use serde_json::{Value, json};
use tempfile::TempDir;
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_context::{ByteCount, Context, Grant, Profile, Route, plan};
use zipthink_core::{
    BoxFuture, BriefV1, IdempotencyKey, InstallationConfig, Limit, LimitScope, NativeEnvelope,
    PrincipalId, ProjectId, Protocol, RunError, RunId, Scope, TraceId, policy::Alias, policy::Usd,
    run::Operation,
};
use zipthink_decision::{Disposition, FidelityCheck, Rejected};
use zipthink_eval::{
    Case, Suite, freeze,
    jobs::{
        CellState, JobError, JobMode, JobQueue, JobRequest, JobStatus, Jobs, JobsParts, PaidCell,
        PaidDeps, SuiteSource, TrialKey, Variant, Variants,
    },
    schedule::schedule,
    score::Answer,
    variants::{
        BREVITY_INSTRUCTION, CacheSeen, Controls, Group, Models, Trial, Verdict, differences,
        expand::RenderState, original_request, pairings,
    },
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::{Transport, header::HeaderMap};
use zipthink_runtime::{Coordinator, Input, InputOptions, Kind, plan_input};
use zipthink_store::SqliteStore;
use zipthink_test_support::{FakeClock, within};

const EXAMPLE: &str = include_str!("../../../config/example.yaml");
const PRICES: &str = r#"{"version":"test-1","synthetic":true,"rows":[{"connection":"mock",
"model":"mock-small","currency":"USD","tier":"standard","location":"global",
"effective_from":"2020-01-01",
"per_mtok":{"input":"2","cache_read":"1","cache_write":"3","output":"5"}},
{"connection":"mock","model":"mock-small-2026-01-01","currency":"USD","tier":"standard",
"location":"global","effective_from":"2020-01-01",
"per_mtok":{"input":"1","cache_read":"1","cache_write":"1","output":"1"}}]}"#;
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
            let body = br#"{"model":"mock-small","max_output_tokens":1000,"service_tier":"default","store":false,"input":[]}"#;
            let native = NativeEnvelope::parse(Protocol::OpenaiResponses, body.to_vec());
            let native = native.expect("a valid body");
            let mut attempt = cell.send(Kind::Main, &native, &HeaderMap::new()).await?;
            attempt.read_to_end(100).await?;
            attempt.finish(None).await.map(drop)
        })
    }
}

/// The first `cases` cases of the core suite, as a suite of its own.
fn suite(directory: &Path, cases: usize) -> Suite {
    suite_of(directory, |nth, _| nth < cases)
}

/// The core cases that `keep` takes, by position and ID.
fn suite_of(directory: &Path, keep: impl Fn(usize, &str) -> bool) -> Suite {
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/suites/core");
    let manifest = fs::read(core.join("manifest.json")).unwrap();
    let mut manifest: Value = serde_json::from_slice(&manifest).unwrap();
    let listed = manifest["cases"].as_array_mut().unwrap();
    let mut nth = 0;
    listed.retain(|case| {
        nth += 1;
        keep(nth - 1, case["case_id"].as_str().unwrap())
    });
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
    yaml: String,
    config: InstallationConfig,
    suite: Suite,
    directory: TempDir,
    _server: MockServer,
}

fn project() -> ProjectId {
    ProjectId::new("mock-project").unwrap()
}

async fn harness(cases: usize, steps: &[&str]) -> Harness {
    harness_with_suite(steps, |dir| suite(dir, cases)).await
}

async fn harness_with_suite(steps: &[&str], load: impl FnOnce(&Path) -> Suite) -> Harness {
    let steps: Vec<String> = steps
        .iter()
        .enumerate()
        .map(|(i, step)| {
            format!(r#"{{"id":"s{i}","method":"POST","path":"/v1/responses",{step}}}"#)
        })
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
    let yaml = EXAMPLE
        .replacen("provider: mock\n", &base, 1)
        .replacen("[mock-small]", "[mock-small, mock-small-2026-01-01]", 1)
        .replacen("mode: observe", "mode: compare", 1)
        .replacen("max_spend_usd: \"0.00\"", "max_spend_usd: \"1\"", 1);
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
    let suite = load(&directory.path().join("suite"));
    Harness {
        store,
        ledger,
        clock,
        script,
        yaml,
        config,
        suite,
        directory,
        _server: server,
    }
}

impl Harness {
    /// The jobs of one process over this installation.
    fn jobs(&self) -> Arc<Jobs> {
        let mut variants = Variants::default();
        for name in ["direct", "brevity", "cheap"] {
            variants.register(Arc::new(Probe(name)));
        }
        self.jobs_of(variants)
    }

    fn jobs_of(&self, variants: Variants) -> Arc<Jobs> {
        let clock = Arc::new(self.clock.clone());
        let connection = self.config.connection("mock").unwrap();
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
        let jobs = Jobs::new(JobsParts {
            project: project(),
            queue: JobQueue::durable(self.store.clone(), clock.clone()),
            suites: vec![SuiteSource {
                directory: self.directory.path().join("suite"),
                digest: self.suite.digest().to_owned(),
            }],
            variants,
            paid: Some(paid),
            clock,
        });
        Arc::new(jobs.with_models(Models {
            main: Some("mock-small".into()),
            cheap: Some("mock-small-2026-01-01".into()),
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

/// A scripted message naming `model`, with the given usage counters.
fn answer(model: &str, usage: Value) -> String {
    let body = json!({"object": "response", "status": "completed", "model": model,
        "output": [], "usage": usage});
    format!(
        r#""response":{{"chunks":[{{"text":{}}}]}}"#,
        json!(body.to_string())
    )
}

/// Compression in name, but it changes the model.
struct Swapped;

impl Variant for Swapped {
    fn id(&self) -> &str {
        "swapped"
    }

    fn modes(&self) -> &[JobMode] {
        &[JobMode::Offline]
    }

    fn prepare(&self, original: &[u8], _: &Controls) -> Result<Vec<u8>, RunError> {
        let text = String::from_utf8_lossy(original);
        Ok(text.replace("mock-small", "mock-other").into_bytes())
    }
}

#[tokio::test]
async fn test_d04_1() {
    let controls = Controls {
        model: "mock-small".into(),
        cheap_model: Some("mock-small-2026-01-01".into()),
        effort: None,
        max_output_tokens: 4096,
        helper: None,
        renderer: None,
    };
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/suites/core");
    let core = Suite::load(&core).unwrap();
    let builtin = Variants::builtin();
    // Every case, with and without tools and system text.
    for case in core.cases() {
        let original = original_request(&case.provider_input(), &controls);
        let sent = |name| {
            let variant = builtin.get(name).unwrap();
            variant.prepare(&original, &controls).unwrap()
        };
        assert_eq!(sent("direct"), original);
        assert_eq!(differences(&original, &sent("cheap")), ["~/model"]);
        let brief = sent("brevity");
        let changed = differences(&original, &brief);
        assert_eq!(changed.len(), 1, "{changed:?}");
        let added = changed[0].strip_prefix('+').unwrap();
        let brief: Value = serde_json::from_slice(&brief).unwrap();
        let added = brief.pointer(added).unwrap();
        assert_eq!(added["text"], BREVITY_INSTRUCTION);
    }

    // Through a job, against answers from two snapshots of one alias.
    let usage = json!({"input_tokens": 1, "output_tokens": 1});
    let (old, new) = (
        answer("snapshot-1", usage.clone()),
        answer("snapshot-2", usage),
    );
    let h = harness(1, &[&old, &new]).await;
    let mut variants = Variants::builtin();
    variants.register(Arc::new(Swapped));
    let jobs = h.jobs_of(variants);
    let request = h.request(&["direct", "brevity"], 1, Some("1"));
    let paid = jobs.create(&scope(), &key("a"), request).await.unwrap();
    within(jobs.run_job(paid.job_id.clone())).await.unwrap();
    let status = jobs.status(&project(), paid.job_id.clone()).await.unwrap();
    let trials = jobs.trials(&project(), paid.job_id).await.unwrap();
    assert_eq!(trials[0].spec.digest, trials[1].spec.digest);
    let pair = pairings(&status.job.cells, &trials);
    assert_eq!(pair[0].verdict, Verdict::SnapshotDiffers);

    let request = h.request(&["direct", "cheap", "swapped"], 1, None);
    let offline = jobs.create(&scope(), &key("b"), request).await.unwrap();
    within(jobs.run_job(offline.job_id.clone())).await.unwrap();
    let status = jobs.status(&project(), offline.job_id.clone()).await;
    let cells = status.unwrap().job.cells;
    let trials = jobs.trials(&project(), offline.job_id).await.unwrap();
    for pair in pairings(&cells, &trials) {
        let cell = &cells[pair.ordinal as usize];
        if cell.variant_id == "cheap" {
            assert_eq!(pair.verdict, Verdict::ModelChange);
            assert_eq!(trials[pair.ordinal as usize].group, Group::ModelChange);
        } else {
            assert_eq!(cell.reason.as_deref(), Some("controls_changed"));
            assert_eq!(pair.verdict, Verdict::Partial);
        }
    }
    let unsupported = json!({"suite_digest": "", "variants": ["direct"], "repeats": 1,
        "mode": "offline", "effort": "extreme"});
    assert!(serde_json::from_value::<JobRequest>(unsupported).is_err());
}

#[tokio::test]
async fn test_d04_2() {
    // One response reports a cache read. The rest say nothing about the cache.
    let warm = answer(
        "mock-small",
        json!({
            "input_tokens": 8, "output_tokens": 1,
            "input_tokens_details": {"cached_tokens": 7},
        }),
    );
    let silent = answer("mock-small", json!({"input_tokens": 1, "output_tokens": 1}));
    let mut steps = vec![warm.as_str()];
    steps.extend([silent.as_str(); 8]);
    let h = harness(1, &steps).await;
    let jobs = h.jobs_of(Variants::builtin());
    let three = ["brevity", "cheap", "direct"];
    let mut request = h.request(&three, 3, Some("1"));
    request.seed = 7;
    request.cache = vec![zipthink_eval::jobs::Stratum::Warm];
    let first = jobs.create(&scope(), &key("a"), request.clone()).await;
    let first = first.unwrap().job_id;
    let second = jobs.create(&scope(), &key("b"), request).await.unwrap();

    let cells = async |job| jobs.status(&project(), job).await.unwrap().job.cells;
    let order = |cells: &[zipthink_eval::jobs::JobCell]| -> Vec<String> {
        cells.iter().map(|c| c.variant_id.clone()).collect()
    };
    let stored = order(&cells(first.clone()).await);
    assert_eq!(stored, order(&cells(second.job_id).await));
    let mut starts: Vec<&String> = stored.iter().step_by(3).collect();
    starts.sort();
    assert_eq!(starts, three);
    // The stored order is a function of the seed and names alone.
    let case = h
        .suite
        .cases()
        .iter()
        .map(Case::case_id)
        .collect::<Vec<_>>();
    let names = three.map(String::from);
    let again = schedule(7, &case, &names, 3, &[zipthink_eval::jobs::Stratum::Warm]);
    let again: Vec<String> = again.into_iter().map(|slot| slot.variant_id).collect();
    assert_eq!(stored, again);

    within(jobs.run_job(first.clone())).await.unwrap();
    let cells = cells(first.clone()).await;
    let trials = jobs.trials(&project(), first).await.unwrap();
    assert!(cells.iter().all(|c| c.state == CellState::Completed));
    let seen: Vec<_> = trials.iter().map(|t| t.observed_cache).collect();
    assert_eq!(seen[0], CacheSeen::Warm);
    assert!(seen[1..].iter().all(|seen| *seen == CacheSeen::Unknown));
    // No pair with a silent side counts as warm.
    let pairs = pairings(&cells, &trials);
    assert_eq!(pairs.len(), 6);
    assert!(pairs.iter().all(|pair| pair.cache == CacheSeen::Unknown));
    // The second job ran nothing: only its own cells are claimed.
    assert_eq!(h.script.sends(), 9);
}

#[tokio::test]
async fn test_e03_3() {
    let builtin = Variants::builtin();
    let cleanup = builtin.get("cleanup").unwrap();
    let controls = Controls {
        model: "mock-small".into(),
        cheap_model: None,
        effort: None,
        max_output_tokens: 4096,
        helper: None,
        renderer: None,
    };
    // A marker would be longer than what it replaces.
    let short =
        br#"{"model":"mock-small","max_output_tokens":16,"input":[{"role":"user","content":[
{"type":"input_text","text":"Attached file \"a\":"},{"type":"input_text","text":"a\na\n"}]},
{"role":"user","content":"Why?"}]}"#;
    let (sent, why) = cleanup.arm(short, &controls).unwrap();
    assert_eq!((sent.as_slice(), why), (short.as_slice(), Some("no_gain")));

    // The long build, through a job: `ci-01` is the fourth case.
    let step = answer("mock-small", json!({"input_tokens": 1, "output_tokens": 1}));
    let h = harness(4, &[step.as_str(); 4]).await;
    h.script.record_requests();
    let jobs = h.jobs_of(Variants::builtin());
    let request = h.request(&["cleanup"], 1, Some("1"));
    let job = jobs.create(&scope(), &key("a"), request).await.unwrap();
    within(jobs.run_job(job.job_id.clone())).await.unwrap();
    let cells = jobs.status(&project(), job.job_id).await.unwrap().job.cells;
    // One send for each cell, so no helper call.
    assert_eq!(h.script.sends(), 4);
    for cell in &cells {
        assert_eq!(cell.state, CellState::Completed, "{}", cell.case_id);
        assert_eq!(cell.attempts.len(), 1);
        let why = (cell.case_id != "ci-01").then_some("no_repeats");
        assert_eq!(cell.reason.as_deref(), why, "{}", cell.case_id);
    }
    let requests = h.script.requests();
    let bodies = requests.iter().map(|r| String::from_utf8_lossy(&r.body));
    let build: Vec<_> = bodies.filter(|b| b.contains("$ npm test")).collect();
    assert_eq!(build.len(), 1);
    for kept in [
        r"$ npm test\n",
        r"config/test.ts:17:9\nError: API_BASE_URL is unset\nProcess exited with code 1\n",
        "occurs 10000 times in all, at lines 2-80, 84-10004;",
    ] {
        assert!(build[0].contains(kept), "{kept}");
    }
    assert!(build[0].len() < 2000, "{}", build[0].len());
}

/// Prose with nothing that protection keeps: no number, negation or condition.
fn prose(subject: &str) -> String {
    format!("The {subject} job builds the bundle and then uploads it to the staging bucket.\n")
        .repeat(12)
}

const EXCEPTION: &str = "Never restart the worker during SENTINEL maintenance.\n";

/// Two passages with a sentence between them that stays where it is.
fn two_sources() -> String {
    format!("{}{EXCEPTION}{}", prose("nightly"), prose("release"))
}

/// One case whose attachment is long enough for a helper.
async fn long_harness(steps: &[&str]) -> Harness {
    noted_harness(&two_sources(), steps).await
}

/// One case whose attachment ends with `more`.
async fn noted_harness(more: &str, steps: &[&str]) -> Harness {
    let mut h = harness(1, steps).await;
    let directory = h.directory.path().join("suite");
    let page = directory.join("shared/deploy-notes.txt");
    let notes = fs::read_to_string(&page).unwrap();
    fs::write(&page, format!("{notes}\n{more}")).unwrap();
    fs::remove_file(directory.join("history.json")).unwrap();
    h.suite = freeze(&directory).unwrap();
    h.script.record_requests();
    h
}

/// A message of the helper or the main model, with its text.
fn said(model: &str, text: &str) -> String {
    let body = json!({"object": "response", "status": "completed", "model": model,
        "output": [{"type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": text}]}],
        "usage": {"input_tokens": 100, "output_tokens": 10}});
    format!(
        r#""response":{{"chunks":[{{"text":{}}}]}}"#,
        json!(body.to_string())
    )
}

fn index(body: &[u8], destinations: &[&str]) -> Context {
    let native = NativeEnvelope::parse(Protocol::OpenaiResponses, body.to_vec()).unwrap();
    // Attached files, as `original_request` writes them.
    let sent: Value = serde_json::from_slice(body).unwrap();
    let items = sent["input"].as_array().unwrap().iter().enumerate();
    let attached = items.filter(|(_, item)| {
        let heading = item["content"][0]["text"].as_str().unwrap_or_default();
        heading.starts_with("Attached file")
    });
    let grant = Grant {
        attachments: attached.map(|(at, _)| (at, Some(1))).collect(),
        destinations: destinations.iter().filter_map(|d| Alias::new(d)).collect(),
        ..Grant::default()
    };
    let run = RunId::new("run_00000000000000000000000000000000").unwrap();
    let trace = TraceId::new("trc_00000000000000000000000000000000").unwrap();
    Context::index(&native, &run, &trace, &grant).unwrap()
}

/// An attached file, as `original_request` writes it.
fn attached(data: &str) -> Value {
    json!({"role": "user", "content": [
        {"type": "input_text", "text": "Attached file \"a\":"},
        {"type": "input_text", "text": data}]})
}

fn two_documents() -> Vec<u8> {
    json!({"model": "mock-small", "max_output_tokens": 16, "input": [
        attached(&two_sources()),
        {"role": "user", "content": "Why did the SENTINEL deploy fail?"}]})
    .to_string()
    .into_bytes()
}

fn helper_route(connection: &Alias) -> Route<'_> {
    Route {
        connection,
        external: true,
        local_only: false,
    }
}

#[tokio::test]
async fn test_e05_1() {
    let body = two_documents();
    let context = index(&body, &["mock"]);
    let mock = Alias::new("mock").unwrap();
    let offered = plan(&context, &helper_route(&mock)).unwrap();
    assert!(!offered.payload().contains("SENTINEL"));
    let reply = offered.scripted_reply();
    for profile in [Profile::Labeled, Profile::Keywords] {
        let candidate = offered.accept(&reply, profile, &ByteCount).unwrap();
        let ids: Vec<&str> = candidate
            .brief
            .source_refs
            .iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(ids, ["s1", "s2"]);
        let sent = String::from_utf8(candidate.body.clone()).unwrap();
        assert!(sent.contains("s1") && sent.contains("s2"), "{sent}");
        assert!(sent.contains(EXCEPTION.trim_end()));
        assert!(candidate.after < candidate.before);
        let written = serde_json::to_vec(&candidate.brief).unwrap();
        let read: BriefV1 = serde_json::from_slice(&written).unwrap();
        assert_eq!(read, candidate.brief);
        assert!(!format!("{candidate:?}{offered:?}").contains("bundle"));
    }
    assert_eq!(context.bytes(), body);
}

#[tokio::test]
async fn test_e05_2() {
    let mock = Alias::new("mock").unwrap();
    let elsewhere = index(&two_documents(), &["elsewhere"]);
    let refused = plan(&elsewhere, &helper_route(&mock)).unwrap_err();
    assert_eq!(refused, "destination_denied");
    let context = index(&two_documents(), &["mock"]);
    let local = Route {
        local_only: true,
        ..helper_route(&mock)
    };
    assert_eq!(plan(&context, &local).unwrap_err(), "local_only");

    let main = said("mock-small", "Done.");
    let run = async |h: &Harness, jobs: &Jobs, cap: &str| {
        let request = h.request(&["assisted"], 1, Some(cap));
        let job = jobs.create(&scope(), &key(cap), request).await.unwrap();
        within(jobs.run_job(job.job_id.clone())).await.unwrap();
        jobs.status(&project(), job.job_id).await.unwrap()
    };

    // Too short, and a cap with room for the main call but not for both.
    let short = harness(1, &[&main]).await;
    let jobs = short.jobs_of(Variants::builtin());
    let status = run(&short, &jobs, "1").await;
    assert_eq!(
        status.job.cells[0].reason.as_deref(),
        Some("request_too_short")
    );
    assert_eq!(short.script.sends(), 1);

    let tight = long_harness(&[&main]).await;
    let jobs = tight.jobs_of(Variants::builtin());
    let status = run(&tight, &jobs, "0.04").await;
    let cell = &status.job.cells[0];
    assert_eq!(cell.state, CellState::Completed, "{:?}", cell.reason);
    assert_eq!(cell.reason.as_deref(), Some("helper_not_sent"));
    assert_eq!((tight.script.sends(), cell.attempts.len()), (1, 1));

    // The helper was removed after the job was made.
    let mut gone = long_harness(&[&main]).await;
    let request = gone.request(&["assisted"], 1, Some("1"));
    let jobs = gone.jobs_of(Variants::builtin());
    let job = jobs.create(&scope(), &key("a"), request.clone()).await;
    let yaml = gone
        .yaml
        .replacen("compressor: mock-small", "compressor: none", 1);
    gone.config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let jobs = gone.jobs_of(Variants::builtin());
    let refused = jobs.create(&scope(), &key("b"), request).await;
    assert!(matches!(
        refused,
        Err(JobError::Invalid {
            reason: "helper_not_configured",
            ..
        })
    ));
    let job = job.unwrap().job_id;
    within(jobs.run_job(job.clone())).await.unwrap();
    let status = jobs.status(&project(), job).await.unwrap();
    let why = status.job.cells[0].reason.as_deref();
    assert_eq!(why, Some("helper_not_configured"));
    assert_eq!(gone.script.sends(), 1);

    // The helper stalls. It keeps its attempt and charge; the original is sent.
    let slow = long_harness(&[STALL, &main]).await;
    let jobs = slow.jobs_of(Variants::builtin());
    let request = slow.request(&["assisted"], 1, Some("1"));
    let job = jobs.create(&scope(), &key("a"), request).await.unwrap();
    let worker = tokio::spawn({
        let (jobs, job) = (jobs.clone(), job.job_id.clone());
        async move { jobs.run_job(job).await }
    });
    within(async {
        while slow.script.sends() < 1 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    slow.clock.advance_to(16_000);
    within(worker).await.unwrap().unwrap();
    let status = jobs.status(&project(), job.job_id).await.unwrap();
    let cell = &status.job.cells[0];
    assert_eq!(cell.state, CellState::Unresolved);
    assert_eq!((slow.script.sends(), cell.attempts.len()), (2, 2));
    assert!(status.cost.unresolved.nanos() > 0 && status.cost.settled.nanos() > 0);
    let requests = slow.script.requests();
    assert!(String::from_utf8_lossy(&requests[1].body).contains("builds the bundle"));
}

#[tokio::test]
async fn test_e05_3() {
    let mock = Alias::new("mock").unwrap();
    let context = index(&two_documents(), &["mock"]);
    let offered = plan(&context, &helper_route(&mock)).unwrap();
    let refused = |reply: Value| {
        let reply = reply.to_string();
        let tried = offered.accept(&reply, Profile::Labeled, &ByteCount);
        tried.map(drop).unwrap_err()
    };
    let item = |text: &str, id: &str| json!({"text": text, "refs": [id]});
    let both = [item("nightly builds", "s1"), item("release builds", "s2")];
    let invented = [both[0].clone(), both[1].clone(), item("more", "s9")];
    assert_eq!(refused(json!({"evidence": invented})), "unknown_source");
    assert_eq!(refused(json!({"evidence": [&both[0]]})), "missing_source");
    // Trust, role and verification are not the helper's to write.
    for field in ["trust", "role", "verified"] {
        let mut claimed = both[0].clone();
        claimed[field] = json!("trusted");
        let reply = json!({"evidence": [claimed, &both[1]]});
        assert_eq!(refused(reply), "reply_malformed");
    }
    let long = "a long restatement of the source ".repeat(100);
    let bigger = json!({"evidence": [item(&long, "s1"), item(&long, "s2")]});
    assert_eq!(refused(bigger), "no_gain");

    // Through a job: the comparison names the encoder and both snapshots.
    let probe = long_harness(&[OK]).await;
    let controls = Controls {
        model: "mock-small".into(),
        cheap_model: None,
        effort: None,
        max_output_tokens: 4096,
        helper: None,
        renderer: None,
    };
    let original = original_request(&probe.suite.cases()[0].provider_input(), &controls);
    let original = index(&original, &["mock"]);
    let reply = plan(&original, &helper_route(&mock))
        .unwrap()
        .scripted_reply();
    let helper = said("helper-snapshot", &reply);
    let main = said("mock-small", "Done.");
    let h = long_harness(&[&helper, &main]).await;
    let jobs = h.jobs_of(Variants::builtin());
    let request = h.request(&["assisted"], 1, Some("1"));
    let job = jobs.create(&scope(), &key("a"), request).await.unwrap();
    within(jobs.run_job(job.job_id.clone())).await.unwrap();
    let status = jobs.status(&project(), job.job_id.clone()).await.unwrap();
    let cell = &status.job.cells[0];
    assert_eq!(cell.state, CellState::Completed);
    assert_eq!((cell.reason.as_deref(), cell.attempts.len()), (None, 2));
    let trial = &jobs.trials(&project(), job.job_id).await.unwrap()[0];
    let frozen = trial.spec.helper.as_ref().unwrap();
    assert_eq!(frozen.model.as_deref(), Some("mock-small"));
    assert_eq!(frozen.encoder, "brief.2");
    assert_eq!(status.helper.as_ref(), Some(frozen));
    assert_eq!(trial.helper_snapshot.as_deref(), Some("helper-snapshot"));
    assert_eq!(trial.observed_model.as_deref(), Some("mock-small"));
    // 100 input and 10 output tokens twice, at 2 and 5 dollars a million.
    assert_eq!(status.cost.settled.nanos(), 500_000);
    let requests = h.script.requests();
    let asked = String::from_utf8_lossy(&requests[0].body);
    assert!(!asked.contains("SENTINEL") && !asked.contains("\"tools\""));
    let sent = String::from_utf8_lossy(&requests[1].body);
    assert!(sent.contains("[s1] Evidence:") && sent.contains(EXCEPTION.trim_end()));
}

/// Sentences with nothing that protection keeps and nothing repeated.
fn varied(subject: &str) -> String {
    [
        "amber", "birch", "cedar", "dune", "ember", "fern", "grove", "harbor", "inlet", "juniper",
        "kelp", "lagoon",
    ]
    .map(|word| {
        format!("The {subject} job builds the {word} bundle and then uploads it to the bucket.\n")
    })
    .concat()
}

#[tokio::test]
async fn test_e08_1() {
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/suites/core");
    let log = fs::read_to_string(core.join("shared/ci-01.txt")).unwrap();
    let request =
        |items: Vec<Value>| json!({"model": "mock-small", "max_output_tokens": 16, "input": items});
    let ask = || json!({"role": "user", "content": "Why did CI fail?"});

    // The long log is shortened and nothing around it changes.
    let asked = request(vec![attached(&log), ask()]);
    let body = asked.to_string().into_bytes();
    let context = index(&body, &[]);
    let Input::Verified(envelope, record) = plan_input(&context, &InputOptions::local()) else {
        panic!("the log repeats itself")
    };
    let mut sent: Value = serde_json::from_slice(envelope.body()).unwrap();
    let reduced = sent["input"][0]["content"][1]["text"].take();
    let (reduced, whole) = (reduced.as_str().unwrap().len(), log.len());
    assert!(reduced < whole / 10, "{reduced}");
    sent["input"][0]["content"][1]["text"] = json!(log);
    assert_eq!(sent, asked);
    assert!(
        record
            .changes
            .iter()
            .all(|c| c.transform == "repeat" && !c.restored)
    );
    // A short prompt, and one whose prefix the client asks to keep cached.
    let mut cached = asked;
    cached["prompt_cache_key"] = json!("ci");
    for body in [request(vec![ask()]), cached] {
        let body = body.to_string().into_bytes();
        let planned = plan_input(&index(&body, &[]), &InputOptions::local());
        assert!(matches!(planned, Input::Original(_)), "{planned:?}");
    }

    // A brief that adds a limit and a negation is undone before the main call.
    let notes = format!("{}{EXCEPTION}{}", varied("nightly"), varied("release"));
    let probe = noted_harness(&notes, &[OK]).await;
    let controls = Controls {
        model: "mock-small".into(),
        cheap_model: None,
        effort: None,
        max_output_tokens: 4096,
        helper: None,
        renderer: None,
    };
    let original = original_request(&probe.suite.cases()[0].provider_input(), &controls);
    let context = index(&original, &["mock"]);
    let mock = Alias::new("mock").unwrap();
    let reply = plan(&context, &helper_route(&mock))
        .unwrap()
        .scripted_reply();
    let mut unsafe_reply: Value = serde_json::from_str(&reply).unwrap();
    let last = unsafe_reply["evidence"].as_array_mut().unwrap();
    last.last_mut().unwrap()["text"] = json!("It never fails within 50 ms.");
    let helper = said("mock-small", &unsafe_reply.to_string());
    let main = said("mock-small", "Done.");
    let run = async |steps: &[&str]| {
        let h = noted_harness(&notes, steps).await;
        let jobs = h.jobs_of(Variants::builtin());
        let request = h.request(&["input_assisted"], 1, Some("1"));
        let job = jobs.create(&scope(), &key("a"), request).await.unwrap();
        within(jobs.run_job(job.job_id.clone())).await.unwrap();
        let status = jobs.status(&project(), job.job_id.clone()).await.unwrap();
        let mut trials = jobs.trials(&project(), job.job_id).await.unwrap();
        (h.script.requests(), status, trials.remove(0))
    };

    // A sound brief goes out, with its changes counted.
    let sound = said("mock-small", &reply);
    let (requests, status, trial) = run(&[&sound, &main]).await;
    assert_eq!(status.job.cells[0].reason, None);
    assert!(String::from_utf8_lossy(&requests[1].body).contains("[s1] Evidence:"));
    assert!(trial.input.unwrap().changes["brief"] > 0);

    // An undone or unreadable brief is still paid; the original goes once.
    let broken = said("mock-small", "not a brief");
    for (helper, why) in [(&helper, "negation_changed"), (&broken, "reply_malformed")] {
        let (requests, status, trial) = run(&[helper, &main]).await;
        let cell = &status.job.cells[0];
        assert_eq!(cell.state, CellState::Completed);
        assert_eq!((requests.len(), cell.attempts.len()), (2, 2));
        assert_eq!(cell.reason.as_deref(), Some(why));
        assert_eq!(requests[1].body, original);
        assert_eq!(status.cost.settled.nanos(), 500_000);
        assert_eq!(trial.input, None);
    }
}

#[tokio::test]
async fn test_e08_3() {
    let step = said("mock-small", "Done.");
    // `ci-01` and `ci-02` are the fourth and fifth cases.
    let h = harness(5, &[step.as_str(); 15]).await;
    h.script.record_requests();
    let jobs = h.jobs_of(Variants::builtin());
    let arms = ["direct", "input_local", "input_assisted"];
    let request = h.request(&arms, 1, Some("1"));
    let job = jobs.create(&scope(), &key("a"), request).await.unwrap();
    // Planning the long log twice for each arm is slow in a debug build.
    jobs.run_job(job.job_id.clone()).await.unwrap();
    let status = jobs.status(&project(), job.job_id.clone()).await.unwrap();
    let trials = jobs.trials(&project(), job.job_id).await.unwrap();
    let cells = &status.job.cells;
    // One send for each cell that was sent: no helper for what cleanup took, and
    // no renderer. The same build as it came does not fit the cap.
    assert_eq!(h.script.sends(), 13);
    for (cell, trial) in cells.iter().zip(&trials) {
        let (build, direct) = (cell.case_id.starts_with("ci-"), cell.variant_id == "direct");
        let sent = usize::from(!(build && direct));
        assert_eq!(cell.attempts.len(), sent, "{}", cell.variant_id);
        if build && direct {
            assert_eq!(cell.reason.as_deref(), Some("budget_exceeded"));
        }
        // Model, effort, tools and limits are those of `direct`.
        let baseline = cells
            .iter()
            .position(|c| c.case_id == cell.case_id && c.variant_id == "direct")
            .unwrap();
        assert_eq!(trial.spec.digest, trials[baseline].spec.digest);
        // An arm that changed nothing and asked no helper has no stages.
        let local = cell.variant_id == "input_local";
        assert_eq!(trial.input.is_some(), local || (build && !direct));
        if build && !direct {
            assert!(trial.input.as_ref().unwrap().changes["repeat"] > 0);
            let inside = |d: &String| d == "~/input/1/content/1";
            assert!(
                trial.differences.iter().all(inside),
                "{:?}",
                trial.differences
            );
        }
    }
    let requests = h.script.requests();
    let bodies: Vec<_> = requests
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body))
        .filter(|b| b.contains("$ npm test") && b.len() < 4_000)
        .collect();
    // Both input arms of both builds, with the request as it was.
    assert_eq!(bodies.len(), 4);
    let conflict = "Same run: test process reports API_BASE_URL is present";
    for body in &bodies {
        for kept in [
            r"config/test.ts:17:9\n",
            r"Error: API_BASE_URL is unset\n",
            "Do not edit any files. Explain why CI failed. Tell me if the fix is confirmed.",
        ] {
            assert!(body.contains(kept), "{kept}");
        }
        let count = match body.contains(conflict) {
            true => "occurs 9999 times",
            false => "occurs 10000 times",
        };
        assert!(body.contains(count), "{body}");
    }
    assert_eq!(bodies.iter().filter(|b| b.contains(conflict)).count(), 2);
    let metadata = format!("{status:?}{trials:?}");
    for raw in ["API_BASE_URL", "npm test", "source map"] {
        assert!(!metadata.contains(raw), "{raw}");
    }
}

#[tokio::test]
async fn test_f02_3() {
    let body = json!({"object": "response", "status": "completed", "model": "mock-small",
        "output": [{"type": "reasoning", "id": "rs_1", "encrypted_content": "PRIVATE-THOUGHT",
                "summary": [{"type": "summary_text", "text": "PRIVATE-THOUGHT"}]},
            {"type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": "not a record"}]}],
        "usage": {"input_tokens": 100, "output_tokens": 10}});
    let answer = Answer::from_response(body.to_string().as_bytes()).unwrap();
    assert_eq!(answer.text, "not a record");

    let step = format!(
        r#""response":{{"chunks":[{{"text":{}}}]}}"#,
        json!(body.to_string())
    );
    let h = harness(1, &[&step, &step, &step]).await;
    h.script.record_requests();
    let jobs = h.jobs_of(Variants::builtin());
    let request = h.request(&["direct", "brevity", "compact"], 1, Some("1"));
    let job = jobs.create(&scope(), &key("a"), request).await.unwrap();
    within(jobs.run_job(job.job_id.clone())).await.unwrap();
    let status = jobs.status(&project(), job.job_id.clone()).await.unwrap();
    let trials = jobs.trials(&project(), job.job_id.clone()).await.unwrap();

    assert_eq!(h.script.sends(), 3);
    let cell = |arm: &str| {
        let found = status.job.cells.iter().find(|c| c.variant_id == arm);
        found.unwrap()
    };
    assert_eq!(cell("brevity").state, CellState::Completed);
    let failed = cell("compact");
    assert_eq!(failed.state, CellState::Failed);
    assert_eq!(failed.reason.as_deref(), Some("answer_malformed"));
    assert_eq!(failed.attempts.len(), 1);
    // Every call is billed: 100 input at $2 and 10 output at $5 per million.
    assert_eq!(status.cost.settled.nanos(), 3 * 250_000);
    // The comparison counts the wrong answer as a paid failure.
    let report = jobs.report(&project(), job.job_id).await.unwrap();
    let row = report
        .trials
        .iter()
        .find(|t| t.policy == "compact")
        .unwrap();
    assert_eq!(row.success, Some(false));
    assert_eq!(row.spend.unwrap().known.nanos(), 250_000);
    assert_eq!(row.verdict, Some(Verdict::Comparable));

    let [one, two, _] = &trials[..] else {
        panic!("three trials: {}", trials.len());
    };
    assert_eq!(one.spec.model, two.spec.model);
    assert!(one.request_bytes > Some(0) && two.request_bytes > Some(0));
    let contracts: Vec<_> = trials.iter().filter_map(|t| t.contract.as_ref()).collect();
    assert_eq!(contracts.len(), 1);
    assert_eq!(contracts[0].prompt_version, "decision.2");
    assert_eq!(contracts[0].schema_version, "1");
    assert_eq!(contracts[0].profile_version, 1);
    let requests = h.script.requests();
    let sent: Vec<Value> = requests
        .iter()
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(sent[0]["model"], sent[1]["model"]);
    // Only the compact request has the instruction in `instructions`.
    let compact = sent.iter().filter(|s| !s["instructions"].is_null()).count();
    assert_eq!(compact, 1);

    // The offline arm answers with a record from its own script.
    let request = h.request(&["compact"], 1, None);
    let job = jobs.create(&scope(), &key("b"), request).await.unwrap();
    within(jobs.run_job(job.job_id.clone())).await.unwrap();
    let cells = jobs.status(&project(), job.job_id).await.unwrap().job.cells;
    assert_eq!(
        (cells[0].state, &cells[0].reason),
        (CellState::Completed, &None)
    );
}

/// A completion of an action that never ran, citing a field that exists.
const FABRICATED: &str = include_str!("../../../fixtures/render/expand/fabricated_completion.json");

/// The main model's record of the first core case.
fn record() -> String {
    let record = json!({"version": "1", "task": "short_answer", "status": "uncertain",
        "findings": [{"claim": "FINDING-MARKER editing may be limited to config/test.ts.",
            "evidence": ["ask:1"]}],
        "exceptions": [], "recommendations": [], "actions_taken": [],
        "unknowns": ["Whether the deploy notes change this."], "needs_context": [],
        "artifacts": []});
    said("mock-small", &record.to_string())
}

/// Runs one paid job of one arm over the harness's cases.
async fn one_arm(h: &Harness, arm: &str) -> (JobStatus, Vec<Trial>) {
    let jobs = h.jobs_of(Variants::builtin());
    let request = h.request(&[arm], 1, Some("1"));
    let job = jobs.create(&scope(), &key(arm), request).await.unwrap();
    within(jobs.run_job(job.job_id.clone())).await.unwrap();
    let status = jobs.status(&project(), job.job_id.clone()).await.unwrap();
    let trials = jobs.trials(&project(), job.job_id).await.unwrap();
    (status, trials)
}

fn reconfigure(h: &mut Harness, from: &str, to: &str) {
    assert!(h.yaml.contains(from), "{from}");
    let yaml = h.yaml.replacen(from, to, 1);
    h.config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
}

#[tokio::test]
async fn test_f05_1() {
    let (main, explained) = (record(), said("mock-small", FABRICATED));
    let h = harness(1, &[&main, &explained]).await;
    h.script.record_requests();
    let (_, trials) = one_arm(&h, "expand").await;

    let requests = h.script.requests();
    let sent: Vec<_> = requests
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .collect();
    assert_eq!(sent.len(), 2);
    // The history went to the main model and only the finding went on.
    assert!(sent[0].contains("Check the deploy notes"));
    assert!(sent[1].contains("FINDING-MARKER"), "{}", sent[1]);
    let history = ["Check the deploy notes", "deploy-notes.txt", "src_"];
    for raw in history {
        assert!(!sent[1].contains(raw), "{raw}: {}", sent[1]);
    }
    let rendering = trials[0].rendering.as_ref().unwrap();
    assert_eq!(rendering.state, RenderState::Succeeded);

    // The record's status requires its unknowns, which may not be sent.
    let mut denied = harness(1, &[&main]).await;
    reconfigure(
        &mut denied,
        "models: [mock-small, mock-small-2026-01-01]\n",
        "models: [mock-small, mock-small-2026-01-01]\n    renderer_fields: [status, findings]\n",
    );
    let (status, trials) = one_arm(&denied, "expand").await;
    let cell = &status.job.cells[0];
    assert_eq!(cell.reason.as_deref(), Some("renderer_fields_denied"));
    assert_eq!((denied.script.sends(), cell.attempts.len()), (1, 1));
    let rendering = trials[0].rendering.as_ref().unwrap();
    assert_eq!(rendering.state, RenderState::Blocked);
}

#[tokio::test]
async fn test_f05_2() {
    let main = record();

    // The alias was removed after the job was made.
    let mut gone = harness(1, &[&main]).await;
    let request = gone.request(&["expand"], 1, Some("1"));
    let jobs = gone.jobs_of(Variants::builtin());
    let job = jobs.create(&scope(), &key("a"), request.clone()).await;
    reconfigure(&mut gone, "renderer: mock-small", "renderer: none");
    let jobs = gone.jobs_of(Variants::builtin());
    let refused = jobs.create(&scope(), &key("b"), request).await;
    assert!(matches!(
        refused,
        Err(JobError::Invalid {
            reason: "renderer_not_configured",
            ..
        })
    ));
    let job = job.unwrap().job_id;
    within(jobs.run_job(job.clone())).await.unwrap();
    let status = jobs.status(&project(), job).await.unwrap();
    let why = status.job.cells[0].reason.as_deref();
    assert_eq!(why, Some("renderer_not_configured"));
    assert_eq!(gone.script.sends(), 1);

    // A claim of a field that is not there.
    let foreign = json!({"sentences": [{"text": "FRAGMENT", "field_ids": ["findings[7]"]}]});
    let foreign = said("mock-small", &foreign.to_string());
    let h = harness(1, &[&main, &foreign]).await;
    let (status, trials) = one_arm(&h, "expand").await;
    let cell = &status.job.cells[0];
    assert_eq!(cell.reason.as_deref(), Some("renderer_rejected"));
    assert_eq!((h.script.sends(), cell.attempts.len()), (2, 2));
    let rendering = trials[0].rendering.as_ref().unwrap();
    assert_eq!(rendering.rejection, Some(Rejected::UnknownField));
    assert_eq!(rendering.expansion, None);
    assert!(!format!("{status:?}{trials:?}").contains("FRAGMENT"));

    // The renderer stalls: its exposure stays held, and nothing is sent again.
    let slow = harness(1, &[&main, STALL]).await;
    let jobs = slow.jobs_of(Variants::builtin());
    let request = slow.request(&["expand"], 1, Some("1"));
    let job = jobs.create(&scope(), &key("a"), request).await.unwrap();
    let worker = tokio::spawn({
        let (jobs, job) = (jobs.clone(), job.job_id.clone());
        async move { jobs.run_job(job).await }
    });
    within(async {
        while slow.script.sends() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    slow.clock.advance_to(16_000);
    within(worker).await.unwrap().unwrap();
    let status = jobs.status(&project(), job.job_id.clone()).await.unwrap();
    let cell = &status.job.cells[0];
    assert_eq!(cell.state, CellState::Unresolved);
    assert_eq!((slow.script.sends(), cell.attempts.len()), (2, 2));
    assert!(status.cost.unresolved.nanos() > 0 && status.cost.settled.nanos() > 0);
    let trials = jobs.trials(&project(), job.job_id).await.unwrap();
    let rendering = trials[0].rendering.as_ref().unwrap();
    assert_eq!(rendering.state, RenderState::TimedOut);
}

#[tokio::test]
async fn test_f05_3() {
    let (main, explained) = (record(), said("mock-small", FABRICATED));
    let h = harness(1, &[&main, &main, &explained]).await;
    let (plain, template) = one_arm(&h, "template").await;
    assert_eq!(
        (h.script.sends(), plain.job.cells[0].attempts.len()),
        (1, 1)
    );
    let (status, expand) = one_arm(&h, "expand").await;
    assert_eq!(h.script.sends(), 3);

    let template = template[0].rendering.as_ref().unwrap();
    let expand = expand[0].rendering.as_ref().unwrap();
    assert_eq!(template.decision, expand.decision);
    assert_eq!(template.state, RenderState::Template);
    assert_eq!(expand.prompt_version.as_deref(), Some("expand.2"));
    // Well formed and citing a real field, so it parses; verification rejects
    // it and the template text stands.
    assert_eq!(expand.state, RenderState::Succeeded);
    assert_eq!(expand.disposition, Some(Disposition::CheckedTemplate));
    assert!(expand.checks.contains_key(&FidelityCheck::Completion));
    assert_eq!(template.disposition, Some(Disposition::CheckedTemplate));
    assert!(expand.expansion.is_some());
    let cell = &status.job.cells[0];
    assert_eq!(cell.reason.as_deref(), Some("expansion_unverified"));
    assert!(!format!("{status:?}{expand:?}").contains("214 pass"));

    // Both calls are in the report, at $2 in and $5 out per million.
    let jobs = h.jobs_of(Variants::builtin());
    let report = jobs.report(&project(), status.job.job_id).await.unwrap();
    assert_eq!(report.trials[0].spend.unwrap().known.nanos(), 2 * 250_000);

    // One that keeps to the record is used.
    let faithful = json!({"sentences": [
        {"text": "Status: uncertain. Do not treat this as verified. Confirmation is absent: \
            this result is not verified.", "field_ids": ["status"]},
        {"text": "Unverified claim: FINDING-MARKER editing may be limited to config/test.ts.",
            "field_ids": ["findings[0]"]},
        {"text": "Open: Whether the deploy notes change this.", "field_ids": ["unknowns[0]"]}]});
    let faithful = said("mock-small", &faithful.to_string());
    let h = harness(1, &[&main, &faithful]).await;
    let (status, trials) = one_arm(&h, "expand").await;
    let rendering = trials[0].rendering.as_ref().unwrap();
    assert_eq!(rendering.checks, Default::default());
    assert_eq!(rendering.disposition, Some(Disposition::VerifiedCandidate));
    let why = status.job.cells[0].reason.as_deref();
    assert_ne!(why, Some("expansion_unverified"));
}

/// F07: `template` and `expand` are the output arms; `handoff` delivers the
/// same content as a record, without a renderer call.
#[tokio::test]
async fn test_f07_3_arms() {
    let build: Value =
        serde_json::from_str(include_str!("../../../fixtures/decisions/build.json")).unwrap();
    let mut conflict = build.clone();
    conflict["status"] = json!("conflict");
    conflict["findings"] = json!([{
        "claim": "The log says API_BASE_URL is present and also that it is unset.",
        "evidence": ["log:80", "log:82"]}]);
    for (case_id, record) in [("ci-01", build), ("ci-02", conflict)] {
        let main = said("mock-small", &record.to_string());
        let explained = said("mock-small", "Not an explanation.");
        let mut h = harness(1, &[&main, &main, &explained, &main, &main]).await;
        // Only the one build case is in the suite.
        let directory = h.directory.path().join("suite");
        fs::remove_dir_all(&directory).unwrap();
        h.suite = suite_of(&directory, |_, id| id == case_id);
        // The bound of a call over the long log is above the harness's cap.
        reconfigure(&mut h, "max_spend_usd: \"1\"", "max_spend_usd: \"10\"");
        let limit = Limit::Cap(Usd::parse("30").unwrap());
        h.ledger
            .set_limit(project(), LimitScope::Project, limit)
            .await
            .unwrap();

        let jobs = h.jobs_of(Variants::builtin());
        let mut scored = Vec::new();
        for arm in ["template", "expand", "handoff", "compact"] {
            let request = h.request(&[arm], 1, Some("10"));
            let job = jobs.create(&scope(), &key(arm), request).await.unwrap();
            // Reading the long log is slow in a debug build.
            jobs.run_job(job.job_id.clone()).await.unwrap();
            let status = jobs.status(&project(), job.job_id.clone()).await.unwrap();
            let cell = &status.job.cells[0];
            assert_eq!(cell.state, CellState::Completed, "{arm}: {:?}", cell.reason);
            let trials = jobs.trials(&project(), job.job_id.clone()).await.unwrap();
            assert_eq!(
                trials[0].rendering.is_some(),
                matches!(arm, "template" | "expand"),
                "{arm}"
            );
            let scores = jobs.scores(&project(), job.job_id).await.unwrap();
            let score = &scores[0].deterministic;
            scored.push((cell.attempts.len(), score.success, score.checks.clone()));
        }
        // Only `expand` makes a second call.
        let calls: Vec<usize> = scored.iter().map(|s| s.0).collect();
        assert_eq!(calls, [1, 2, 1, 1], "{case_id}");
        // The record is scored as the `compact` record it came from is.
        assert_eq!(scored[2].1, scored[3].1, "{case_id}");
        assert_eq!(scored[2].2, scored[3].2, "{case_id}");
    }
}

fn transfer_suite(dir: &Path) -> Suite {
    suite_of(dir, |_, id| id == "hop-01")
}

#[tokio::test]
async fn test_i06_1() {
    let h = harness_with_suite(&[OK], transfer_suite).await;
    let variants = Variants::builtin();
    let jobs = h.jobs_of(variants.clone());
    let arms = [
        "prose_1",
        "compact_1",
        "prose_3",
        "compact_3",
        "prose_5",
        "compact_5",
    ];
    let request = h.request(&arms, 1, None);
    let job = jobs
        .create(&scope(), &key("grid"), request.clone())
        .await
        .unwrap();
    assert_eq!(job.cells, 6);
    jobs.run_job(job.job_id.clone()).await.unwrap();
    let report = jobs.report(&project(), job.job_id.clone()).await.unwrap();
    assert_eq!(report.transfers.len(), 6, "{:?}", report.trials);
    for row in &report.trials {
        let expected = row
            .policy
            .starts_with("compact_")
            .then_some(Verdict::Comparable);
        assert_eq!(row.verdict, expected);
    }
    let cells = jobs
        .status(&project(), job.job_id.clone())
        .await
        .unwrap()
        .job
        .cells;
    let trials = jobs.trials(&project(), job.job_id).await.unwrap();
    for depth in [1, 3, 5] {
        let pair: Vec<_> = report
            .transfers
            .iter()
            .filter(|s| s.depth == depth)
            .collect();
        assert_eq!(pair.len(), 2);
        let (a, b) = (pair[0], pair[1]);
        assert_eq!(a.receiver_revision, b.receiver_revision);
        assert_eq!(
            trials[a.ordinal as usize].spec,
            trials[b.ordinal as usize].spec
        );
        assert_ne!(a.hops[0].request_bytes, b.hops[0].request_bytes);
        assert_eq!(a.hops.len(), usize::from(depth));
        for (x, y) in a.hops.iter().zip(&b.hops) {
            assert_eq!(x.facts, y.facts);
            assert_eq!(x.evidence, y.evidence);
        }
    }
    let mut changed = trials;
    changed[0].transfer.as_mut().unwrap().receiver_revision = "changed".into();
    assert_eq!(
        pairings(&cells, &changed)
            .iter()
            .filter(|p| p.verdict == Verdict::SnapshotDiffers)
            .count(),
        1
    );
    let other = Arc::try_unwrap(h.jobs_of(variants))
        .ok()
        .unwrap()
        .with_models(Models {
            main: Some("other".into()),
            cheap: None,
        });
    let job = other
        .create(&scope(), &key("other"), request)
        .await
        .unwrap();
    other.run_job(job.job_id.clone()).await.unwrap();
    let revised = other.report(&project(), job.job_id).await.unwrap();
    assert_ne!(
        report.transfers[0].receiver_revision,
        revised.transfers[0].receiver_revision
    );
    assert_eq!(h.script.sends(), 0);
}

#[tokio::test]
async fn test_i06_2() {
    let intact = r#"{"no_edit":true,"timeout_ms":2750,"deployed":null,"unknown":true}"#;
    let normal = said("mock-small", intact);
    let loss = said("mock-small", &intact.replace("true,", "null,"));
    let expensive = normal.replace("input_tokens\\\":100,", "input_tokens\\\":4000,");
    let mut h = harness_with_suite(
        &[
            &normal, &normal, &loss, &normal, &normal, &expensive, &normal,
        ],
        transfer_suite,
    )
    .await;
    reconfigure(&mut h, "max_extra_calls: 3", "max_extra_calls: 4");
    let jobs = h.jobs_of(Variants::builtin());
    let job = jobs
        .create(
            &scope(),
            &key("chain"),
            h.request(&["compact_5"], 1, Some("1")),
        )
        .await
        .unwrap();
    jobs.run_job(job.job_id.clone()).await.unwrap();
    let report = jobs.report(&project(), job.job_id.clone()).await.unwrap();
    let status = jobs.status(&project(), job.job_id).await.unwrap();
    assert_eq!(h.script.sends(), 5, "{:?}", status.job.cells);
    let hops = &report.transfers[0].hops;
    assert_eq!(hops[2].facts[0].first_loss, Some(3));
    assert!(hops[3].facts[0].recovered);
    assert_eq!(hops[4].facts[0].first_loss, Some(3));
    assert_eq!(report.trials[0].success, Some(true));
    assert_eq!(
        hops.iter().map(|h| h.evidence).collect::<Vec<_>>(),
        [true, false, true, false, false]
    );
    assert_eq!(
        hops.iter().map(|h| h.cost.unwrap()).sum::<u64>(),
        report.job_bill.known.nanos()
    );
    for (i, request) in h.script.requests().iter().enumerate() {
        let body = String::from_utf8_lossy(&request.body);
        assert!(!body.contains("intact-after-five"));
        assert_eq!(body.contains("Source reference"), hops[i].evidence);
        assert_eq!(body.contains(r#"\"no_edit\":null"#), i == 3);
    }
    let job = jobs
        .create(
            &scope(),
            &key("cap"),
            h.request(&["prose_3"], 1, Some("0.030")),
        )
        .await
        .unwrap();
    jobs.run_job(job.job_id.clone()).await.unwrap();
    let status = jobs.status(&project(), job.job_id).await.unwrap();
    assert_eq!(h.script.sends(), 6, "{:?}", status.job.cells);
    assert_eq!(
        status.job.cells[0].reason.as_deref(),
        Some("budget_exceeded")
    );
}
