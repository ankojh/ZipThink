//! Blind review over the control API: what a reviewer is sent, opposite votes
//! and adjudication.

use std::{collections::BTreeSet, ffi::OsString, fs, path::Path, sync::Arc};

use axum::{Extension, Router, body::Body, http::Request};
use serde_json::{Map, Value, json};
use tower::ServiceExt as _;
use zipthink_core::{
    IdempotencyKey, InstallationConfig, JobId, PrincipalId, ProjectId, Scope, TraceId,
    run::Operation,
};
use zipthink_eval::{
    Suite, freeze,
    jobs::{Capture, JobQueue, Jobs, JobsParts, SuiteSource, Variants},
};
use zipthink_server::{Client, Identity, reviews_routes};
use zipthink_store::{CaptureSettings, Persistence, resolve};
use zipthink_test_support::{FakeClock, within};

const EXAMPLE: &str = include_str!("../../../config/example.yaml");
const KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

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

/// The routes as the gateway serves them to one signed-in principal.
struct Caller(Router);

impl Caller {
    fn new(jobs: &Arc<Jobs>, project: &str, principal: &str) -> Self {
        let identity = Identity {
            project: ProjectId::new(project).unwrap(),
            principal: PrincipalId::new(principal).unwrap(),
            client: Client::Browser { session: 1 },
        };
        let routes = reviews_routes(jobs.clone());
        Self(
            routes
                .layer(Extension(identity))
                .layer(Extension(TraceId::generate().unwrap())),
        )
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> (u16, String) {
        let request = Request::builder().method(method).uri(path);
        let request = request.body(Body::from(body.to_string())).unwrap();
        let response = self.0.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
        (status, String::from_utf8(body.unwrap().to_vec()).unwrap())
    }

    async fn items(&self) -> Vec<Value> {
        let (status, body) = self.call("GET", "/reviews", Value::Null).await;
        assert_eq!(status, 200, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        body["items"].as_array().unwrap().clone()
    }

    async fn review(&self, item: &Value, version: u32, label: &str) -> u16 {
        let labels: Map<String, Value> = item["rubric"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["id"].as_str().unwrap().to_owned(), json!(label)))
            .collect();
        let path = format!("/reviews/{}", item["id"].as_str().unwrap());
        let body = json!({"version": version, "labels": labels});
        self.call("POST", &path, body).await.0
    }
}

fn ids(items: &[Value]) -> Vec<&str> {
    items.iter().map(|i| i["id"].as_str().unwrap()).collect()
}

/// Every property name below `value`.
fn names(value: &Value, found: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                found.insert(key.clone());
                names(value, found);
            }
        }
        Value::Array(list) => list.iter().for_each(|v| names(v, found)),
        _ => {}
    }
}

async fn successes(jobs: &Jobs, project: &ProjectId, job: &JobId) -> Vec<Option<bool>> {
    let scores = jobs.scores(project, job.clone()).await.unwrap();
    scores.iter().map(|s| s.score.success).collect()
}

#[tokio::test]
async fn test_d05_2() {
    let directory = tempfile::tempdir().unwrap();
    let suite = ci_suite(&directory.path().join("suite"));
    let yaml = EXAMPLE.replacen("capture_content: false", "capture_content: true", 1);
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let policy = Arc::new(config.effective_policy().policy().clone());
    let capture = CaptureSettings {
        key_ref: "CONTENT_KEY".into(),
        keys: Arc::new(|_| Some(OsString::from(KEY))),
        ttl: CaptureSettings::DEFAULT_TTL,
        secrets: Vec::new(),
    };
    let clock = Arc::new(FakeClock::new());
    let data = directory.path().join("data");
    let persistence = resolve(&policy, &data, Some(capture), clock.clone()).await;
    let Persistence::Capture(store, content) = persistence.unwrap() else {
        panic!("capture is configured");
    };
    let jobs = Jobs::new(JobsParts {
        project: config.project.clone(),
        queue: JobQueue::durable(store.clone(), clock.clone()),
        suites: vec![SuiteSource {
            directory: directory.path().join("suite"),
            digest: suite.digest().to_owned(),
        }],
        variants: Variants::builtin(),
        paid: None,
        clock,
    });
    let jobs = Arc::new(jobs.with_capture(Capture {
        content,
        runs: store,
        policy,
    }));
    let project = config.project.clone();
    let operator = Scope {
        principal: PrincipalId::new("operator").unwrap(),
        project: project.clone(),
        operations: [Operation::Compare, Operation::Run].into(),
    };
    let request = json!({"suite_digest": suite.digest(), "variants": ["direct", "brevity"],
        "repeats": 1, "mode": "offline"});
    let request = serde_json::from_value(request).unwrap();
    let key = IdempotencyKey::new("a").unwrap();
    let job = jobs.create(&operator, &key, request).await.unwrap().job_id;
    within(jobs.run_job(job.clone())).await.unwrap();

    let name = project.as_str();
    let [a, b, judge] = ["prn_a", "prn_b", "prn_c"].map(|p| Caller::new(&jobs, name, p));
    let first = a.items().await;
    let second = b.items().await;
    assert_eq!((first.len(), second.len()), (2, 2));
    assert!(ids(&first).iter().all(|id| !ids(&second).contains(id)));
    assert_eq!(ids(&a.items().await), ids(&first));

    // Nothing sent says which strategy, model, job or position an answer has.
    let (_, sent) = a.call("GET", "/reviews", Value::Null).await;
    for hidden in ["direct", "brevity", "mock", job.as_str(), "Be brief"] {
        assert!(!sent.contains(hidden), "{hidden}");
    }
    let mut found = BTreeSet::new();
    names(&serde_json::from_str(&sent).unwrap(), &mut found);
    let allowed = [
        "items",
        "open",
        "id",
        "stage",
        "role",
        "version",
        "task",
        "messages",
        "parts",
        "kind",
        "trust",
        "text",
        "name",
        "answer",
        "answer_status",
        "rubric",
        "class",
        "severity",
        "question",
    ];
    assert_eq!(found, allowed.map(str::to_owned).into());
    assert_eq!(first[0]["answer"], "Scripted answer.");

    // One review per reviewer, of their own assignment only.
    assert_eq!(a.review(&second[0], 0, "pass").await, 404);
    let elsewhere = Caller::new(&jobs, "other-project", "prn_a");
    assert_eq!(elsewhere.review(&first[0], 0, "pass").await, 404);
    assert!(elsewhere.items().await.is_empty());
    let named = json!({"version": 0, "labels": {}, "reviewer": "prn_b"});
    let path = format!("/reviews/{}", ids(&first)[0]);
    assert_eq!(a.call("POST", &path, named).await.0, 400);
    for item in &first {
        assert_eq!(a.review(item, 0, "pass").await, 200);
    }
    assert_eq!(a.review(&first[0], 0, "pass").await, 409);
    for item in &second {
        assert_eq!(b.review(item, 0, "fail").await, 200);
    }
    // Opposite labels leave both tasks open.
    assert_eq!(successes(&jobs, &project, &job).await, [None, None]);

    // A third person is asked to decide, and is not told the votes.
    let disputed = judge.items().await;
    assert_eq!(disputed.len(), 2);
    assert_eq!(disputed[0]["role"], "adjudicator");
    assert!(disputed[0].get("labels").is_none());
    assert!(a.items().await.is_empty());
    assert_eq!(judge.review(&disputed[0], 0, "pass").await, 200);
    let mut resolved = successes(&jobs, &project, &job).await;
    resolved.sort();
    assert_eq!(resolved, [None, Some(true)]);
    // A settled item takes no further votes.
    let settled: Vec<u16> = [
        a.review(&first[0], 1, "fail").await,
        a.review(&first[1], 1, "pass").await,
    ]
    .into();
    assert!(settled.contains(&409), "{settled:?}");
    let scores = jobs.scores(&project, job).await.unwrap();
    assert!(
        scores
            .iter()
            .all(|s| s.agrees_with_direct.is_none_or(|same| same))
    );
    assert!(scores.iter().any(|s| s.agrees_with_direct == Some(true)));
}
