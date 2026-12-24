//! The trace and task views over the control API.

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use serde_json::{Value, json};
use zipthink_accounting::{Evidence, Ledger, Receipt, Reservation, Reserve, Settlement};
use zipthink_core::{
    Admission, AttemptId, DeliveryState, EndpointId, Event, EventKind, Fingerprint, Limit,
    LimitScope, NativeEnvelope, PartialPolicy, PrincipalId, ProjectId, Protocol, RunId, RunStore,
    Scope, SessionId, Stage, Store, TaskId, TraceId, compile_policy, policy::Usd,
    run::CONTRACT_VERSION, run::Operation,
};
use zipthink_server::{Authenticator, Gateway, Shutdown, bind, trace_routes};
use zipthink_store::{CaptureSettings, ContentStage, ContentStore, Persistence, SqliteStore};
use zipthink_test_support::{FakeClock, LoopbackClient, within};

fn project(name: &str) -> ProjectId {
    ProjectId::new(name).unwrap()
}

fn usd(nanos: u64) -> Usd {
    Usd::from_nanos(nanos).unwrap()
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
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let cookie = client.header("set-cookie").map(str::to_owned);
        (client.status(), cookie, body)
    })
    .await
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
        let (_, cookie, session) =
            send(&addr, "POST", "/zipthink/v1/session", &headers, &code).await;
        Self {
            cookie: cookie.unwrap().split(';').next().unwrap().into(),
            csrf: session["csrf_token"].as_str().unwrap().into(),
            addr,
            origin,
        }
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        let path = format!("/zipthink/v1{path}");
        let headers = [("cookie", self.cookie.as_str())];
        let (status, _, body) = send(&self.addr, "GET", &path, &headers, "").await;
        (status, body)
    }

    async fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        let path = format!("/zipthink/v1{path}");
        let headers = [
            ("cookie", self.cookie.as_str()),
            ("origin", self.origin.as_str()),
            ("x-zipthink-csrf", self.csrf.as_str()),
        ];
        let body = body.to_string();
        let (status, _, body) = send(&self.addr, "POST", &path, &headers, &body).await;
        (status, body)
    }
}

/// Admits run `run_{n}` with trace `trc_{n}` in task `task_{n}`.
async fn admit(store: &SqliteStore, name: &str, n: u32, session: &str) -> (RunId, TaskId) {
    let run = RunId::new(format!("run_{n}")).unwrap();
    let task = TaskId::new(format!("task_{n}")).unwrap();
    store
        .admit(Admission {
            project_id: project(name),
            principal_id: PrincipalId::new("caller").unwrap(),
            session_id: Some(SessionId::new(session).unwrap()),
            task_id: task.clone(),
            resumes_task: false,
            run_id: run.clone(),
            trace_id: TraceId::new(format!("trc_{n}")).unwrap(),
            endpoint: EndpointId::new("v1.messages").unwrap(),
            key: None,
            fingerprint: Fingerprint::of(&[]),
        })
        .await
        .unwrap();
    (run, task)
}

#[tokio::test]
async fn test_c05_1() {
    let clock = FakeClock::new();
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let store = SqliteStore::open(&data, Arc::new(clock.clone())).await;
    let store = Arc::new(store.unwrap());
    let ledger = Ledger::open(store.clone(), Arc::new(clock.clone()))
        .await
        .unwrap();
    let name = project("prj_a");
    let (run, task) = admit(&store, "prj_a", 1, "ses_1").await;
    ledger
        .set_limit(name.clone(), LimitScope::Project, Limit::Cap(usd(100)))
        .await
        .unwrap();

    let attempt = |id: &str| AttemptId::new(id).unwrap();
    for id in ["attempt_1", "attempt_2"] {
        ledger
            .reserve(Reserve {
                project: name.clone(),
                run: run.clone(),
                job: None,
                attempt: attempt(id),
                run_limit: Limit::Cap(usd(100)),
                bound: Ok(Reservation {
                    amount: usd(10),
                    currency: "USD".into(),
                    rate_version: "synthetic".into(),
                }),
            })
            .await
            .unwrap();
        ledger
            .mark_dispatch(name.clone(), attempt(id))
            .await
            .unwrap();
        if id == "attempt_1" {
            let receipt = || {
                Evidence::Receipt(Receipt {
                    source_id: "receipt_1".into(),
                    currency: "USD".into(),
                    amount: usd(3),
                })
            };
            let settle = || ledger.settle(name.clone(), attempt(id), receipt());
            assert_eq!(settle().await.unwrap(), Settlement::Charged);
            assert_eq!(settle().await.unwrap(), Settlement::Duplicate);
        } else {
            ledger
                .mark_unresolved(name.clone(), attempt(id))
                .await
                .unwrap();
        }
    }
    for (id, kind, delivery) in [
        ("attempt_1", EventKind::Failed, DeliveryState::Incomplete),
        ("attempt_2", EventKind::Delivered, DeliveryState::Completed),
    ] {
        store
            .append(Event {
                version: CONTRACT_VERSION.into(),
                project_id: name.clone(),
                task_id: task.clone(),
                run_id: run.clone(),
                trace_id: TraceId::new("trc_1").unwrap(),
                attempt_id: Some(attempt(id)),
                at_unix_ms: 40,
                stage: Stage::Delivery,
                kind,
                reason_code: None,
                delivery: Some(delivery),
                usage: None,
            })
            .await
            .unwrap();
    }

    let routes = trace_routes(Some(store), Arc::new(clock.clone())).unwrap();
    let browser = Browser::sign_in("prj_a", &clock, routes).await;
    let (status, trace) = browser.get("/traces/trc_1").await;
    assert_eq!(status, 200, "{trace}");
    assert_eq!(trace["attempts"].as_array().unwrap().len(), 2);
    assert_eq!(trace["cost"]["known_nanousd"], 3);
    assert_eq!(trace["cost"]["unresolved_attempts"], 1);
    assert_eq!(trace["cost"]["unresolved_bound_nanousd"], 10);
    assert_eq!(trace["attempts"][1]["cost"]["amount_nanousd"], Value::Null);
    assert_eq!(trace["transport"]["delivery"], "completed");
    assert_eq!(trace["success"], "unknown");
    assert_eq!(
        browser.get("/tasks").await.1["items"][0]["success"],
        "unknown"
    );
}

#[tokio::test]
async fn test_c05_2() {
    const PROMPT: &str = "private-prompt-marker";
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
    let Ok(Persistence::Capture(store, content)) = zipthink_store::resolve(
        policy.policy(),
        &root.path().join("data"),
        Some(settings),
        Arc::new(clock.clone()),
    )
    .await
    else {
        panic!("expected capture")
    };
    // Equal timestamps throughout.
    admit(&store, "prj_a", 1, "ses_1").await;
    admit(&store, "prj_a", 2, "ses_1").await;
    admit(&store, "prj_a", 3, "ses_2").await;
    admit(&store, "prj_b", 4, "ses_3").await;
    keep(&content, policy.policy(), "run_1", PROMPT).await;

    let routes = trace_routes(Some(store.clone()), Arc::new(clock.clone())).unwrap();
    let a = Browser::sign_in("prj_a", &clock, routes.clone()).await;
    // The same signing key, so only the cursor's binding can refuse it.
    let b = Browser::sign_in("prj_b", &clock, routes).await;

    let (status, first) = a.get("/traces?limit=2").await;
    assert_eq!(status, 200, "{first}");
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();
    let (_, second) = a.get(&format!("/traces?limit=1&cursor={cursor}")).await;
    assert_eq!(second["next_cursor"], Value::Null);
    let ids: Vec<_> = [&first, &second]
        .iter()
        .flat_map(|page| page["items"].as_array().unwrap())
        .map(|item| item["run_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["run_3", "run_2", "run_1"]);
    let after = format!("cursor={cursor}");
    for other in [
        a.get(&format!("/traces?session=ses_1&{after}")).await,
        a.get(&format!("/tasks?{after}")).await,
        b.get(&format!("/traces?{after}")).await,
        a.get("/traces?cursor=zz.zz").await,
    ] {
        assert_eq!(other.0, 400, "{}", other.1);
    }
    let sessions = a.get("/sessions").await.1;
    assert_eq!(sessions["items"].as_array().unwrap().len(), 2);

    // Another project's ID answers as a missing one does.
    let outcome = json!({
        "kind": "caller", "result": "succeeded", "source": "ci",
        "evidence": "build_1", "idempotency_key": "key_1",
    });
    let refusal = |(status, mut body): (u16, Value)| {
        body["error"].as_object_mut().unwrap().remove("trace_id");
        (status, body)
    };
    let foreign = refusal(a.get("/traces/trc_4").await);
    assert_eq!(foreign.0, 404);
    assert_eq!(foreign, refusal(a.get("/traces/trc_none").await));
    let foreign = refusal(a.post("/tasks/task_4/outcomes", &outcome).await);
    assert_eq!(foreign.0, 404);
    let missing = a.post("/tasks/task_none/outcomes", &outcome).await;
    assert_eq!(foreign, refusal(missing));
    // A write needs the CSRF token.
    let path = "/zipthink/v1/tasks/task_1/outcomes";
    let forged = [("cookie", a.cookie.as_str()), ("origin", a.origin.as_str())];
    let forged = send(&a.addr, "POST", path, &forged, &outcome.to_string()).await;
    assert!(matches!(forged.0, 401 | 403), "{}", forged.2);
    assert_eq!(b.get("/traces/trc_4").await.1["success"], "unknown");

    // Capture state outlives the content, which no view carries.
    let (_, held) = a.get("/traces/trc_1").await;
    assert_eq!(held["capture"]["request"], "captured");
    assert_eq!(held["capture"]["response"], "not_captured");
    assert!(!format!("{first}{second}{sessions}{held}").contains(PROMPT));
    clock.advance_to(100);
    for _ in 0..2 {
        let (_, gone) = a.get("/traces/trc_1").await;
        assert_eq!(gone["capture"]["request"], "expired");
        content.cleanup(100).await.unwrap();
    }

    let routes = trace_routes(None, Arc::new(clock.clone())).unwrap();
    let off = Browser::sign_in("prj_a", &clock, routes).await;
    let (status, body) = off.get("/traces").await;
    assert_eq!(status, 422);
    assert_eq!(body["error"]["fields"][0]["field"], "storage");
}

async fn keep(content: &ContentStore, policy: &zipthink_core::PolicyV1, run: &str, text: &str) {
    let owner = Scope {
        principal: PrincipalId::new("caller").unwrap(),
        project: project("prj_a"),
        operations: BTreeSet::from([Operation::ReadContent]),
    };
    let body = json!({ "content": text }).to_string();
    let body = NativeEnvelope::opaque(Protocol::AnthropicMessages, body.into_bytes());
    let run = RunId::new(run).unwrap();
    content
        .put(&owner, policy, &run, ContentStage::Request, 0, &body)
        .await
        .unwrap();
}
