//! D06: one report, printed by `zipthink report` and served over HTTP.

use std::{
    fs,
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
    sync::Arc,
};

use serde_json::{Value, json};
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{
    Clock, InstallationConfig, ProjectId,
    config::{EXAMPLE_CONFIG, Endpoint},
    policy::Alias,
};
use zipthink_eval::{
    freeze,
    jobs::{JobQueue, Jobs, JobsParts, PaidDeps, SuiteSource, Variants},
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::Transport;
use zipthink_runtime::Coordinator;
use zipthink_server::{Authenticator, Gateway, Shutdown, bind, reports_routes};
use zipthink_store::SqliteStore;
use zipthink_test_support::{FakeClock, LoopbackClient};

const PRICES: &str = include_str!("../../../config/prices/synthetic.json");

/// The first two cases of the core suite, as a suite named `core`.
fn suite(directory: &Path) -> String {
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/suites/core");
    let manifest = fs::read(core.join("manifest.json")).unwrap();
    let mut manifest: Value = serde_json::from_slice(&manifest).unwrap();
    let listed = manifest["cases"].as_array_mut().unwrap();
    listed.truncate(2);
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
    freeze(directory).unwrap().digest().to_owned()
}

fn zipthink(config: &Path, args: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zipthink"))
        .env_clear()
        .args(args.split_whitespace())
        .arg("--config")
        .arg(config)
        .output()
        .unwrap()
}

/// `GET /zipthink/v1/reports/{job}` as a browser signed in to `project`.
async fn over_http(jobs: Arc<Jobs>, project: &str, job: &str) -> (u16, Value) {
    let project = ProjectId::new(project).unwrap();
    let auth = Arc::new(Authenticator::new(project, Arc::new(FakeClock::new())));
    let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.addr().to_string();
    let origin = format!("http://{addr}");
    let gateway = Gateway::new(auth.clone()).control_routes(reports_routes(jobs));
    tokio::spawn(gateway.serve(listener, Shutdown::new()));
    let code = json!({ "code": auth.issue_code().unwrap().expose() }).to_string();
    let headers = [("origin", origin.as_str())];
    let path = "/zipthink/v1/session";
    let mut client = LoopbackClient::send_with(&addr, "POST", path, &headers, code.as_bytes())
        .await
        .unwrap();
    while client.chunk().await.unwrap().is_some() {}
    let cookie = client.header("set-cookie").unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let path = format!("/zipthink/v1/reports/{job}");
    let headers = [("cookie", cookie.as_str())];
    let mut client = LoopbackClient::send_with(&addr, "GET", &path, &headers, b"")
        .await
        .unwrap();
    let mut bytes = Vec::new();
    while let Some(chunk) = client.chunk().await.unwrap() {
        bytes.extend_from_slice(&chunk);
    }
    (client.status(), serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn test_d06_3() {
    // The first call fails after the provider counted its tokens; the other
    // three are answered. No answer says anything about its cache.
    let answered = json!({"type": "message", "role": "assistant", "model": "mock-small",
        "content": [], "stop_reason": "end_turn",
        "usage": {"input_tokens": 10, "output_tokens": 5}})
    .to_string();
    let failed = json!({"type": "error", "error": {"type": "api_error"},
        "usage": {"input_tokens": 1000, "output_tokens": 1000}})
    .to_string();
    let steps: Vec<Value> = (0..4)
        .map(|i| {
            let (status, text) = if i == 0 {
                (502, &failed)
            } else {
                (200, &answered)
            };
            json!({"id": format!("s{i}"), "method": "POST", "path": "/v1/messages",
                "response": {"status": status, "chunks": [{"text": text}]}})
        })
        .collect();
    let scenario = json!({"version": 1, "name": "d06", "steps": steps});
    let scenario: Scenario = serde_json::from_value(scenario).unwrap();
    let script = Script::new(scenario).unwrap();
    let address = SocketAddr::from(([127, 0, 0, 1], 0));
    let server = MockServer::bind(script, Arc::new(FakeClock::new()), address)
        .await
        .unwrap();

    let root = tempfile::tempdir().unwrap();
    let digest = suite(&root.path().join("suite"));
    let url = format!("http://{}", server.addr());
    let base = format!("provider: mock\n    base_url: \"{url}\"\n");
    let evaluation = format!(
        "evaluation:\n  main_model: mock-small\n  suites:\n    - {{path: suite, digest: \
         \"{digest}\"}}\npolicy:\n"
    );
    let yaml = EXAMPLE_CONFIG
        .replacen("provider: mock\n", &base, 1)
        .replacen("project_limit_usd: \"0.00\"", "project_limit_usd: \"1\"", 1)
        .replacen("max_spend_usd: \"0.00\"", "max_spend_usd: \"1\"", 1)
        .replacen("\npolicy:\n", &format!("\n{evaluation}"), 1);
    let config_path = root.path().join("config.yaml");
    fs::write(&config_path, &yaml).unwrap();
    fs::set_permissions(&config_path, fs::Permissions::from_mode(0o600)).unwrap();

    let sheet: Value = serde_json::from_str(PRICES).unwrap();
    let revision = sheet["version"].as_str().unwrap();
    let (job, printed) = tokio::task::block_in_place(|| {
        let run = format!(
            "compare --suite core --policies direct,brevity --metered --max-spend 1 \
             --price-revision {revision}"
        );
        let run = zipthink(&config_path, &run);
        let text = String::from_utf8(run.stdout).unwrap();
        let job = text.lines().find_map(|line| line.strip_prefix("job job_"));
        let job = format!("job_{}", job.expect(&text));
        let report = format!("report {job} --group-by workload --json");
        let report = zipthink(&config_path, &report);
        assert_eq!(report.status.code(), Some(0), "{report:?}");
        (
            job,
            serde_json::from_slice::<Value>(&report.stdout).unwrap(),
        )
    });

    // The same records, opened as `serve` opens them.
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let data = root.path().join("data");
    let store = Arc::new(SqliteStore::open(&data, clock.clone()).await.unwrap());
    let ledger = Ledger::open(store.clone(), clock.clone()).await.unwrap();
    let mut connection = config.connection("mock").unwrap().clone();
    connection.base_url = Endpoint::parse(&url);
    let paid = PaidDeps {
        coordinator: Coordinator::new(clock.clone(), Some(ledger.clone())),
        ledger,
        runs: store.clone(),
        transport: Transport::new(&connection, Arc::new(|_| None)).unwrap(),
        prices: RateSheet::parse(PRICES).unwrap(),
        price_connection: "mock".into(),
        connection: Alias::new("mock").unwrap(),
        policy: Arc::new(config.effective_policy().policy().clone()),
    };
    let jobs = Arc::new(Jobs::new(JobsParts {
        project: config.project.clone(),
        queue: JobQueue::durable(store, clock.clone()),
        suites: vec![SuiteSource {
            directory: root.path().join("suite"),
            digest,
        }],
        variants: Variants::builtin(),
        paid: Some(paid),
        clock,
    }));

    let (status, served) = over_http(jobs.clone(), config.project.as_str(), &job).await;
    assert_eq!((status, &served), (200, &printed));
    assert_eq!(over_http(jobs, "prj_other", &job).await.0, 404);

    let trials = printed["trials"].as_array().unwrap();
    let failed: Vec<&Value> = trials.iter().filter(|t| t["state"] == "failed").collect();
    assert_eq!(failed.len(), 1, "{printed}");
    let spent = failed[0]["spend"]["known"].as_u64().unwrap();
    let all: u64 = trials
        .iter()
        .map(|t| t["spend"]["known"].as_u64().unwrap())
        .sum();
    assert!(
        spent > 0 && printed["policy_spend"]["known"] == all,
        "{printed}"
    );
    // No answer reported its cache.
    let groups = printed["groups"].as_array().unwrap();
    assert!(groups.iter().all(|g| g["cache_stratum"] == "unknown"));
    for group in groups {
        assert_eq!(group["savings_percent"]["value"], Value::Null);
        assert_eq!(group["promotion"]["eligible"], false);
    }
    let unmatched = groups.iter().filter(|g| g["unmatched_pairs"] == 1);
    assert_eq!(unmatched.count(), 1, "{printed}");
    assert_eq!(printed["label"], "measures no savings");

    let schema = include_str!("../../../contracts/v1/report.schema.json");
    let schema = jsonschema::validator_for(&serde_json::from_str(schema).unwrap()).unwrap();
    let example = include_str!("../../../contracts/v1/examples/report.json");
    let example: Value = serde_json::from_str(example).unwrap();
    for document in [&printed, &example] {
        let errors: Vec<String> = schema
            .iter_errors(document)
            .map(|e| e.to_string())
            .collect();
        assert!(errors.is_empty(), "{errors:?}");
    }
}
