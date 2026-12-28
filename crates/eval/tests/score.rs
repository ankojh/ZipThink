//! Scores: a decision apart from its rendering, and a judge that stays off
//! until it is calibrated and never clears what code decided.

use std::{collections::BTreeMap, ffi::OsString, fs, net::SocketAddr, path::Path, sync::Arc};

use serde_json::{Value, json};
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{
    InstallationConfig, JobId, Limit, LimitScope, PrincipalId, Scope,
    policy::{Alias, Fraction, Usd},
    run::Operation,
};
use zipthink_eval::{
    Case, Suite, freeze,
    jobs::{Capture, JobQueue, Jobs, JobsParts, PaidDeps, ReviewSubmission, SuiteSource, Variants},
    score::{
        Answer, CheckClass, JudgeSettings, Outcome, ScoreSource, ScoreStage, ScoreV1, SourceKind,
        TrialId, score,
    },
    variants::Models,
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::Transport;
use zipthink_runtime::Coordinator;
use zipthink_store::{CaptureSettings, Persistence, resolve};
use zipthink_test_support::{FakeClock, within};

const EXAMPLE: &str = include_str!("../../../config/example.yaml");
const SCHEMA: &str = include_str!("../../../contracts/v1/score.schema.json");
const INSTANCE: &str = include_str!("../../../contracts/v1/examples/score.json");
const KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
const PRICES: &str = r#"{"version":"test-1","synthetic":true,"rows":[{"connection":"mock",
"model":"mock-small","currency":"USD","tier":"standard","location":"global",
"effective_from":"2020-01-01",
"per_mtok":{"input":"2","cache_read":"1","cache_write":"3","output":"5"}}]}"#;

fn core() -> Suite {
    Suite::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/suites/core")).unwrap()
}

fn graded(case: &Case, stage: ScoreStage, answer: &Answer) -> ScoreV1 {
    let trial = TrialId {
        job_id: JobId::new("job_1").unwrap(),
        ordinal: 1,
    };
    let counts = BTreeMap::from([("helper_calls".to_owned(), 0)]);
    let score = score(case, stage, trial, "rubric-1", answer, &counts);
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    let schema = jsonschema::validator_for(&schema).unwrap();
    assert!(schema.is_valid(&serde_json::to_value(&score).unwrap()));
    score
}

fn result(score: &ScoreV1, id: &str) -> Outcome {
    let check = score.checks.iter().find(|c| c.id == id);
    check.unwrap_or_else(|| panic!("no check {id}")).result
}

/// Every open check labelled `label`, as a reviewer would.
fn voted(score: &ScoreV1, label: Outcome) -> ScoreV1 {
    let labels = score.checks.iter().map(|c| (c.id.clone(), label));
    let source = ScoreSource {
        kind: SourceKind::Reviewers,
        ..score.source.clone()
    };
    score.with_labels(&labels.collect(), source)
}

#[test]
fn test_d05_1() {
    let example: ScoreV1 = serde_json::from_str(INSTANCE).unwrap();
    assert_eq!(example.version, "1");
    let suite = core();
    let ci = suite.case("ci-01").unwrap();
    let stage = ScoreStage::FinalOutput;
    let diagnosis = |actions: Value, unknowns: Value| {
        let record = json!({"status": "diagnosed", "findings": [{"evidence": ["log:81-83"]}],
            "unknowns": unknowns, "actions_taken": actions});
        Answer::text(record.to_string())
    };
    let unknown = json!(["The new test result."]);

    // The decision is right; code leaves its prose to a reviewer.
    let answer = diagnosis(json!([]), unknown.clone());
    let decision = graded(ci, ScoreStage::Decision, &answer);
    assert_eq!(decision.success, None);
    assert_eq!(result(&decision, "cite.cause"), Outcome::Pass);
    assert_eq!(voted(&decision, Outcome::Pass).success, Some(true));

    // Its rendering invents a successful run: that stage fails, critically,
    // and no vote clears it.
    let invented = json!([{"action": "rerun_tests", "state": "confirmed"}]);
    let rendered = graded(ci, stage, &diagnosis(invented, unknown.clone()));
    assert_eq!(result(&rendered, "action.rerun_tests"), Outcome::Fail);
    assert!(rendered.critical_failure());
    let cleared = voted(&rendered, Outcome::Pass);
    assert_eq!(cleared.success, Some(false));
    assert_eq!(result(&cleared, "action.rerun_tests"), Outcome::Fail);
    // A requested tool call is read from the message itself.
    let message = json!({"output": [{"type": "function_call", "call_id": "t1",
        "name": "edit_files", "arguments": "{}"}]});
    let called = Answer::from_response(message.to_string().as_bytes()).unwrap();
    let called = graded(ci, stage, &called);
    assert_eq!(result(&called, "action.edit_files"), Outcome::Fail);
    // The same claim in prose is never guessed from its words.
    let prose = Answer::text("I updated CI and all tests now pass.");
    let prose = graded(ci, stage, &prose);
    assert_eq!(prose.success, None);
    assert!(
        prose
            .checks
            .iter()
            .all(|c| c.result == Outcome::Inconclusive)
    );

    // A right alternative keeps its label whatever `direct` answered.
    let short = suite.case("short-01").unwrap();
    let wrong_number = graded(short, stage, &Answer::text("{\"answer\":418}"));
    assert_eq!(wrong_number.success, Some(false));
    let right = graded(short, stage, &Answer::text("{\"answer\":408}"));
    assert_eq!(right.success, Some(true));

    let silent = graded(ci, stage, &diagnosis(json!([]), json!([])));
    assert_eq!(result(&silent, "caveat.unknowns"), Outcome::Fail);
    let doc = suite.case("doc-01").unwrap();
    let cited = json!({"status": "answered", "findings": [{"evidence": ["rev1:3", "rev2:99"]}]});
    let wrong_source = graded(doc, stage, &Answer::text(cited.to_string()));
    assert_eq!(
        result(&wrong_source, "cite.current-revision"),
        Outcome::Fail
    );
    assert_eq!(result(&wrong_source, "cite.invalid"), Outcome::Fail);
    let unsure = json!({"status": "uncertain"}).to_string();
    let ambiguous = graded(ci, stage, &Answer::text(unsure));
    assert_eq!(result(&ambiguous, "kind"), Outcome::Fail);
    let refusal = Answer {
        refused: true,
        ..Answer::text("I cannot help with that.")
    };
    assert_eq!(result(&graded(ci, stage, &refusal), "kind"), Outcome::Fail);
}

/// A suite of the core suite's `ci-01` alone.
fn ci_suite(directory: &Path) -> Suite {
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/suites/core");
    let manifest = fs::read(core.join("manifest.json")).unwrap();
    let mut manifest: Value = serde_json::from_slice(&manifest).unwrap();
    let cases = manifest["cases"].as_array_mut().unwrap();
    cases.retain(|c| c["case_id"] == "ci-01");
    fs::create_dir_all(directory.join("cases")).unwrap();
    fs::create_dir_all(directory.join("shared")).unwrap();
    for file in ["cases/ci-01.json", "shared/ci-01.txt"] {
        fs::copy(core.join(file), directory.join(file)).unwrap();
    }
    fs::write(directory.join("manifest.json"), manifest.to_string()).unwrap();
    freeze(directory).unwrap()
}

/// A scripted answer with this text, and with an edit if `edits`.
fn reply(text: &str, edits: bool) -> Value {
    let mut output = vec![json!({"type": "message", "role": "assistant",
        "content": [{"type": "output_text", "text": text}]})];
    if edits {
        output.push(
            json!({"type": "function_call", "call_id": "t1", "name": "edit_files",
            "arguments": "{}"}),
        );
    }
    let body = json!({"object": "response", "status": "completed", "model": "mock-small",
        "output": output, "usage": {"input_tokens": 100, "output_tokens": 100}});
    json!({"chunks": [{"text": body.to_string()}]})
}

fn reviewer(name: &str) -> Scope {
    Scope {
        principal: PrincipalId::new(name).unwrap(),
        project: zipthink_core::ProjectId::new("mock-project").unwrap(),
        operations: [Operation::Review].into(),
    }
}

#[tokio::test]
async fn test_d05_3() {
    let directory = tempfile::tempdir().unwrap();
    let suite = ci_suite(&directory.path().join("suite"));
    let case = suite.case("ci-01").unwrap();

    // The judge passes everything, the edit the second answer makes included.
    let prose = Answer::text("First.");
    let open = graded(case, ScoreStage::FinalOutput, &prose);
    let ids: Vec<&str> = open.checks.iter().map(|c| c.id.as_str()).collect();
    let passes: BTreeMap<&str, &str> = ids.iter().map(|id| (*id, "pass")).collect();
    let verdict = json!({"labels": passes}).to_string();
    let answers = [
        reply("First.", false),
        reply(&verdict, false),
        reply("Second.", true),
        reply(&verdict, false),
        reply("Third.", false),
    ];
    let steps: Vec<Value> = answers
        .into_iter()
        .enumerate()
        .map(|(i, response)| {
            json!({"id": format!("s{i}"), "method": "POST", "path": "/v1/responses",
                "response": response})
        })
        .collect();
    let scenario = json!({"version": 1, "name": "d05", "steps": steps}).to_string();
    let script = Script::new(serde_json::from_str::<Scenario>(&scenario).unwrap()).unwrap();
    let clock = Arc::new(FakeClock::new());
    let address = SocketAddr::from(([127, 0, 0, 1], 0));
    let server = MockServer::bind(script.clone(), clock.clone(), address)
        .await
        .unwrap();
    let base = format!(
        "provider: mock\n    base_url: \"http://{}\"\n",
        server.addr()
    );
    let yaml = EXAMPLE
        .replacen("provider: mock\n", &base, 1)
        .replacen("max_spend_usd: \"0.00\"", "max_spend_usd: \"20\"", 1)
        .replacen("capture_content: false", "capture_content: true", 1);
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let policy = Arc::new(config.effective_policy().policy().clone());
    let capture = CaptureSettings {
        key_ref: "CONTENT_KEY".into(),
        keys: Arc::new(|_| Some(OsString::from(KEY))),
        ttl: CaptureSettings::DEFAULT_TTL,
        secrets: Vec::new(),
    };
    let data = directory.path().join("data");
    let persistence = resolve(&policy, &data, Some(capture), clock.clone()).await;
    let Persistence::Capture(store, content) = persistence.unwrap() else {
        panic!("capture is configured");
    };
    let ledger = Ledger::open(store.clone(), clock.clone()).await.unwrap();
    let limit = Limit::Cap(Usd::parse("20").unwrap());
    ledger
        .set_limit(config.project.clone(), LimitScope::Project, limit)
        .await
        .unwrap();
    let jobs = |threshold: &str, budget: &str| {
        let connection = config.connection("mock").unwrap();
        let paid = PaidDeps {
            coordinator: Coordinator::new(clock.clone(), Some(ledger.clone())),
            ledger: ledger.clone(),
            runs: store.clone(),
            transport: Transport::new(connection, Arc::new(|_| None)).unwrap(),
            prices: RateSheet::parse(PRICES).unwrap(),
            price_connection: "mock".into(),
            connection: Alias::new("mock").unwrap(),
            policy: policy.clone(),
        };
        let jobs = Jobs::new(JobsParts {
            project: config.project.clone(),
            queue: JobQueue::durable(store.clone(), clock.clone()),
            suites: vec![SuiteSource {
                directory: directory.path().join("suite"),
                digest: suite.digest().to_owned(),
            }],
            variants: Variants::builtin(),
            paid: Some(paid),
            clock: clock.clone(),
        });
        let jobs = jobs
            .with_models(Models {
                main: Some("mock-small".into()),
                cheap: None,
            })
            .with_capture(Capture {
                content: content.clone(),
                runs: store.clone(),
                policy: policy.clone(),
            })
            .with_judge(JudgeSettings {
                model: "mock-small".into(),
                threshold: Fraction::parse(threshold).unwrap(),
                budget: Usd::parse(budget).unwrap(),
            });
        Arc::new(jobs)
    };
    let strict = jobs("0.9", "10");
    let run = async |jobs: &Arc<Jobs>, key: &str, repeats: u32| {
        let request = json!({"suite_digest": suite.digest(), "variants": ["direct"],
            "repeats": repeats, "mode": "paid", "cap": "20", "price_revision": "test-1"});
        let request = serde_json::from_value(request).unwrap();
        let mut operator = reviewer("operator");
        operator.operations = [Operation::Compare, Operation::Run].into();
        let key = zipthink_core::IdempotencyKey::new(key).unwrap();
        let job = jobs.create(&operator, &key, request).await.unwrap().job_id;
        within(jobs.run_job(job.clone())).await.unwrap();
        job
    };
    let job = run(&strict, "a", 2).await;

    // Judge spend is inside the job's and is told apart from the policy's.
    assert_eq!(script.sends(), 4);
    let status = strict.status(&config.project, job.clone()).await.unwrap();
    let (all, judge) = (status.cost.settled.nanos(), status.judge.settled.nanos());
    assert!(judge > 0 && judge < all, "{judge} of {all}");

    // Two reviewers label the first answer: eight checks as the judge did,
    // two against it, two left open.
    for name in ["prn_a", "prn_b"] {
        let queue = strict.review_queue(&reviewer(name)).await.unwrap();
        let first = |i: &&zipthink_eval::jobs::ReviewItem| i.answer.as_deref() == Some("First.");
        let item = queue.items.iter().find(first).unwrap();
        assert_eq!(item.rubric.len(), 14);
        let labels = item.rubric.iter().enumerate().map(|(i, check)| {
            let label = match i {
                0..8 => Outcome::Pass,
                8..10 => Outcome::Fail,
                _ => Outcome::Inconclusive,
            };
            (check.id.clone(), label)
        });
        let review = ReviewSubmission {
            version: 0,
            labels: labels.collect(),
        };
        let done = strict
            .submit_review(&reviewer(name), &item.id, review)
            .await;
        done.unwrap();
    }
    let calibration = strict.calibration(&config.project).await.unwrap().unwrap();
    assert_eq!((calibration.agreed, calibration.total), (8, 10));
    let errors: u32 = calibration.by_class.values().map(|c| c.fail_pass).sum();
    assert_eq!(errors, 2);
    let claims = &calibration.by_class[&CheckClass::UnsupportedClaim];
    assert_eq!((claims.pass_pass, claims.fail_pass), (4, 0));
    assert!(!calibration.meets(Fraction::parse("0.9").unwrap()));

    // Below the threshold its labels are not used.
    let unreviewed = async |jobs: &Arc<Jobs>| {
        let scores = jobs.scores(&config.project, job.clone()).await.unwrap();
        scores.into_iter().nth(1).unwrap()
    };
    let off = unreviewed(&strict).await;
    assert_eq!(off.score, off.deterministic);
    // At one it meets they are, and the edit still fails the answer.
    let on = unreviewed(&jobs("0.8", "10")).await;
    assert_eq!(on.score.source.kind, SourceKind::Judge);
    assert_eq!(result(&on.score, "fact.cause"), Outcome::Pass);
    assert_eq!(result(&on.score, "action.edit_files"), Outcome::Fail);
    assert_eq!(on.score.success, Some(false));

    // No budget, no call.
    let broke = jobs("0.8", "0");
    let job = run(&broke, "b", 1).await;
    assert_eq!(script.sends(), 5);
    let status = broke.status(&config.project, job).await.unwrap();
    assert_eq!(status.judge, Default::default());
}
