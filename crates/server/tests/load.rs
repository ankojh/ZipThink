//! Bounded concurrency and overload, against local mocks only. The fixed load
//! of `test_j02_3` is `tests/load/profile.json`.

use std::{
    collections::BTreeSet,
    future::Future,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use tempfile::TempDir;
use tokio::{sync::oneshot, task::JoinHandle};
use zipthink_accounting::{Evidence, Ledger, RateSheet, Receipt, Reservation};
use zipthink_core::{
    Admission, BoxFuture, Clock, ClockError, EndpointId, ErrorCode, Fingerprint,
    InstallationConfig, Limit, LimitScope, Moment, NativeEnvelope, PolicyV1, PrincipalId,
    ProjectId, Protocol, RunError, RunId, RunStore, StoreError, TaskId, TraceId, builtin_registry,
    config::DEFAULT_DATA_CLASS, policy::Usd,
};
use zipthink_engine::{Body, Caller, NativeRoute, RouteParts};
use zipthink_fixtures::{MockServer, Scenario, Script, SystemClock};
use zipthink_providers::{CancellationToken, Transport, header::HeaderMap};
use zipthink_runtime::{
    Attempt, Call, Class, Coordinator, Kind, Limits, RunBudget, RunSpec, Scheduler, Snapshot,
};
use zipthink_store::SqliteStore;
use zipthink_test_support::{FakeClock, within};

const PROFILE: &str = include_str!("../../../tests/load/profile.json");
const PRICES: &str = include_str!("../../../config/prices/synthetic.json");
const NATIVE: &str = r#"{"model":"mock-small","max_output_tokens":16,"store":false,"input":[]}"#;
const STREAMED: &str =
    r#"{"model":"mock-small","max_output_tokens":16,"store":false,"stream":true,"input":[]}"#;

/// A clock moved by hand, dated so that the price rows are in effect.
struct Dated(FakeClock);

impl Clock for Dated {
    fn now(&self) -> Result<Moment, ClockError> {
        let mut now = self.0.now()?;
        now.unix_ms += 110_000_000_000;
        Ok(now)
    }

    fn sleep_until(&self, deadline: Duration) -> BoxFuture<'_, Result<(), ClockError>> {
        self.0.sleep_until(deadline)
    }
}

/// A mock provider that repeats `steps`.
async fn mock(steps: Value, clock: Arc<dyn Clock>) -> (MockServer, Arc<Script>) {
    let steps: Vec<Value> = steps
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, step)| {
            let mut step = step.clone();
            step["id"] = json!(format!("s{i}"));
            step["method"] = json!("POST");
            step["path"] = json!("/v1/responses");
            step
        })
        .collect();
    let scenario = json!({ "version": 1, "name": "j02", "repeat": true, "steps": steps });
    let scenario: Scenario = serde_json::from_value(scenario).unwrap();
    let script = Script::new(scenario).unwrap();
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let server = MockServer::bind(script.clone(), clock, addr).await.unwrap();
    (server, script)
}

fn answer() -> Value {
    json!([{ "response": { "chunks": [{ "text": "{}" }] } }])
}

fn stream() -> Value {
    let delta = json!({ "type": "response.output_text.delta", "output_index": 0,
        "content_index": 0, "item_id": "msg_1", "delta": "word ".repeat(20) });
    let delta = json!({ "text": format!("event: response.output_text.delta\ndata: {delta}\n\n") });
    let stop = json!({ "type": "response.completed",
        "response": { "object": "response", "status": "completed", "output": [] } });
    let stop = json!({ "text": format!("event: response.completed\ndata: {stop}\n\n") });
    let mut chunks = vec![delta; 12];
    chunks.push(stop);
    json!([{ "response": {
        "headers": { "content-type": "text/event-stream" }, "chunks": chunks,
    } }])
}

struct World {
    clock: Arc<dyn Clock>,
    store: Arc<SqliteStore>,
    ledger: Ledger,
    scheduler: Scheduler,
    policy: Arc<PolicyV1>,
    config: InstallationConfig,
    directory: TempDir,
    mocks: Vec<(MockServer, Arc<Script>)>,
}

fn project(name: &str) -> ProjectId {
    ProjectId::new(name).unwrap()
}

/// One connection per mock, named `m0`, `m1` and so on: each is a provider of
/// its own to the scheduler.
async fn world(
    clock: Arc<dyn Clock>,
    limits: Limits,
    deadline_ms: u64,
    mocks: Vec<(MockServer, Arc<Script>)>,
) -> World {
    let connections: String = mocks
        .iter()
        .enumerate()
        .map(|(i, (server, _))| {
            format!(
                "  - alias: m{i}\n    provider: mock\n    base_url: \"http://{}\"\n    \
                 auth: {{kind: none}}\n    models: [mock-small]\n",
                server.addr()
            )
        })
        .collect();
    let allowed: Vec<String> = (0..mocks.len()).map(|i| format!("m{i}")).collect();
    let yaml = format!(
        "version: 1\nproject: p\nselected: m0\nconnections:\n{connections}policy:\n  \
         version: 1\n  mode: active\n  limits:\n    max_extra_calls: 2\n    \
         deadline_ms: {deadline_ms}\n    max_spend_usd: \"1\"\n  privacy:\n    \
         allowed_connections: [{}]\n",
        allowed.join(", ")
    );
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let store = Arc::new(SqliteStore::open(&data, clock.clone()).await.unwrap());
    let ledger = Ledger::open(store.clone(), clock.clone()).await.unwrap();
    let cap = Limit::Cap(Usd::from_nanos(100_000_000_000).unwrap());
    for name in ["p", "q", "r"] {
        let set = ledger.set_limit(project(name), LimitScope::Project, cap);
        set.await.unwrap();
    }
    World {
        scheduler: Scheduler::new(clock.clone(), limits),
        policy: Arc::new(config.effective_policy().policy().clone()),
        clock,
        store,
        ledger,
        config,
        directory,
        mocks,
    }
}

impl World {
    fn coordinator(&self, class: Class) -> Coordinator {
        Coordinator::new(self.clock.clone(), Some(self.ledger.clone()))
            .with_scheduler(self.scheduler.clone(), class)
    }

    fn transport(&self, mock: usize) -> Arc<Transport> {
        let connection = self.config.connection(&format!("m{mock}")).unwrap();
        Arc::new(Transport::new(connection, Arc::new(|_| None)).unwrap())
    }

    fn sends(&self) -> u64 {
        self.mocks.iter().map(|(_, script)| script.sends()).sum()
    }

    /// An admitted run of `name`, and the token that cancels it.
    async fn budget(
        &self,
        coordinator: &Coordinator,
        name: &str,
        run: &str,
    ) -> (RunBudget, CancellationToken) {
        let run = RunId::new(run).unwrap();
        let trace = TraceId::new(format!("trc_{}", run.as_str())).unwrap();
        self.store
            .admit(Admission {
                project_id: project(name),
                principal_id: PrincipalId::new("u").unwrap(),
                session_id: None,
                task_id: TaskId::new(format!("task_{}", run.as_str())).unwrap(),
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
            project: project(name),
            run,
            job: None,
            trace,
        };
        let cancel = CancellationToken::new();
        let budget = coordinator.budget(spec, self.policy.clone(), &cancel);
        (budget.unwrap(), cancel)
    }
}

/// One dispatch to the connection of `transport`, in a task of its own.
fn call(
    coordinator: &Coordinator,
    budget: RunBudget,
    transport: Arc<Transport>,
) -> JoinHandle<Result<Attempt, RunError>> {
    let coordinator = coordinator.clone();
    tokio::spawn(async move {
        let native = NativeEnvelope::parse(Protocol::OpenaiResponses, NATIVE.as_bytes()).unwrap();
        let headers = HeaderMap::new();
        let bound = Ok(Reservation {
            amount: Usd::from_nanos(1000).unwrap(),
            currency: "USD".into(),
            rate_version: "test".into(),
        });
        let call = Call {
            kind: Kind::Main,
            transport: &transport,
            native: &native,
            headers: &headers,
            data_class: DEFAULT_DATA_CLASS,
            origin: None,
            bound: &bound,
            admit: None,
        };
        coordinator.dispatch(&budget, call).await
    })
}

async fn finish(attempt: Attempt) {
    let evidence = Evidence::Receipt(Receipt {
        source_id: attempt.id().as_str().to_owned(),
        currency: "USD".into(),
        amount: Usd::default(),
    });
    attempt.finish(Some(evidence)).await.unwrap();
}

async fn joined<T>(task: JoinHandle<T>) -> T {
    within(task).await.unwrap()
}

async fn until(mut done: impl FnMut() -> bool) {
    within(async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
}

fn code<T>(result: Result<T, RunError>) -> ErrorCode {
    match result {
        Ok(_) => panic!("admitted"),
        Err(error) => error.safe().code,
    }
}

/// The counters that must return to zero.
fn live_counters(snapshot: Snapshot) -> [usize; 5] {
    [
        snapshot.running,
        snapshot.running_jobs,
        snapshot.queued_live,
        snapshot.queued_jobs,
        snapshot.buffered_bytes,
    ]
}

/// A route on mock `m0`, for slow and unread streams.
fn route(world: &World) -> Arc<NativeRoute> {
    NativeRoute::new(RouteParts {
        coordinator: world.coordinator(Class::Live),
        store: world.store.clone(),
        capture: None,
        transport: Some(Arc::into_inner(world.transport(0)).unwrap()),
        provider: "mock".into(),
        prices: RateSheet::parse(PRICES).unwrap(),
        price_connection: "mock".into(),
        policy: (*world.policy).clone(),
        registry: builtin_registry().unwrap(),
        sink: None,
        clock: world.clock.clone(),
    })
}

/// A streamed request of project `name`: its body, not read yet.
async fn streamed(sender: &Arc<NativeRoute>, name: &str, trace: &str) -> Result<Body, ErrorCode> {
    let trace = TraceId::new(trace).unwrap();
    let headers = HeaderMap::new();
    let accepted = sender.accept(&trace, &headers, STREAMED.into(), None);
    let caller = Caller {
        principal: PrincipalId::new("u").unwrap(),
        project: project(name),
    };
    let sent = sender
        .send(caller, trace, headers, accepted.unwrap(), None)
        .await;
    match sent {
        Ok(reply) => Ok(reply.body),
        Err(zipthink_engine::Unsent::Refused(error)) => Err(error.safe().code),
        Err(_) => panic!("submitted before"),
    }
}

#[tokio::test]
async fn test_j02_1() {
    let clock: Arc<dyn Clock> = Arc::new(Dated(FakeClock::new()));
    let limits = Limits {
        global: 4,
        project: 2,
        provider: 3,
        live_reserve: 1,
        queued_live: 1,
        queued_jobs: 2,
        ..Limits::default()
    };
    let mocks = vec![
        mock(answer(), clock.clone()).await,
        mock(answer(), clock.clone()).await,
    ];
    let world = world(clock, limits, 600_000, mocks).await;
    let (live, jobs) = (
        world.coordinator(Class::Live),
        world.coordinator(Class::Job),
    );
    let (a, b) = (world.transport(0), world.transport(1));
    let scheduler = world.scheduler.clone();

    // P saturates with comparisons: one runs, as one of its two permits is
    // kept for live work, two wait and the next is turned away.
    let (budget, _) = world.budget(&jobs, "p", "pj1").await;
    let comparison = joined(call(&jobs, budget, a.clone())).await.unwrap();
    let mut waiting_jobs = Vec::new();
    for run in ["pj2", "pj3"] {
        let (budget, _) = world.budget(&jobs, "p", run).await;
        waiting_jobs.push(call(&jobs, budget, a.clone()));
        until(|| scheduler.snapshot().queued_jobs == waiting_jobs.len()).await;
    }
    let (budget, _) = world.budget(&jobs, "p", "pj4").await;
    let overflow = joined(call(&jobs, budget, a.clone())).await;
    assert_eq!(code(overflow), ErrorCode::Capacity);
    assert_eq!(world.sends(), 1);

    // Q's live calls get a turn at once, ahead of P's queued comparisons.
    let mut q = Vec::new();
    for run in ["q1", "q2"] {
        let (budget, _) = world.budget(&live, "q", run).await;
        q.push(joined(call(&live, budget, a.clone())).await.unwrap());
    }
    // Provider m0 is now full; R fills the last global permit on m1.
    let (budget, _) = world.budget(&live, "r", "r1").await;
    let r = joined(call(&live, budget, b.clone())).await.unwrap();
    let (budget, _) = world.budget(&live, "r", "r2").await;
    let r_waits = call(&live, budget, b.clone());
    until(|| scheduler.snapshot().queued_live == 1).await;
    let (budget, _) = world.budget(&live, "p", "p1").await;
    let p_waits = call(&live, budget, a.clone());
    until(|| scheduler.snapshot().queued_live == 2).await;
    let (budget, _) = world.budget(&live, "p", "p2").await;
    let overflow = joined(call(&live, budget, a.clone())).await;
    assert_eq!(code(overflow), ErrorCode::Capacity);
    let full = scheduler.snapshot();
    assert_eq!((full.running, full.running_jobs, world.sends()), (4, 1, 4));

    // Projects take turns: R was served last, so P is next, and its live call
    // goes before its own older comparisons.
    let mut q = q.into_iter();
    finish(q.next().unwrap()).await;
    let p = joined(p_waits).await.unwrap();
    assert_eq!(scheduler.snapshot().queued_jobs, 2);
    assert!(!r_waits.is_finished());
    for attempt in q.chain([r, p, comparison]) {
        finish(attempt).await;
    }
    finish(joined(r_waits).await.unwrap()).await;
    for waiting in waiting_jobs {
        finish(joined(waiting).await.unwrap()).await;
    }

    let seen = scheduler.snapshot();
    assert_eq!(live_counters(seen), [0; 5]);
    assert_eq!(
        (seen.peak_running, seen.peak_project, seen.peak_provider),
        (4, 2, 3)
    );
    assert_eq!((seen.peak_queued_live, seen.peak_queued_jobs), (1, 2));
    assert_eq!((seen.overloaded, world.sends()), (2, 8));
}

/// Holds the only writer until the sender is used or dropped.
fn block(store: &Arc<SqliteStore>) -> (oneshot::Sender<()>, JoinHandle<Result<(), StoreError>>) {
    let (release, released) = oneshot::channel::<()>();
    let store = store.clone();
    let writing = tokio::spawn(async move {
        store
            .write(move |_| {
                Box::pin(async move {
                    let _ = released.await;
                    Ok(())
                })
            })
            .await
    });
    (release, writing)
}

#[tokio::test]
async fn test_j02_2() {
    let hand = FakeClock::new();
    let clock: Arc<dyn Clock> = Arc::new(Dated(hand.clone()));
    let limits = Limits {
        global: 2,
        project: 2,
        provider: 2,
        live_wait: Duration::from_secs(600),
        chunk_bytes: 64,
        buffered_bytes: 256,
        ..Limits::default()
    };
    let mocks = vec![mock(stream(), clock.clone()).await];
    let world = world(clock, limits, 5_000, mocks).await;
    let coordinator = world.coordinator(Class::Live);
    let transport = world.transport(0);
    let scheduler = world.scheduler.clone();
    let sender = route(&world);

    // A browser stream that is not read holds its permit and a bounded buffer.
    let mut paused = within(streamed(&sender, "p", "trc_paused")).await.unwrap();
    // Full: the next piece of at most 64 bytes does not fit.
    until(|| scheduler.snapshot().buffered_bytes > 256 - 64).await;

    let mut budgets = Vec::new();
    for run in ["a", "b", "c"] {
        budgets.push(world.budget(&coordinator, "p", run).await);
    }

    // With the writer blocked, one call holds the other permit and waits for
    // its reservation; two wait for a permit. All expire and none is sent.
    let (release, writing) = block(&world.store);
    until(|| world.store.stats().queued == 0).await;
    let mut pending = Vec::new();
    for (budget, _) in budgets {
        pending.push(call(&coordinator, budget, transport.clone()));
    }
    until(|| world.store.stats().queued == 1 && scheduler.snapshot().queued_live == 2).await;
    hand.advance_to(6_000);
    release.send(()).unwrap();
    joined(writing).await.unwrap();
    for task in pending {
        assert_eq!(code(joined(task).await), ErrorCode::Deadline);
    }
    assert_eq!(world.sends(), 1);

    // The paused stream expired too. What it left buffered comes in pieces
    // within the chunk limit.
    while let std::task::Poll::Ready(Some(Ok(piece))) =
        std::future::poll_fn(|cx| std::task::Poll::Ready(paused.poll_chunk(cx))).await
    {
        assert!(piece.len() <= 64);
    }
    drop(paused);
    until(|| scheduler.snapshot().buffered_bytes == 0).await;

    // A writer too far behind to record a cost takes on no paid work.
    let (refused_run, _) = world.budget(&coordinator, "p", "refused").await;
    let (release, writing) = block(&world.store);
    until(|| world.store.stats().queued == 0).await;
    let half = world.store.stats().queue_limit / 2;
    let behind: Vec<_> = (0..half)
        .map(|_| {
            let store = world.store.clone();
            tokio::spawn(async move {
                let write = store.write(|_| Box::pin(async { Ok::<(), StoreError>(()) }));
                write.await
            })
        })
        .collect();
    // The writes of earlier calls may be waiting too.
    until(|| world.store.stats().queued >= half).await;
    assert!(!world.store.can_record());
    let refused = joined(call(&coordinator, refused_run, transport.clone())).await;
    assert_eq!(code(refused), ErrorCode::StoreUnavailable);
    release.send(()).unwrap();
    joined(writing).await.unwrap();
    for task in behind {
        joined(task).await.unwrap();
    }
    assert_eq!(world.sends(), 1);

    // Cancelled calls, queued or not, and a stream its browser left give
    // everything back.
    let paused = within(streamed(&sender, "p", "trc_left")).await.unwrap();
    until(|| scheduler.snapshot().buffered_bytes > 256 - 64).await;
    let mut held = Vec::new();
    for run in ["d", "e", "f"] {
        held.push(world.budget(&coordinator, "p", run).await);
    }
    let mut pending = Vec::new();
    let mut cancels = vec![];
    let (release, writing) = block(&world.store);
    until(|| world.store.stats().queued == 0).await;
    for (budget, cancel) in held {
        pending.push(call(&coordinator, budget, transport.clone()));
        cancels.push(cancel);
    }
    until(|| scheduler.snapshot().queued_live == 2).await;
    cancels.iter().for_each(CancellationToken::cancel);
    release.send(()).unwrap();
    joined(writing).await.unwrap();
    for task in pending {
        assert_eq!(code(joined(task).await), ErrorCode::Cancelled);
    }
    drop(paused);
    within(sender.drain()).await;

    let seen = scheduler.snapshot();
    assert_eq!(live_counters(seen), [0; 5]);
    assert!((193..=256).contains(&seen.peak_buffered_bytes));
    assert_eq!(world.store.stats().queued, 0);
    assert_eq!(world.sends(), 2);
}

#[derive(Deserialize)]
struct Profile {
    seed: u64,
    warm_up: usize,
    operations: usize,
    clients: usize,
    mix_percent: Mix,
    limits: LoadLimits,
    slow_reader_pause_ms: u64,
    retry_after_ms: u64,
}

#[derive(Deserialize)]
struct Mix {
    live: u64,
    comparison: u64,
    slow_stream: u64,
    throttled: u64,
}

#[derive(Deserialize)]
struct LoadLimits {
    global: usize,
    project: usize,
    provider: usize,
    live_reserve: usize,
    queued_live: usize,
    queued_jobs: usize,
    grace_ms: u64,
    chunk_bytes: usize,
    buffered_bytes: usize,
}

/// A xorshift generator: the same seed gives the same mix.
fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// The ID of every dispatched attempt.
async fn dispatched(store: &SqliteStore) -> Vec<String> {
    let rows = sqlx::query("SELECT id FROM attempts WHERE dispatched_at IS NOT NULL ORDER BY id")
        .fetch_all(store.reader())
        .await
        .unwrap();
    rows.iter().map(|row| row.get(0)).collect()
}

/// The highest resident memory of this process, where the system says.
fn peak_memory_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

async fn timed(work: impl Future<Output = ()>) -> Duration {
    let started = Instant::now();
    work.await;
    started.elapsed()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_j02_3() {
    let profile: Profile = serde_json::from_str(PROFILE).unwrap();
    let bounds = &profile.limits;
    let limits = Limits {
        global: bounds.global,
        project: bounds.project,
        provider: bounds.provider,
        live_reserve: bounds.live_reserve,
        queued_live: bounds.queued_live,
        queued_jobs: bounds.queued_jobs,
        grace: Duration::from_millis(bounds.grace_ms),
        chunk_bytes: bounds.chunk_bytes,
        buffered_bytes: bounds.buffered_bytes,
        ..Limits::default()
    };
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let limited = |retry_after_ms: u64| {
        json!({ "response": { "status": 429,
            "headers": { "retry-after-ms": retry_after_ms.to_string() },
            "chunks": [{ "text": "{}" }] } })
    };
    let throttled = json!([limited(profile.retry_after_ms), answer()[0]]);
    let mocks = vec![
        mock(stream(), clock.clone()).await,
        mock(answer(), clock.clone()).await,
        mock(throttled, clock.clone()).await,
        mock(json!([{ "fault": "stall" }]), clock.clone()).await,
        mock(json!([limited(120_000)]), clock.clone()).await,
    ];
    let world = world(clock, limits, 600_000, mocks).await;
    let (live, jobs) = (
        world.coordinator(Class::Live),
        world.coordinator(Class::Job),
    );
    let scheduler = world.scheduler.clone();
    let sender = route(&world);

    // The fixed load: `clients` at a time, warm-up left out of the timings.
    let mut random = profile.seed;
    let mix = &profile.mix_percent;
    let pause = Duration::from_millis(profile.slow_reader_pause_ms);
    let mut running = tokio::task::JoinSet::new();
    let mut latencies = Vec::new();
    let mut counts = [0usize; 4];
    for operation in 0..profile.warm_up + profile.operations {
        if running.len() == profile.clients {
            let done: (bool, Duration) = within(running.join_next()).await.unwrap().unwrap();
            latencies.extend(done.0.then_some(done.1));
        }
        let name = if next(&mut random).is_multiple_of(2) {
            "p"
        } else {
            "q"
        };
        let pick = next(&mut random) % 100;
        let measured = operation >= profile.warm_up;
        let run = format!("load{operation}");
        if (mix.live + mix.comparison..mix.live + mix.comparison + mix.slow_stream).contains(&pick)
        {
            counts[2] += 1;
            let sender = sender.clone();
            let work = async move {
                let trace = format!("trc_{run}");
                let mut body = streamed(&sender, name, &trace).await.unwrap();
                while let Some(piece) = body.chunk().await {
                    piece.unwrap();
                    tokio::time::sleep(pause).await;
                }
            };
            running.spawn(async move { (measured, timed(work).await) });
            continue;
        }
        let (kind, coordinator, mock) = match pick {
            p if p < mix.live => (0, &live, 1),
            p if p < mix.live + mix.comparison => (1, &jobs, 1),
            p if p >= 100 - mix.throttled => (3, &live, 2),
            _ => unreachable!("slow streams were taken above"),
        };
        counts[kind] += 1;
        let (budget, _) = world.budget(coordinator, name, &run).await;
        let task = call(coordinator, budget, world.transport(mock));
        let work = async move { finish(task.await.unwrap().unwrap()).await };
        running.spawn(async move { (measured, timed(work).await) });
    }
    while let Some(done) = within(running.join_next()).await {
        let (measured, latency) = done.unwrap();
        latencies.extend(measured.then_some(latency));
    }
    latencies.sort_unstable();
    assert_eq!(latencies.len(), profile.operations);
    let percentile = |p: usize| latencies[(latencies.len() - 1) * p / 100].as_micros();

    // Shut down with every kind of work open in both projects: a retry that is
    // waiting, calls the provider never answers, unread streams and a queue.
    let (budget, _) = world.budget(&live, "q", "retrying").await;
    let retrying = call(&live, budget, world.transport(4));
    until(|| world.mocks[4].1.sends() == 1 && scheduler.snapshot().running == 0).await;
    let unread = [
        within(streamed(&sender, "p", "trc_unread_p"))
            .await
            .unwrap(),
        within(streamed(&sender, "q", "trc_unread_q"))
            .await
            .unwrap(),
    ];
    let mut open = Vec::new();
    for (i, name) in ["p", "q", "p", "q", "p", "q"].into_iter().enumerate() {
        let coordinator = if i < 4 { &live } else { &jobs };
        let (budget, _) = world.budget(coordinator, name, &format!("open{i}")).await;
        open.push(call(coordinator, budget, world.transport(3)));
    }
    until(|| world.mocks[3].1.sends() == 6).await;
    let mut queued = Vec::new();
    for (i, name) in ["p", "q", "p"].into_iter().enumerate() {
        let (budget, _) = world.budget(&live, name, &format!("queued{i}")).await;
        queued.push(call(&live, budget, world.transport(1)));
    }
    until(|| scheduler.snapshot().queued_live == 3).await;
    let sent_before = world.sends();
    let (after, _) = world.budget(&live, "p", "after_close").await;

    assert!(!within(scheduler.shutdown()).await, "nothing was cancelled");
    for task in open.into_iter().chain([retrying]) {
        assert_eq!(code(joined(task).await), ErrorCode::Cancelled);
    }
    for task in queued {
        assert_eq!(code(joined(task).await), ErrorCode::Capacity);
    }
    drop(unread);
    let new = joined(call(&live, after, world.transport(1))).await;
    assert!(matches!(
        code(new),
        ErrorCode::Capacity | ErrorCode::Cancelled
    ));
    within(sender.drain()).await;
    within(live.drain()).await;
    within(jobs.drain()).await;
    assert_eq!(world.sends(), sent_before);
    let seen = scheduler.snapshot();
    assert_eq!(live_counters(seen), [0; 5]);
    assert!(seen.peak_running <= bounds.global);
    assert!(seen.peak_project <= bounds.project);
    assert!(seen.peak_provider <= bounds.provider);
    assert!(seen.peak_queued_live <= bounds.queued_live);
    assert!(seen.peak_queued_jobs <= bounds.queued_jobs);
    assert!(seen.peak_buffered_bytes <= bounds.buffered_bytes);
    // Restart: the same dispatches, each sent once, with their cost still held.
    let before = dispatched(&world.store).await;
    assert_eq!(before.len() as u64, sent_before);
    let distinct: BTreeSet<&String> = before.iter().collect();
    assert_eq!(distinct.len(), before.len());
    let mut held = Vec::new();
    for name in ["p", "q"] {
        let balance = world.ledger.balance(project(name), LimitScope::Project);
        held.push(balance.await.unwrap().unresolved);
    }
    let writer = world.store.stats();
    let World {
        clock,
        store,
        ledger,
        directory,
        mocks,
        ..
    } = world;
    drop((sender, live, jobs, ledger));
    let store = Arc::into_inner(store).expect("no task kept the store");
    store.close().await;
    let data = directory.path().join("data");
    let store = Arc::new(SqliteStore::open(&data, clock.clone()).await.unwrap());
    let ledger = Ledger::open(store.clone(), clock).await.unwrap();
    assert_eq!(dispatched(&store).await, before);
    assert_eq!(mocks.iter().map(|m| m.1.sends()).sum::<u64>(), sent_before);
    for (name, held) in ["p", "q"].into_iter().zip(held) {
        let balance = ledger.balance(project(name), LimitScope::Project);
        assert_eq!(balance.await.unwrap().unresolved, held);
        assert!(held > Usd::default());
    }

    println!(
        "j02 load: seed {}, warm-up {}, operations {} (live {}, comparison {}, slow stream {}, \
         throttled {}), {} clients, {} {} with {} cpus, {} build\n\
         latency p50 {} us, p95 {} us; peak memory {:?} KiB\n\
         peaks: running {}/{}, project {}/{}, provider {}/{}, live queue {}/{}, job queue {}/{}, \
         buffered bytes {}/{}, writer queue {}/{}; WAL pending {} bytes",
        profile.seed,
        profile.warm_up,
        profile.operations,
        counts[0],
        counts[1],
        counts[2],
        counts[3],
        profile.clients,
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(0, usize::from),
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        percentile(50),
        percentile(95),
        peak_memory_kib(),
        seen.peak_running,
        bounds.global,
        seen.peak_project,
        bounds.project,
        seen.peak_provider,
        bounds.provider,
        seen.peak_queued_live,
        bounds.queued_live,
        seen.peak_queued_jobs,
        bounds.queued_jobs,
        seen.peak_buffered_bytes,
        bounds.buffered_bytes,
        writer.peak_queued,
        writer.queue_limit,
        writer.wal_pending_bytes,
    );
}
