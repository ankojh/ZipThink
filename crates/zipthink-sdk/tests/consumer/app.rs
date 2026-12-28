//! An application that has only the packaged crates.

use std::sync::Arc;

use zipthink_fixtures::{MockProvider, Scenario, Script};
use zipthink_sdk::*;

/// Stands for a credential that reached the application's inputs.
const PLANTED: &str = "sk-planted-credential-4f9a";

const CONFIG: &str = r#"
version: 1
project: prj_app
selected: mock
connections:
  - {alias: mock, provider: mock, auth: {kind: none}, models: [mock-small]}
policy:
  version: 1
  mode: observe
  limits: {deadline_ms: 30000, max_spend_usd: "1"}
  privacy: {allowed_connections: [mock]}
"#;

const PRICES: &str = r#"{"version":"app-1","synthetic":true,"rows":[{"connection":"mock",
"model":"mock-small","currency":"USD","tier":"standard","location":"global",
"effective_from":"2020-01-01",
"per_mtok":{"input":"0","cache_read":"0","cache_write":"0","output":"0"}}]}"#;

const SCENARIO: &str = r#"{"version":1,"name":"app","steps":[{"id":"one","method":"POST",
"path":"/v1/responses","response":{"status":200,"chunks":[{"text":"{}"}]}}]}"#;

fn quiet(what: impl std::fmt::Debug) {
    assert!(!format!("{what:?}").contains(PLANTED));
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let scenario: Scenario = serde_json::from_str(SCENARIO).unwrap();
    let script = Script::new(scenario).unwrap();
    let provider = Arc::new(MockProvider::new(script.clone(), clock.clone()));
    let config = InstallationConfig::from_yaml(CONFIG.as_bytes()).unwrap();
    let project = ProjectId::new("prj_app").unwrap();
    let jobs = Jobs::new(JobsParts {
        project: project.clone(),
        queue: JobQueue::memory(clock.clone()).await.unwrap(),
        suites: vec![SuiteSource {
            directory: std::env::var_os("SUITE_DIR").unwrap().into(),
            digest: std::env::var("SUITE_DIGEST").unwrap(),
        }],
        variants: Variants::builtin(),
        paid: None,
        clock: clock.clone(),
    });
    let builder = ClientBuilder::new()
        .provider(config.connection("mock").unwrap().clone(), provider)
        .store(Arc::new(MemoryStore::new(clock.clone())))
        .clock(clock)
        .policy(config.effective_policy().clone())
        .prices(RateSheet::parse(PRICES).unwrap(), "mock")
        .comparisons(Arc::new(jobs));
    quiet(&builder);
    let client = builder.build().unwrap();
    quiet(&client);
    let app = Principal {
        principal: PrincipalId::new("prn_app").unwrap(),
        project,
        operations: [Operation::Run, Operation::ReadTraces, Operation::Compare].into(),
    };

    let body = format!(
        r#"{{"model":"mock-small","max_output_tokens":8,"store":false,"input":[{{"role":"user","content":"{PLANTED}"}}]}}"#
    );
    let input = || Input::responses(body.clone());
    quiet(input());
    let plan = client.preview(&app, input(), RunOptions::default()).unwrap();
    quiet(&plan);
    assert_eq!(script.sends(), 0);

    let wider = |layer: &str| RunOptions {
        policy: Some(PartialPolicy::from_json(layer.as_bytes()).unwrap()),
        ..RunOptions::default()
    };
    let layer = r#"{"version":1,"privacy":{"capture_content":true}}"#;
    let refused = client.run(&app, input(), wider(layer)).await.unwrap_err();
    assert_eq!(refused.safe().code, ErrorCode::MalformedRequest);
    quiet(&refused);
    assert_eq!(script.sends(), 0);

    let options = RunOptions {
        originals: vec![Original {
            allowed: SourceMapping {
                source: "note".into(),
                revision: 1,
                ranges: vec![ByteRange::new(0, PLANTED.len() as u64)],
            },
            text: PLANTED.into(),
        }],
        ..RunOptions::default()
    };
    quiet(&options);
    let mut answer = client.run(&app, input(), options).await.unwrap();
    quiet(&answer);
    quiet(answer.sources());
    answer.read_to_end(1024).await.unwrap();
    let seen = client.inspect(&app, answer.run().clone()).await.unwrap();
    quiet(&seen);

    let request = JobRequest {
        suite_digest: std::env::var("SUITE_DIGEST").unwrap(),
        variants: vec!["direct".into()],
        repeats: 1,
        seed: 0,
        cache: serde_json::from_str(r#"["cold"]"#).unwrap(),
        mode: JobMode::Offline,
        cap: None,
        price_revision: None,
        effort: None,
    };
    let key = IdempotencyKey::new("compare-1").unwrap();
    let created = client.compare(&app, &key, request).await.unwrap();
    let job = created.job_id;
    client.cancel(&app, Work::Comparison(job.clone())).await.unwrap();
    let status = client.comparison(&app, job).await.unwrap();
    assert_eq!(status.job.state, JobState::Cancelled);
    client.shutdown().await;
    println!("consumer ok");
}
