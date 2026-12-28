use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc};

use tokio::sync::Barrier;
use zipthink_accounting::{
    Evidence, HoldState, Ledger, LedgerError, Measurement, Receipt, Reservation, Reserve,
    Settlement, Unbounded, UsageV1,
};
use zipthink_core::{
    Admission, AttemptId, AttemptState, Balance, DeliveryState, Denial, EndpointId, ErrorCode,
    Fingerprint, JobId, Limit, LimitScope, Measure, PrincipalId, ProjectId, RunError, RunId,
    RunStore, StoreError, TaskId, TraceId, policy::Usd,
};
use zipthink_store::SqliteStore;
use zipthink_test_support::FakeClock;

fn project(name: &str) -> ProjectId {
    ProjectId::new(name).unwrap()
}

fn run_id() -> RunId {
    RunId::new("r").unwrap()
}

fn id(name: &str) -> AttemptId {
    AttemptId::new(name).unwrap()
}

fn usd(nanos: u64) -> Usd {
    Usd::from_nanos(nanos).unwrap()
}

fn private() -> tempfile::TempDir {
    let mode = fs::Permissions::from_mode(0o700);
    tempfile::Builder::new()
        .permissions(mode)
        .tempdir()
        .unwrap()
}

async fn open(directory: &Path) -> (Arc<SqliteStore>, Ledger) {
    let clock = Arc::new(FakeClock::new());
    let store = Arc::new(SqliteStore::open(directory, clock.clone()).await.unwrap());
    let ledger = Ledger::open(store.clone(), clock).await.unwrap();
    (store, ledger)
}

/// Run `r` of project `name`, with a project cap.
async fn setup(store: &SqliteStore, ledger: &Ledger, name: &str, cap: u64) {
    let admission = Admission {
        project_id: project(name),
        principal_id: PrincipalId::new("caller").unwrap(),
        session_id: None,
        task_id: TaskId::new("t").unwrap(),
        resumes_task: false,
        run_id: run_id(),
        trace_id: TraceId::new("trace").unwrap(),
        endpoint: EndpointId::new("v1.responses").unwrap(),
        key: None,
        fingerprint: Fingerprint::of(&[]),
    };
    store.admit(admission).await.unwrap();
    let limit = Limit::Cap(usd(cap));
    ledger
        .set_limit(project(name), LimitScope::Project, limit)
        .await
        .unwrap();
}

fn request(attempt: &str, amount: u64) -> Reserve {
    Reserve {
        project: project("P"),
        run: run_id(),
        job: None,
        attempt: id(attempt),
        run_limit: Limit::Cap(usd(100)),
        bound: Ok(Reservation {
            amount: usd(amount),
            currency: "USD".into(),
            rate_version: "synthetic".into(),
        }),
    }
}

async fn send(ledger: &Ledger, attempt: &str, amount: u64) {
    ledger.reserve(request(attempt, amount)).await.unwrap();
    ledger
        .mark_dispatch(project("P"), id(attempt))
        .await
        .unwrap();
}

fn receipt(source: &str, amount: u64) -> Evidence {
    Evidence::Receipt(Receipt {
        source_id: source.into(),
        currency: "USD".into(),
        amount: usd(amount),
    })
}

/// A cancelled call that reported nothing.
fn no_usage(source: &str) -> Evidence {
    Evidence::Usage {
        source_id: source.into(),
        charge: Box::new(UsageV1 {
            version: 1,
            measurement: Measurement::missing(zipthink_accounting::Basis::Inclusive),
            connection: "mock".into(),
            model: "mock-small".into(),
            currency: "USD".into(),
            tier: "standard".into(),
            location: "global".into(),
            observed_at_ms: 0,
            rate: None,
            items: Vec::new(),
            known_amount: Usd::default(),
            total: Measure::Unknown,
            gaps: Default::default(),
        }),
    }
}

async fn balance(ledger: &Ledger, scope: LimitScope) -> Balance {
    ledger.balance(project("P"), scope).await.unwrap()
}

/// `(paid, held, unresolved, available)` of the project.
async fn totals(ledger: &Ledger) -> (u64, u64, u64, u64) {
    let b = balance(ledger, LimitScope::Project).await;
    (
        b.paid.nanos(),
        b.held.nanos(),
        b.unresolved.nanos(),
        b.available().unwrap().nanos(),
    )
}

fn denied(result: Result<(), LedgerError>) -> Denial {
    match result {
        Err(LedgerError::Denied(denial)) => denial,
        other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_c03_1() {
    let directory = private();
    let (store, ledger) = open(directory.path()).await;
    setup(&store, &ledger, "P", 10).await;

    // Another project has the same run ID and no limit of this one.
    setup(&store, &ledger, "Q", 0).await;
    let other = Reserve {
        project: project("Q"),
        ..request("q", 1)
    };
    assert_eq!(
        denied(ledger.reserve(other).await),
        Denial::OverCap(LimitScope::Project)
    );

    let start = Arc::new(Barrier::new(2));
    let racer = |attempt: &'static str| {
        let (ledger, start) = (ledger.clone(), start.clone());
        tokio::spawn(async move {
            start.wait().await;
            ledger.reserve(request(attempt, 7)).await
        })
    };
    let (a, b) = (racer("a"), racer("b"));
    let results = [a.await.unwrap(), b.await.unwrap()];
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(totals(&ledger).await, (0, 7, 0, 3));
    let attempts = store.attempts(project("P"), run_id()).await.unwrap();
    assert_eq!(attempts.len(), 1);

    // The job is too small: neither the project nor the run moves.
    let job = LimitScope::Job(JobId::new("j").unwrap());
    let in_job = |attempt| Reserve {
        job: Some(JobId::new("j").unwrap()),
        ..request(attempt, 7)
    };
    ledger
        .set_limit(project("P"), LimitScope::Project, Limit::Cap(usd(100)))
        .await
        .unwrap();
    assert_eq!(
        denied(ledger.reserve(in_job("unset")).await),
        Denial::NotConfigured(job.clone())
    );
    ledger
        .set_limit(project("P"), job.clone(), Limit::Cap(usd(5)))
        .await
        .unwrap();
    let before = (
        balance(&ledger, LimitScope::Project).await,
        balance(&ledger, LimitScope::Run(run_id())).await,
    );
    assert_eq!(
        denied(ledger.reserve(in_job("c")).await),
        Denial::OverCap(job)
    );
    let after = (
        balance(&ledger, LimitScope::Project).await,
        balance(&ledger, LimitScope::Run(run_id())).await,
    );
    assert_eq!(before, after);

    let unbounded = Reserve {
        bound: Err(Unbounded::NoRow),
        ..request("d", 0)
    };
    assert_eq!(denied(ledger.reserve(unbounded).await), Denial::Unbounded);
    let euro = Reserve {
        bound: Ok(Reservation {
            amount: usd(1),
            currency: "EUR".into(),
            rate_version: "synthetic".into(),
        }),
        ..request("e", 0)
    };
    assert_eq!(denied(ledger.reserve(euro).await), Denial::Currency);
    assert_eq!(
        store.attempts(project("P"), run_id()).await.unwrap().len(),
        1
    );

    // A zero run cap stops paid calls and permits free ones.
    let zero = |attempt, amount| Reserve {
        run_limit: Limit::Cap(usd(0)),
        ..request(attempt, amount)
    };
    assert_eq!(
        denied(ledger.reserve(zero("f", 1)).await),
        Denial::OverCap(LimitScope::Run(run_id()))
    );
    ledger.reserve(zero("g", 0)).await.unwrap();
    assert_eq!(
        Limit::Cap(usd(10)).without_ledger(usd(1)),
        Err(Denial::NoDurableLedger)
    );
}

#[tokio::test]
async fn test_c03_2() {
    let directory = private();
    let (store, ledger) = open(directory.path()).await;
    setup(&store, &ledger, "P", 10).await;
    send(&ledger, "a", 7).await;

    // A sent attempt cannot be released, or settled by another project.
    let release = ledger.release_unsent(project("P"), id("a"), None);
    assert_eq!(release.await, Err(StoreError::Conflict));
    let foreign = ledger.settle(project("Q"), id("a"), receipt("one", 0));
    assert_eq!(foreign.await, Err(StoreError::NotFound));
    assert_eq!(
        ledger.charge(project("Q"), id("a")).await,
        Err(StoreError::NotFound)
    );

    let settle = |evidence| ledger.settle(project("P"), id("a"), evidence);
    assert_eq!(settle(receipt("one", 4)).await, Ok(Settlement::Charged));
    assert_eq!(settle(receipt("one", 4)).await, Ok(Settlement::Duplicate));
    assert_eq!(totals(&ledger).await, (4, 0, 0, 6));
    assert_eq!(settle(receipt("one", 5)).await, Ok(Settlement::Conflict));
    assert_eq!(totals(&ledger).await, (4, 0, 0, 6));
    // A new receipt states the whole cost again; it is not a second charge.
    assert_eq!(settle(receipt("two", 5)).await, Ok(Settlement::Adjusted));
    assert_eq!(totals(&ledger).await, (5, 0, 0, 5));

    // Denied: no attempt and no charge. Unsent: released, nothing paid.
    assert_eq!(
        denied(ledger.reserve(request("big", 6)).await),
        Denial::OverCap(LimitScope::Project)
    );
    let big = ledger.settle(project("P"), id("big"), receipt("big", 6));
    assert_eq!(big.await, Err(StoreError::NotFound));
    ledger.reserve(request("unsent", 5)).await.unwrap();
    let release = || ledger.release_unsent(project("P"), id("unsent"), None);
    release().await.unwrap();
    release().await.unwrap();
    assert_eq!(totals(&ledger).await, (5, 0, 0, 5));
    // After the mark, only the transport's own "not sent" releases.
    send(&ledger, "refused", 5).await;
    let trace = || TraceId::new("trace").unwrap();
    let release = |error: RunError| {
        let ledger = ledger.clone();
        async move {
            let attempt = id("refused");
            ledger
                .release_unsent(project("P"), attempt, Some(&error))
                .await
        }
    };
    let ambiguous = RunError::new(ErrorCode::Transport, trace());
    assert_eq!(release(ambiguous).await, Err(StoreError::Conflict));
    assert_eq!(totals(&ledger).await, (5, 5, 0, 0));
    let refused =
        RunError::new(ErrorCode::Transport, trace()).with_delivery(DeliveryState::NotSent);
    assert_eq!(release(refused).await, Ok(()));
    assert_eq!(totals(&ledger).await, (5, 0, 0, 5));
    let charge = ledger.charge(project("P"), id("unsent")).await.unwrap();
    assert_eq!((charge.state, charge.paid), (HoldState::Released, None));
    assert!(ledger.verify().await.unwrap());
}

#[tokio::test]
async fn test_c03_3() {
    let directory = private();
    let (store, ledger) = open(directory.path()).await;
    setup(&store, &ledger, "P", 10).await;
    send(&ledger, "a", 7).await;
    drop(ledger);
    Arc::into_inner(store).unwrap().close().await;

    // After the crash the hold is still there, and nothing releases it.
    let (store, ledger) = open(directory.path()).await;
    assert_eq!(totals(&ledger).await, (0, 0, 7, 3));
    let release = ledger.release_unsent(project("P"), id("a"), None);
    assert_eq!(release.await, Err(StoreError::Conflict));
    let settle = |attempt, evidence| ledger.settle(project("P"), id(attempt), evidence);
    assert_eq!(settle("a", no_usage("u")).await, Ok(Settlement::Held));
    assert_eq!(totals(&ledger).await, (0, 0, 7, 3));
    assert_eq!(
        settle("a", receipt("later", 4)).await,
        Ok(Settlement::Charged)
    );
    assert_eq!(totals(&ledger).await, (4, 0, 0, 6));
    let state = store.attempt(project("P"), id("a")).await.unwrap().state;
    assert_eq!(state, AttemptState::Completed);
    assert!(ledger.verify().await.unwrap());

    // A charge above its bound is kept in full and freezes the project.
    send(&ledger, "b", 2).await;
    assert_eq!(
        settle("b", receipt("over", 3)).await,
        Ok(Settlement::Charged)
    );
    assert_eq!(totals(&ledger).await, (7, 0, 0, 3));
    assert_eq!(
        denied(ledger.reserve(request("c", 1)).await),
        Denial::Frozen(LimitScope::Project)
    );
    ledger.unfreeze(project("P")).await.unwrap();

    // Losing the writer stops new sends and keeps the unrecorded charge visible.
    send(&ledger, "d", 1).await;
    ledger.reserve(request("e", 1)).await.unwrap();
    let lost: Result<(), StoreError> = store
        .write(|_| Box::pin(async { panic!("lost writer") }))
        .await;
    assert_eq!(lost, Err(StoreError::Unavailable));
    let unavailable = LedgerError::Store(StoreError::Unavailable);
    assert_eq!(
        ledger.mark_dispatch(project("P"), id("e")).await,
        Err(unavailable.clone())
    );
    assert_eq!(ledger.reserve(request("f", 1)).await, Err(unavailable));
    assert_eq!(
        settle("d", receipt("d", 1)).await,
        Err(StoreError::Unavailable)
    );
    assert!(ledger.has_unrecorded_charge());
    drop(ledger);
    Arc::into_inner(store).unwrap().close().await;

    // The unsent hold is released at startup, the sent one is not. A total
    // that does not match the journal freezes paid sends.
    let (store, ledger) = open(directory.path()).await;
    assert_eq!(totals(&ledger).await, (7, 0, 1, 2));
    let tamper: Result<(), StoreError> = store
        .write(|c| {
            Box::pin(async move {
                let sql = sqlx::query("UPDATE budgets SET spent = 0").execute(c);
                sql.await.map(drop).map_err(zipthink_store::store_error)
            })
        })
        .await;
    tamper.unwrap();
    assert!(!ledger.verify().await.unwrap());
    assert_eq!(
        denied(ledger.reserve(request("g", 1)).await),
        Denial::LedgerFrozen
    );
}
