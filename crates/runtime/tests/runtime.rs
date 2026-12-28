use std::{net::SocketAddr, sync::Arc};

use tempfile::TempDir;
use zipthink_accounting::{Evidence, Ledger, Receipt, Reservation, Unbounded};
use zipthink_core::{
    Admission, DeliveryState, EndpointId, ErrorCode, Fingerprint, InstallationConfig, Limit,
    LimitScope, NativeEnvelope, PrincipalId, ProjectId, Protocol, RunError, RunId, RunStore,
    TaskId, TraceId, config::DEFAULT_DATA_CLASS, policy::Usd,
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::{CancellationToken, Transport, header::HeaderMap};
use zipthink_runtime::{Attempt, Call, Coordinator, Kind, Permit, RunBudget, RunSpec};
use zipthink_store::{History, SqliteStore};
use zipthink_test_support::{FakeClock, within};

const BODY: &str = r#"{"model":"mock-small","input":[]}"#;
const OK: &str = r#""response":{"chunks":[{"text":"{}"}]}"#;

struct Harness {
    store: Arc<SqliteStore>,
    ledger: Ledger,
    clock: FakeClock,
    coordinator: Coordinator,
    script: Arc<Script>,
    transport: Transport,
    config: InstallationConfig,
    _server: MockServer,
    _directory: TempDir,
}

fn project() -> ProjectId {
    ProjectId::new("p").unwrap()
}

fn usd(nanos: u64) -> Usd {
    Usd::from_nanos(nanos).unwrap()
}

fn bound(nanos: u64) -> Result<Reservation, Unbounded> {
    Ok(Reservation {
        amount: usd(nanos),
        currency: "USD".into(),
        rate_version: "test".into(),
    })
}

fn receipt(source: &str, nanos: u64) -> Option<Evidence> {
    Some(Evidence::Receipt(Receipt {
        source_id: source.into(),
        currency: "USD".into(),
        amount: usd(nanos),
    }))
}

/// One step per entry, each a `response` or `fault` member.
async fn harness(steps: &[&str], deadline_ms: u64) -> Harness {
    let steps: Vec<String> = steps
        .iter()
        .enumerate()
        .map(|(i, step)| {
            format!(r#"{{"id":"s{i}","method":"POST","path":"/v1/responses",{step}}}"#)
        })
        .collect();
    let scenario = format!(
        r#"{{"version":1,"name":"b03","steps":[{}]}}"#,
        steps.join(",")
    );
    let scenario: Scenario = serde_json::from_str(&scenario).unwrap();
    let script = Script::new(scenario).unwrap();
    // The store has its own clock, so only run timers show on `clock`.
    let clock = FakeClock::new();
    let store_clock = Arc::new(FakeClock::new());
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let server = MockServer::bind(script.clone(), Arc::new(clock.clone()), addr)
        .await
        .unwrap();
    let yaml = format!(
        r#"
version: 1
project: p
selected: mock
connections:
  - alias: mock
    provider: mock
    base_url: "http://{}"
    auth: {{kind: none}}
    models: [mock-small]
policy:
  version: 1
  mode: active
  limits:
    max_extra_calls: 3
    max_recovery_rounds: 1
    max_repairs: 1
    deadline_ms: {deadline_ms}
    max_spend_usd: "1"
  privacy:
    allowed_connections: [mock]
"#,
        server.addr()
    );
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let transport = Transport::new(config.connection("mock").unwrap(), Arc::new(|_| None)).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let store = Arc::new(SqliteStore::open(&data, store_clock.clone()).await.unwrap());
    let ledger = Ledger::open(store.clone(), store_clock).await.unwrap();
    ledger
        .set_limit(project(), LimitScope::Project, Limit::Cap(usd(1000)))
        .await
        .unwrap();
    let coordinator = Coordinator::new(Arc::new(clock.clone()), Some(ledger.clone()));
    Harness {
        store,
        ledger,
        clock,
        coordinator,
        script,
        transport,
        config,
        _server: server,
        _directory: directory,
    }
}

impl Harness {
    async fn budget(&self, name: &str) -> RunBudget {
        let run = RunId::new(name).unwrap();
        let trace = TraceId::new(format!("trc_{name}")).unwrap();
        self.store
            .admit(Admission {
                project_id: project(),
                principal_id: PrincipalId::new("u").unwrap(),
                session_id: None,
                task_id: TaskId::new(format!("task_{name}")).unwrap(),
                resumes_task: false,
                run_id: run.clone(),
                trace_id: trace.clone(),
                endpoint: EndpointId::new("v1.responses").unwrap(),
                key: None,
                fingerprint: Fingerprint::of(&[]),
            })
            .await
            .unwrap();
        let spec = RunSpec {
            project: project(),
            run,
            job: None,
            trace,
        };
        let policy = Arc::new(self.config.effective_policy().policy().clone());
        self.coordinator
            .budget(spec, policy, &CancellationToken::new())
            .unwrap()
    }

    async fn call(
        &self,
        budget: &RunBudget,
        kind: Kind,
        body: &str,
        cost: u64,
    ) -> Result<Attempt, RunError> {
        let native =
            NativeEnvelope::parse(Protocol::OpenaiResponses, body.as_bytes().to_vec()).unwrap();
        let call = Call {
            kind,
            transport: &self.transport,
            native: &native,
            headers: &HeaderMap::new(),
            data_class: DEFAULT_DATA_CLASS,
            origin: None,
            bound: &bound(cost),
            admit: None,
        };
        within(self.coordinator.dispatch(budget, call)).await
    }

    /// Paid, held and unresolved of the project.
    async fn totals(&self) -> (u64, u64, u64) {
        self.coordinator.drain().await;
        let balance = self
            .ledger
            .balance(project(), LimitScope::Project)
            .await
            .unwrap();
        (
            balance.paid.nanos(),
            balance.held.nanos(),
            balance.unresolved.nanos(),
        )
    }
}

fn reason(error: &RunError) -> &str {
    &error.safe().fields[0].reason
}

#[tokio::test]
async fn test_b03_1() {
    let h = harness(&[OK, OK, OK, OK], 10_000).await;
    let budget = h.budget("r1").await;

    // A paid helper waits until the main answer has its room.
    let early = h.call(&budget, Kind::Compressor, BODY, 100).await;
    assert_eq!(reason(&early.err().unwrap()), "main_not_reserved");
    h.coordinator.hold_main(&budget, &bound(700)).await.unwrap();
    let greedy = h.call(&budget, Kind::Compressor, BODY, 400).await;
    assert_eq!(reason(&greedy.err().unwrap()), "over_cap");
    assert_eq!(budget.extras_left(), 3, "a denial takes no counter");

    for (i, (kind, cost)) in [
        (Kind::Compressor, 100),
        (Kind::Main, 700),
        (Kind::Recovery, 100),
        (Kind::Renderer, 50),
    ]
    .into_iter()
    .enumerate()
    {
        let mut attempt = h.call(&budget, kind, BODY, cost).await.unwrap();
        attempt.read_to_end(100).await.unwrap();
        attempt.finish(receipt(&format!("s{i}"), 10)).await.unwrap();
    }
    assert_eq!(budget.extras_left(), 0);
    assert_eq!(budget.repairs_left(), 1);
    let repair = h.call(&budget, Kind::Repair, BODY, 10).await;
    assert_eq!(reason(&repair.err().unwrap()), "extra_calls_exhausted");
    assert_eq!(h.script.sends(), 4);
    assert_eq!(h.totals().await, (40, 0, 0));
    // Only the compressor and renderer charges count as helpers.
    let history = History::of(&h.store);
    let project = project();
    let helpers = history.helper_costs(&project, 0, i64::MAX as u64).await;
    assert_eq!(helpers.unwrap().known_nanousd, Some(usd(20)));
}

#[tokio::test]
async fn test_b03_2() {
    let h = harness(
        &[
            r#""fault":"connection_loss""#,
            r#""response":{"chunks":[{"text":"a"},{"text":"b"}],"disconnect_at":1}"#,
        ],
        10_000,
    )
    .await;

    // Refused locally: nothing held, nothing sent.
    let budget = h.budget("invalid").await;
    let other = r#"{"model":"other","input":[]}"#;
    let refused = h.call(&budget, Kind::Main, other, 100).await;
    assert_eq!(reason(&refused.err().unwrap()), "model_not_allowed");
    assert_eq!(h.script.sends(), 0);
    assert_eq!(h.totals().await, (0, 0, 0));

    // Lost acknowledgement: the hold stays and nothing repeats it.
    let budget = h.budget("lost").await;
    let lost = h.call(&budget, Kind::Main, BODY, 100).await.err().unwrap();
    assert_eq!(lost.safe().delivery, DeliveryState::Unknown);
    assert_eq!(budget.unresolved().len(), 1);
    let fallback = h.call(&budget, Kind::Fallback, BODY, 100).await;
    assert_eq!(reason(&fallback.err().unwrap()), "unknown_status");
    assert_eq!(h.script.sends(), 1);
    assert_eq!(h.totals().await, (0, 0, 100));

    // Failure after the headers went out: no second response.
    let budget = h.budget("stream").await;
    let mut attempt = h.call(&budget, Kind::Main, BODY, 100).await.unwrap();
    attempt.commit();
    let failure = loop {
        match within(attempt.chunk()).await {
            Ok(Some(_)) => {}
            other => break other.unwrap_err(),
        }
    };
    assert_eq!(failure.safe().delivery, DeliveryState::Incomplete);
    let again = h.call(&budget, Kind::Fallback, BODY, 100).await;
    assert_eq!(reason(&again.err().unwrap()), "response_committed");
    attempt.finish(None).await.unwrap();
    assert_eq!(h.script.sends(), 2);
    assert_eq!(h.totals().await, (0, 0, 200));
}

#[tokio::test]
async fn test_b03_3() {
    let h = Arc::new(
        harness(
            &[
                r#""delay_ms":90,"response":{"status":429,"headers":{"retry-after":"1"}}"#,
                r#""fault":"stall""#,
            ],
            100,
        )
        .await,
    );

    // Retry-After reaches past the deadline: one send and no timer left.
    let budget = h.budget("late").await;
    let (task, run) = (h.clone(), budget.clone());
    let sending = tokio::spawn(async move { task.call(&run, Kind::Main, BODY, 100).await });
    // The mock's delay and the run's deadline.
    h.clock.wait_for_pending(2).await;
    h.clock.advance_to(90);
    let attempt = within(sending).await.unwrap().unwrap();
    assert_eq!(attempt.status(), 429);
    attempt.finish(None).await.unwrap();
    assert_eq!((h.script.sends(), h.clock.pending()), (1, 0));
    assert_eq!(budget.extras_left(), 3);

    // Cancelled while queued for a permit: no send and no hold.
    let budget = h.budget("queued").await;
    let native =
        NativeEnvelope::parse(Protocol::OpenaiResponses, BODY.as_bytes().to_vec()).unwrap();
    let never = || -> zipthink_core::BoxFuture<'_, Result<Permit, RunError>> {
        Box::pin(std::future::pending())
    };
    let call = Call {
        kind: Kind::Main,
        transport: &h.transport,
        native: &native,
        headers: &HeaderMap::new(),
        data_class: DEFAULT_DATA_CLASS,
        origin: None,
        bound: &bound(100),
        admit: Some(&never),
    };
    let (queued, ()) = within(async {
        tokio::join!(h.coordinator.dispatch(&budget, call), async {
            budget.cancel()
        })
    })
    .await;
    assert_eq!(queued.err().unwrap().safe().code, ErrorCode::Cancelled);
    assert_eq!((h.script.sends(), h.clock.pending()), (1, 0));
    assert_eq!(h.totals().await, (0, 0, 100));

    // The client disconnects mid-send: the future is dropped, the hold stays
    // as unresolved and nothing repeats the call.
    let budget = h.budget("dropped").await;
    let (task, run) = (h.clone(), budget.clone());
    let sending = tokio::spawn(async move { task.call(&run, Kind::Main, BODY, 100).await });
    // The deadline and the mock's stall, so the request has arrived.
    h.clock.wait_for_pending(2).await;
    sending.abort();
    // The mock sees the connection close, which ends its stall.
    h.clock.wait_for_pending(0).await;
    assert_eq!(h.totals().await, (0, 0, 200));
    assert_eq!(budget.unresolved().len(), 1);
    let retry = h.call(&budget, Kind::Main, BODY, 100).await;
    assert_eq!(reason(&retry.err().unwrap()), "unknown_status");
    assert_eq!(h.script.sends(), 2);
}

/// A 429 is repeated once, after its `Retry-After`, as an extra call. The first
/// hold stays, because the refusal reported no usage.
#[tokio::test]
async fn b03_safe_retry_is_counted_and_held() {
    let refusal = r#""response":{"status":429,"headers":{"retry-after":"1"}}"#;
    let h = Arc::new(harness(&[refusal, OK], 10_000).await);
    let budget = h.budget("retry").await;
    let (task, run) = (h.clone(), budget.clone());
    let sending = tokio::spawn(async move { task.call(&run, Kind::Main, BODY, 100).await });
    // The backoff and the run's deadline.
    h.clock.wait_for_pending(2).await;
    assert_eq!(h.script.sends(), 1);
    h.clock.advance_to(1_000);
    let mut attempt = within(sending).await.unwrap().unwrap();
    assert_eq!(attempt.status(), 200);
    attempt.read_to_end(100).await.unwrap();
    attempt.finish(receipt("s1", 10)).await.unwrap();
    assert_eq!((h.script.sends(), budget.extras_left()), (2, 2));
    assert_eq!(h.totals().await, (10, 0, 100));
}
