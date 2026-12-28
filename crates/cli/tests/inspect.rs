//! Task outcomes, and `zipthink inspect` beside a running gateway.

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command, sync::Arc};

use serde_json::{Value, json};
use zipthink_core::{
    Admission, EndpointId, Fingerprint, InstallationConfig, PrincipalId, RunId, RunStore, TaskId,
    TraceId, config,
};
use zipthink_server::{Authenticator, Gateway, Shutdown, SystemClock, bind, trace_routes};
use zipthink_store::SqliteStore;
use zipthink_test_support::{LoopbackClient, within};

async fn send(
    target: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, Option<String>, Value) {
    within(async {
        let mut client = LoopbackClient::send_with(target, method, path, headers, body.as_bytes())
            .await
            .unwrap();
        let mut bytes = Vec::new();
        while let Some(chunk) = client.chunk().await.unwrap() {
            bytes.extend(chunk);
        }
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let cookie = client.header("set-cookie").map(str::to_owned);
        (client.status(), cookie, body)
    })
    .await
}

fn inspect(config: &Path, args: &[&str]) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_zipthink"))
        .arg("inspect")
        .args(args)
        .arg("--config")
        .arg(config)
        .output()
        .unwrap();
    (
        output.status.code(),
        String::from_utf8(output.stdout).unwrap(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn test_c05_3() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.yaml");
    fs::write(&path, config::EXAMPLE_CONFIG).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let project = InstallationConfig::load(&path).unwrap().project;
    let clock = Arc::new(SystemClock::default());
    // Held open, as by a running gateway, with its writer lock.
    let store = SqliteStore::open(&root.path().join("data"), clock.clone()).await;
    let store = Arc::new(store.unwrap());
    let task = TaskId::new("task_1").unwrap();
    for (n, resumes_task) in [(1, false), (2, true)] {
        store
            .admit(Admission {
                project_id: project.clone(),
                principal_id: PrincipalId::new("caller").unwrap(),
                session_id: None,
                task_id: task.clone(),
                resumes_task,
                run_id: RunId::new(format!("run_{n}")).unwrap(),
                trace_id: TraceId::new(format!("trc_{n}")).unwrap(),
                endpoint: EndpointId::new("v1.responses").unwrap(),
                key: None,
                fingerprint: Fingerprint::of(&[]),
            })
            .await
            .unwrap();
    }

    let auth = Arc::new(Authenticator::new(project, clock.clone()));
    let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.addr().to_string();
    let origin = format!("http://{addr}");
    let routes = trace_routes(Some(store), clock).unwrap();
    let gateway = Gateway::new(auth.clone()).control_routes(routes);
    tokio::spawn(gateway.serve(listener, Shutdown::new()));
    let code = json!({ "code": auth.issue_code().unwrap().expose() }).to_string();
    let sign_in = [("origin", origin.as_str())];
    let (_, cookie, session) = send(&addr, "POST", "/zipthink/v1/session", &sign_in, &code).await;
    let cookie = cookie.unwrap();
    let headers = [
        ("cookie", cookie.split(';').next().unwrap()),
        ("origin", origin.as_str()),
        ("x-zipthink-csrf", session["csrf_token"].as_str().unwrap()),
    ];

    let outcomes = "/zipthink/v1/tasks/task_1/outcomes";
    let mut outcome = json!({
        "kind": "caller", "result": "succeeded", "source": "ci",
        "evidence": "build_1", "idempotency_key": "key_1",
    });
    let first = send(&addr, "POST", outcomes, &headers, &outcome.to_string()).await;
    assert_eq!(first.0, 200, "{}", first.2);
    let again = send(&addr, "POST", outcomes, &headers, &outcome.to_string()).await;
    assert_eq!((again.0, &again.2), (200, &first.2));
    outcome["result"] = "failed".into();
    let reused = send(&addr, "POST", outcomes, &headers, &outcome.to_string()).await;
    assert_eq!(reused.0, 409);

    let tasks = send(&addr, "GET", "/zipthink/v1/tasks", &headers, "")
        .await
        .2;
    let tasks = tasks["items"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["run_count"], 2);
    assert_eq!(tasks[0]["success"], "succeeded");
    assert_eq!(tasks[0]["caller_outcome"]["revision"], 1);

    let detail = send(&addr, "GET", "/zipthink/v1/traces/trc_2", &headers, "")
        .await
        .2;
    assert_eq!(detail["success"], "succeeded");
    let (status, printed) = inspect(&path, &["trc_2", "--json"]);
    assert_eq!(status, Some(0), "{printed}");
    assert_eq!(serde_json::from_str::<Value>(&printed).unwrap(), detail);
    let (status, printed) = inspect(&path, &["trc_2"]);
    assert_eq!(status, Some(0));
    assert!(printed.contains("success   succeeded"), "{printed}");
    assert_eq!(inspect(&path, &["trc_none", "--json"]).0, Some(1));

    // A correction is a new revision.
    outcome["idempotency_key"] = "key_2".into();
    let corrected = send(&addr, "POST", outcomes, &headers, &outcome.to_string()).await;
    assert_eq!(corrected.2["revision"], 2, "{}", corrected.2);
}
