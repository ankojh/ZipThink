//! Observed allowance windows over the control API.

use std::sync::Arc;

use serde_json::{Value, json};
use zipthink_accounting::{Evidence, Ledger, Receipt, Reservation, Reserve};
use zipthink_core::{
    Admission, AttemptId, DeliveryState, EndpointId, Event, EventKind, Fingerprint,
    InstallationConfig, Limit, LimitScope, PrincipalId, ProjectId, RunId, RunStore, SessionId,
    Stage, Store, TaskId, TraceId, policy::Usd, run::CONTRACT_VERSION,
};
use zipthink_server::{Authenticator, Gateway, Shutdown, allowance_routes, bind, trace_routes};
use zipthink_store::SqliteStore;
use zipthink_test_support::{FAKE_EPOCH_MS as T0, FakeClock, LoopbackClient, within};

const EXAMPLE: &str = include_str!("../../../config/example.yaml");
const SUBSCRIPTION: &str = include_str!("../../../fixtures/billing/subscription-window.json");
const LOCAL: &str = include_str!("../../../fixtures/billing/local-window.json");

fn project(name: &str) -> ProjectId {
    ProjectId::new(name).unwrap()
}

/// The example installation with a subscription and a local connection.
fn config() -> InstallationConfig {
    let added = "connections:
  - {alias: coding-plan, provider: external, accounting: subscription, auth: {kind: none}}
  - {alias: workstation, provider: runner, accounting: local, auth: {kind: none}}
";
    let yaml = EXAMPLE.replacen("connections:\n", added, 1);
    InstallationConfig::from_yaml(yaml.as_bytes()).unwrap()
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

async fn open(clock: &FakeClock) -> (tempfile::TempDir, Arc<SqliteStore>, axum::Router) {
    let root = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&root.path().join("data"), Arc::new(clock.clone())).await;
    let store = Arc::new(store.unwrap());
    let routes = allowance_routes(&config(), Some(store.clone()), Arc::new(clock.clone()));
    (root, store, routes.unwrap())
}

fn with(fixture: &str, changes: Value) -> Value {
    let mut body: Value = serde_json::from_str(fixture).unwrap();
    for (key, value) in changes.as_object().unwrap() {
        body[key] = value.clone();
    }
    body
}

/// Admits run `run_{n}` in task `task_{n}`.
async fn admit(store: &SqliteStore, n: u32) -> (RunId, TaskId) {
    let run = RunId::new(format!("run_{n}")).unwrap();
    let task = TaskId::new(format!("task_{n}")).unwrap();
    store
        .admit(Admission {
            project_id: project("mock-project"),
            principal_id: PrincipalId::new("caller").unwrap(),
            session_id: Some(SessionId::new("ses_1").unwrap()),
            task_id: task.clone(),
            resumes_task: false,
            run_id: run.clone(),
            trace_id: TraceId::new(format!("trc_{n}")).unwrap(),
            endpoint: EndpointId::new("v1.responses").unwrap(),
            key: None,
            fingerprint: Fingerprint::of(&[]),
        })
        .await
        .unwrap();
    (run, task)
}

#[tokio::test]
async fn test_c06_2() {
    let clock = FakeClock::new();
    let (_root, store, routes) = open(&clock).await;
    let own = Browser::sign_in("mock-project", &clock, routes.clone()).await;
    let other = Browser::sign_in("prj_b", &clock, routes).await;
    let post = async |changes: Value| own.post("/allowances", &with(SUBSCRIPTION, changes)).await;
    let first = json!({ "observed": 20 });

    assert_eq!(post(first.clone()).await.1["stored"], true);
    let before = own.get("/allowances").await.1;
    let repeat = post(first.clone()).await;
    assert_eq!((repeat.0, &repeat.1["stored"]), (200, &json!(false)));
    assert_eq!(own.get("/allowances").await.1, before);
    assert_eq!(post(json!({ "observed": 21 })).await.0, 409);

    // Revision 3 arrives before revision 2, which never becomes active.
    let third = post(json!({ "revision": 3, "observed": 18 })).await;
    assert_eq!(third.0, 200, "{}", third.1);
    let late = post(json!({ "revision": 2, "observed": 25 })).await;
    assert_eq!(late.1["active_revision"], 3);

    // Windows of one source and unit cannot overlap, also after a correction.
    let next = json!({
        "window_id": "week-2", "start_unix_ms": 1_000_000, "end_unix_ms": 2_000_000,
        "observed_at_unix_ms": 1_500_000,
    });
    assert_eq!(post(next).await.0, 200);
    let moved = json!({ "revision": 4, "end_unix_ms": 1_000_001 });
    assert_eq!(post(moved).await.0, 409);

    // Another project sees and changes nothing.
    let change = with(SUBSCRIPTION, json!({ "revision": 5, "observed": 1 }));
    let foreign = other.post("/allowances", &change).await;
    assert_eq!(foreign.0, 404, "{}", foreign.1);
    let unknown = with(SUBSCRIPTION, json!({ "connection": "nothing" }));
    let mut missing = own.post("/allowances", &unknown).await.1;
    missing["error"]["trace_id"] = foreign.1["error"]["trace_id"].clone();
    assert_eq!(missing, foreign.1);
    assert_eq!(other.get("/allowances").await.1["subscription"], json!([]));

    let page = own.get("/allowances?limit=1").await.1;
    assert_eq!(page["subscription"][0]["window_id"], "week-2");
    let cursor = page["next_cursor"].as_str().unwrap();
    let page = own
        .get(&format!("/allowances?limit=1&cursor={cursor}"))
        .await
        .1;
    let week = &page["subscription"][0];
    assert_eq!(
        (&week["revision"], &week["observed"]),
        (&json!(3), &json!(18))
    );
    let kept: Vec<_> = week["earlier_revisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["observed"].as_u64().unwrap())
        .collect();
    assert_eq!(kept, [20, 25]);
    assert_eq!(page["next_cursor"], Value::Null);

    // An observation claims no access and funds nothing.
    assert_eq!(post(json!({ "authorized": true })).await.0, 400);
    let ledger = Ledger::open(store.clone(), Arc::new(clock.clone())).await;
    let (run, _) = admit(&store, 1).await;
    let refused = ledger
        .unwrap()
        .reserve(Reserve {
            project: project("mock-project"),
            run,
            job: None,
            attempt: AttemptId::new("attempt_1").unwrap(),
            run_limit: Limit::Cap(Usd::from_nanos(100).unwrap()),
            bound: Ok(Reservation {
                amount: Usd::from_nanos(4).unwrap(),
                currency: "USD".into(),
                rate_version: "synthetic".into(),
            }),
        })
        .await;
    assert!(refused.is_err());
}

#[tokio::test]
async fn test_c06_3() {
    let clock = FakeClock::new();
    let (_root, store, routes) = open(&clock).await;
    let name = project("mock-project");
    let ledger = Ledger::open(store.clone(), Arc::new(clock.clone()))
        .await
        .unwrap();
    let cap = Limit::Cap(Usd::from_nanos(100).unwrap());
    ledger
        .set_limit(name.clone(), LimitScope::Project, cap)
        .await
        .unwrap();
    let traces = trace_routes(Some(store.clone()), Arc::new(clock.clone())).unwrap();
    let browser = Browser::sign_in("mock-project", &clock, routes.merge(traces)).await;

    // Seven tasks start at 0. The first ends before the reset at 100, with a
    // metered helper. A metered main call answered the last, so it is apart.
    for n in 1..=7 {
        let (run, task) = admit(&store, n).await;
        for (task, id, cost) in [(7, "attempt_main", 7), (1, "attempt_helper", 4)] {
            if task == n {
                let attempt = AttemptId::new(id).unwrap();
                let amount = Usd::from_nanos(cost).unwrap();
                ledger
                    .reserve(Reserve {
                        project: name.clone(),
                        run: run.clone(),
                        job: None,
                        attempt: attempt.clone(),
                        run_limit: cap,
                        bound: Ok(Reservation {
                            amount,
                            currency: "USD".into(),
                            rate_version: "synthetic".into(),
                        }),
                    })
                    .await
                    .unwrap();
                if id == "attempt_helper" {
                    let noted = ledger.note_helper(name.clone(), attempt.clone());
                    noted.await.unwrap();
                }
                ledger
                    .mark_dispatch(name.clone(), attempt.clone())
                    .await
                    .unwrap();
                let receipt = Evidence::Receipt(Receipt {
                    source_id: format!("receipt_{id}"),
                    currency: "USD".into(),
                    amount,
                });
                ledger.settle(name.clone(), attempt, receipt).await.unwrap();
            }
        }
        store
            .append(Event {
                version: CONTRACT_VERSION.into(),
                project_id: name.clone(),
                task_id: task.clone(),
                run_id: run,
                trace_id: TraceId::new(format!("trc_{n}")).unwrap(),
                attempt_id: None,
                at_unix_ms: T0 + if n == 1 { 50 } else { 500 },
                stage: Stage::Delivery,
                kind: EventKind::Delivered,
                reason_code: None,
                delivery: Some(DeliveryState::Completed),
                usage: None,
            })
            .await
            .unwrap();
        let outcome = json!({
            "kind": "caller", "result": "succeeded", "source": "ci",
            "evidence": "build", "idempotency_key": format!("key_{n}"),
        });
        let path = format!("/tasks/{}/outcomes", task.as_str());
        let recorded = browser.post(&path, &outcome);
        assert_eq!(recorded.await.0, 200);
    }
    // Delivered but never confirmed, so not counted.
    admit(&store, 8).await;

    // The fixtures' million milliseconds, moved to the clock's epoch.
    let dated = |fixture: &str| {
        let times = json!({
            "start_unix_ms": T0, "end_unix_ms": T0 + 1_000_000,
            "observed_at_unix_ms": T0 + 1_000_000,
        });
        with(fixture, times)
    };
    let mut plan = dated(SUBSCRIPTION);
    plan["reset_at_unix_ms"] = json!(T0 + 100);
    assert_eq!(browser.post("/allowances", &plan).await.0, 200);
    assert_eq!(browser.post("/allowances", &dated(LOCAL)).await.0, 200);

    let (status, body) = browser.get("/allowances").await;
    assert_eq!(status, 200, "{body}");
    let plan = &body["subscription"][0];
    assert_eq!(plan["completed_tasks"], 6);
    assert_eq!(plan["metered_tasks"], 1);
    assert_eq!(plan["tasks_per_unit"]["value"], 0.2);
    assert_eq!(plan["unit_label"], "messages");
    assert_eq!(plan["tasks_spanning_reset"], 5);
    assert_eq!(plan["metered_helpers"]["known_nanousd"], 4);
    assert_eq!(plan["local"], Value::Null);
    let local = &body["local"][0];
    assert_eq!(local["local"]["compute_ms"], 5_400_000);
    assert_eq!(local["local"]["operator_supplied"], Value::Null);
    assert_eq!(local["utilization"], Value::Null);
    assert!(!body.to_string().contains("saving"));

    // A rate the operator supplies prices the time, labelled as theirs.
    let rated = with(
        LOCAL,
        json!({ "revision": 2, "local_rate_nanousd_per_hour": 1000 }),
    );
    assert_eq!(browser.post("/allowances", &rated).await.0, 200);
    let body = browser.get("/allowances?connection=workstation").await.1;
    let rate = &body["local"][0]["local"]["operator_supplied"];
    assert_eq!(rate["basis"], "operator_supplied_rate");
    assert_eq!(rate["cost_nanousd"], 1500);
    assert_eq!(body["subscription"], json!([]));
}
