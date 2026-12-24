//! Who can read captured content, and deleting it over HTTP.

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use serde_json::{Value, json};
use zipthink_core::{
    Admission, EndpointId, Fingerprint, NativeEnvelope, PartialPolicy, PrincipalId, ProjectId,
    Protocol, RunId, RunStore, Scope, TaskId, TraceId, compile_policy, run::Operation,
};
use zipthink_server::{Authenticator, Gateway, Shutdown, bind, content_routes};
use zipthink_store::{CaptureSettings, ContentRead, ContentStage, Persistence, resolve};
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const PROJECT_KEY: &str = "zt-test-project-key-0123456789";

fn scope(principal: &str, project: &str) -> Scope {
    Scope {
        principal: PrincipalId::new(principal).unwrap(),
        project: ProjectId::new(project).unwrap(),
        operations: BTreeSet::from([Operation::ReadContent, Operation::DeleteContent]),
    }
}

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
        let mut body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        // The one part that differs between two equal refusals.
        if let Some(error) = body.get_mut("error").and_then(Value::as_object_mut) {
            error.remove("trace_id");
        }
        let cookie = client.header("set-cookie").map(str::to_owned);
        (client.status(), cookie, body)
    })
    .await
}

#[tokio::test]
async fn test_c04_2() {
    let clock = FakeClock::new();
    let root = tempfile::tempdir().unwrap();
    let layer =
        PartialPolicy::from_yaml(b"version: 1\nprivacy:\n  capture_content: true\n").unwrap();
    let none = PartialPolicy::default();
    let policy = compile_policy(&layer, &none, &none, &none).unwrap();
    let settings = CaptureSettings {
        key_ref: "CONTENT_KEY".into(),
        keys: Arc::new(|_| Some("7a".repeat(32).into())),
        ttl: Duration::from_millis(100),
        secrets: Vec::new(),
    };
    let Ok(Persistence::Capture(store, content)) = resolve(
        policy.policy(),
        &root.path().join("data"),
        Some(settings),
        Arc::new(clock.clone()),
    )
    .await
    else {
        panic!("expected capture")
    };
    let owner = scope("prn_local_client", "prj_test");
    let other = scope("prn_other", "prj_test");
    let run = RunId::new("run_1").unwrap();
    store
        .admit(Admission {
            project_id: owner.project.clone(),
            principal_id: owner.principal.clone(),
            session_id: None,
            task_id: TaskId::new("task_1").unwrap(),
            resumes_task: false,
            run_id: run.clone(),
            trace_id: TraceId::new("trc_1").unwrap(),
            endpoint: EndpointId::new("messages").unwrap(),
            key: None,
            fingerprint: Fingerprint::of(&[]),
        })
        .await
        .unwrap();
    let body = NativeEnvelope::opaque(Protocol::AnthropicMessages, &b"{\"content\":\"hi\"}"[..]);
    let stage = ContentStage::Request;
    content
        .put(&owner, policy.policy(), &run, stage, 0, &body)
        .await
        .unwrap();

    let read = async |scope: &Scope, run: &RunId| content.read_content(scope, run, stage).await;
    let missing = read(&owner, &RunId::new("run_2").unwrap()).await;
    assert_eq!(missing, ContentRead::Unavailable);
    assert_eq!(read(&other, &run).await, missing);
    let foreign = scope("prn_local_client", "prj_other");
    assert_eq!(read(&foreign, &run).await, missing);
    // A grant opens it, and never past the content's expiry.
    content
        .grant(
            &owner.project,
            &run,
            stage,
            0,
            &other.principal,
            u64::MAX / 2,
        )
        .await
        .unwrap();
    clock.advance_to(99);
    assert!(matches!(read(&owner, &run).await, ContentRead::Allowed(_)));
    assert!(matches!(read(&other, &run).await, ContentRead::Allowed(_)));
    // No cleanup has run.
    clock.advance_to(100);
    assert_eq!(read(&owner, &run).await, missing);
    assert_eq!(read(&other, &run).await, missing);
    content
        .put(&owner, policy.policy(), &run, stage, 1, &body)
        .await
        .unwrap();

    let project = ProjectId::new("prj_test").unwrap();
    let auth = Authenticator::new(project, Arc::new(clock.clone()));
    let auth = Arc::new(auth.with_project_key(PROJECT_KEY).unwrap());
    let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.addr().to_string();
    let origin = format!("http://{addr}");
    let gateway = Gateway::new(auth.clone()).control_routes(content_routes(content.clone()));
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
    let path = "/zipthink/v1/traces/trc_1/content";

    let key = [("x-api-key", PROJECT_KEY)];
    assert_eq!(send(&addr, "DELETE", path, &key, "").await.0, 401);
    let unknown = "/zipthink/v1/traces/trc_none/content";
    assert_eq!(send(&addr, "DELETE", unknown, &headers, "").await.0, 404);
    let trace = TraceId::new("trc_1").unwrap();
    let refused = content.delete_trace(&foreign, &trace);
    assert!(refused.await.is_err());
    assert!(matches!(read(&owner, &run).await, ContentRead::Allowed(_)));

    let first = send(&addr, "DELETE", path, &headers, "").await;
    assert_eq!(first.0, 200);
    assert_eq!(first.2["access"], "denied");
    assert_eq!(first.2["backups"], "not_purged");
    assert_eq!(read(&owner, &run).await, missing);
    assert_eq!(send(&addr, "DELETE", path, &headers, "").await.2, first.2);
    // Nothing can be captured for it afterwards.
    let late = content.put(&owner, policy.policy(), &run, stage, 2, &body);
    assert!(late.await.is_err());
}
