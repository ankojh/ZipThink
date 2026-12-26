//! J03: operating figures and alerts, against a local mock only. `test_j03_2`
//! is `apps/web/e2e/operations.spec.ts`.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use serde_json::{Value, json};
use sqlx::Row;
use tempfile::TempDir;
use tokio::sync::oneshot;
use zipthink_accounting::{Evidence, Ledger, RateSheet, Receipt, Reservation};
use zipthink_core::{
    Admission, Clock, EndpointId, Fingerprint, InstallationConfig, Limit, LimitScope,
    NativeEnvelope, PrincipalId, ProjectId, Protocol, RunId, RunStore, StoreError, TaskId, TraceId,
    builtin_registry, config::DEFAULT_DATA_CLASS, policy::Usd,
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::{CancellationToken, Transport, header::HeaderMap};
use zipthink_runtime::{
    Call, Class, Coordinator, Kind, Latency, Limits, Metric, RunSpec, Scheduler,
};
use zipthink_server::{
    Authenticator, Controls, ControlsParts, Gateway, MESSAGES_PATH, Messages, MessagesParts,
    Operations, OperationsParts, Planner, Shutdown, SystemClock, bind, control_api,
    messages_routes, metrics_routes,
};
use zipthink_store::{ContentError, ContentStore, Persistence, SqliteStore, resolve};
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const KEY: &str = "zt-test-project-key-0123456789";
const PRICES: &str = r#"{"version":"synthetic-both","synthetic":true,"rows":[
    {"connection":"mock","model":"mock-small","currency":"USD","tier":"standard","location":"global","effective_from":"2026-01-01","per_mtok":{"input":"2","cache_read":"1","cache_write":"3","output":"5"}},
    {"connection":"mock","model":"mock-small","currency":"USD","tier":"standard","location":"us","effective_from":"2026-01-01","per_mtok":{"input":"2","cache_read":"1","cache_write":"3","output":"5"}}]}"#;
const SECRET: &str = "the launch code is heron-7";

fn project() -> ProjectId {
    ProjectId::new("prj_test").unwrap()
}

/// An answer that reports its usage, so that its cost is known.
fn known() -> Value {
    let body = json!({"type": "message", "role": "assistant",
        "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn",
        "usage": {"input_tokens": 7, "output_tokens": 7,
            "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}});
    json!({"headers": {"content-type": "application/json"}, "chunks": [{"text": body.to_string()}]})
}

/// An answer whose usage is lost: its cost stays unknown.
fn unknown() -> Value {
    let body = json!({"type": "message", "role": "assistant",
        "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn"});
    json!({"headers": {"content-type": "application/json"}, "chunks": [{"text": body.to_string()}]})
}

fn limited() -> Value {
    json!({"status": 429, "headers": {"retry-after-ms": "0"}, "chunks": [{"text": "{}"}]})
}

struct Harness {
    addr: String,
    operations: Arc<Operations>,
    scheduler: Scheduler,
    store: Arc<SqliteStore>,
    content: Arc<ContentStore>,
    ledger: Ledger,
    config: InstallationConfig,
    /// Measures the alert windows only.
    clock: FakeClock,
    _upstream: MockServer,
    _directory: TempDir,
}

/// A gateway over a mock that answers once with each of `replies`, in order.
/// `allowed` is the one connection the privacy policy lets requests go to.
async fn harness(replies: Vec<Value>, limits: Limits, export: bool, allowed: &str) -> Harness {
    let steps: Vec<Value> = replies
        .into_iter()
        .enumerate()
        .map(|(i, response)| {
            json!({"id": format!("s{i}"), "method": "POST", "path": "/v1/messages",
                "response": response})
        })
        .collect();
    let scenario = json!({"version": 1, "name": "j03", "steps": steps});
    let scenario: Scenario = serde_json::from_value(scenario).unwrap();
    let script = Script::new(scenario).unwrap();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let address = SocketAddr::from(([127, 0, 0, 1], 0));
    let upstream = MockServer::bind(
        script,
        Arc::new(zipthink_fixtures::SystemClock::default()),
        address,
    )
    .await
    .unwrap();
    let yaml = format!(
        "version: 1\nproject: prj_test\nselected: mock\nconnections:\n  - alias: mock\n    \
         provider: mock\n    base_url: \"http://{}\"\n    auth: {{kind: none}}\n    \
         models: [mock-small]\n  - alias: elsewhere\n    provider: mock\n    base_url: \"http://127.0.0.1:9\"\n    auth: {{kind: none}}\n    models: [mock-small]\npolicy:\n  version: 1\n  mode: active\n  limits:\n    \
         max_extra_calls: 2\n    deadline_ms: 30000\n    max_spend_usd: \"1\"\n  privacy:\n    \
         allowed_connections: [{allowed}]\n",
        upstream.addr()
    );
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let policy = config.effective_policy().policy().clone();
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let Ok(Persistence::Metadata(store, content)) =
        resolve(&policy, &data, None, clock.clone()).await
    else {
        panic!("expected metadata storage")
    };
    let ledger = Ledger::open(store.clone(), clock.clone()).await.unwrap();
    let cap = Limit::Cap(Usd::from_nanos(1_000_000_000).unwrap());
    ledger
        .set_limit(project(), LimitScope::Project, cap)
        .await
        .unwrap();
    let planner = Planner::new(
        &config,
        builtin_registry().unwrap(),
        RateSheet::parse(PRICES).unwrap(),
        "mock",
        clock.clone(),
    )
    .unwrap();
    let controls = Controls::open(ControlsParts {
        project: project(),
        policy: config.effective_policy().clone(),
        planner,
        store: Some(store.clone()),
        clock: clock.clone(),
    })
    .await;
    let controls = Arc::new(controls.with_operations(|_| {
        [
            zipthink_core::Operation::Run,
            zipthink_core::Operation::Bypass,
        ]
        .into()
    }));
    let scheduler = Scheduler::new(clock.clone(), limits);
    let transport = Transport::new(config.connection("mock").unwrap(), Arc::new(|_| None));
    let messages = Messages::controlled(
        MessagesParts {
            coordinator: Coordinator::new(clock.clone(), Some(ledger.clone()))
                .with_scheduler(scheduler.clone(), Class::Live),
            store: store.clone(),
            capture: None,
            transport: Some(transport.unwrap()),
            provider: "mock".into(),
            prices: RateSheet::parse(PRICES).unwrap(),
            price_connection: "mock".into(),
            policy,
            registry: builtin_registry().unwrap(),
            sink: None,
            clock,
        },
        controls.clone(),
    );
    let fake = FakeClock::new();
    let operations = Operations::new(OperationsParts {
        project: project(),
        scheduler: scheduler.clone(),
        store: Some(store.clone()),
        ledger: Some(ledger.clone()),
        content: Some(content.clone()),
        controls: controls.clone(),
        clock: Arc::new(fake.clone()),
        ready: true,
        export,
    });
    let auth = Authenticator::new(project(), Arc::new(FakeClock::new()));
    let auth = Arc::new(auth.with_project_key(KEY).unwrap());
    let listener = bind(address).await.unwrap();
    let addr = listener.addr().to_string();
    let gateway = Gateway::new(auth)
        .ready(true)
        .native_routes(messages_routes(messages))
        .local_routes(control_api(controls).merge(metrics_routes(operations.clone())));
    tokio::spawn(gateway.serve(listener, Shutdown::new()));
    Harness {
        addr,
        operations,
        scheduler,
        store,
        content,
        ledger,
        config,
        clock: fake,
        _upstream: upstream,
        _directory: directory,
    }
}

impl Harness {
    async fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, String) {
        let mut all = vec![("x-api-key", KEY), ("content-type", "application/json")];
        all.extend_from_slice(headers);
        within(async {
            let mut client =
                LoopbackClient::send_with(&self.addr, method, path, &all, body.as_bytes())
                    .await
                    .unwrap();
            let mut bytes = Vec::new();
            while let Some(chunk) = client.chunk().await.unwrap() {
                bytes.extend(chunk);
            }
            (client.status(), String::from_utf8(bytes).unwrap())
        })
        .await
    }

    async fn post(&self, headers: &[(&str, &str)]) -> (u16, String) {
        let body = json!({"model": "mock-small", "max_tokens": 64,
            "messages": [{"role": "user", "content": SECRET}]});
        let mut all = vec![("anthropic-version", "2023-06-01")];
        all.extend_from_slice(headers);
        self.request("POST", MESSAGES_PATH, &all, &body.to_string())
            .await
    }

    /// One run through the runtime, as jobs make them: unlike the live route it
    /// may repeat a call the provider rate limited.
    async fn run_with_retry(&self, clock: Arc<dyn Clock>) {
        let run = RunId::new("run_retry").unwrap();
        let trace = TraceId::new("trc_retry").unwrap();
        self.store
            .admit(Admission {
                project_id: project(),
                principal_id: PrincipalId::new("u").unwrap(),
                session_id: None,
                task_id: TaskId::new("task_retry").unwrap(),
                resumes_task: false,
                run_id: run.clone(),
                trace_id: trace.clone(),
                endpoint: EndpointId::new("v1.messages").unwrap(),
                key: None,
                fingerprint: Fingerprint::of(&[]),
            })
            .await
            .unwrap();
        let coordinator = Coordinator::new(clock, Some(self.ledger.clone()))
            .with_scheduler(self.scheduler.clone(), Class::Live);
        let spec = RunSpec {
            project: project(),
            run,
            job: None,
            trace,
        };
        let policy = self.config.effective_policy().policy().clone();
        let cancel = CancellationToken::new();
        let budget = coordinator.budget(spec, Arc::new(policy), &cancel).unwrap();
        let transport =
            Transport::new(self.config.connection("mock").unwrap(), Arc::new(|_| None)).unwrap();
        let body = br#"{"model":"mock-small","max_tokens":64,"messages":[]}"#;
        let native = NativeEnvelope::parse(Protocol::AnthropicMessages, body.to_vec()).unwrap();
        let bound = Ok(Reservation {
            amount: Usd::from_nanos(1_000).unwrap(),
            currency: "USD".into(),
            rate_version: "test".into(),
        });
        let headers = HeaderMap::new();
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
        let attempt = within(coordinator.dispatch(&budget, call)).await;
        let attempt = attempt.ok().unwrap();
        let receipt = Evidence::Receipt(Receipt {
            source_id: attempt.id().as_str().to_owned(),
            currency: "USD".into(),
            amount: Usd::from_nanos(100).unwrap(),
        });
        within(attempt.finish(Some(receipt))).await.unwrap();
        within(coordinator.drain()).await;
    }

    async fn attempts(&self, only: &str) -> u64 {
        let sql = "SELECT COUNT(*) AS n FROM attempts WHERE ?1 IN ('', state)";
        let row = sqlx::query(sql).bind(only).fetch_one(self.store.reader());
        let n: i64 = row.await.unwrap().get("n");
        n as u64
    }

    /// The alert changes at `seconds` on the alert clock.
    async fn at(&self, seconds: u64) -> Vec<(&'static str, bool)> {
        self.clock.advance_to(seconds * 1000);
        let changes = self.operations.evaluate().await;
        changes.iter().map(|c| (c.name, c.firing)).collect()
    }
}

#[tokio::test]
async fn test_j03_1() {
    const MORE: usize = 1_000;
    // Run A takes one attempt. Run B is rate limited, which leaves that
    // charge unresolved, and is answered on a retry.
    let mut replies = vec![known(), limited(), known()];
    replies.extend(std::iter::repeat_with(known).take(MORE));
    let h = harness(replies, Limits::default(), true, "mock").await;
    let (status, text) = h.post(&[]).await;
    assert_eq!(status, 200, "{text}");
    h.run_with_retry(Arc::new(SystemClock::default())).await;
    let meter = h.scheduler.meter();
    let counts = meter.counts();
    // Requests are what the live routes admit and finish; calls and retries are
    // counted whoever makes them.
    assert_eq!(counts.total(Metric::RunsAdmitted), 1);
    assert_eq!(counts.total(Metric::RunsFinished), 1);
    assert_eq!(counts.total(Metric::Retries), 1);
    assert_eq!(counts.total(Metric::Attempts), 3);
    assert_eq!(counts.total(Metric::AttemptsFinished), 3);
    assert_eq!(h.attempts("").await, 3);

    // What the operator sees is what the ledger holds, with exposure apart
    // from confirmed cost.
    let seen = h.operations.snapshot().await;
    let balance = h.ledger.balance(project(), LimitScope::Project);
    let balance = balance.await.unwrap();
    let (spend, held) = (seen.spend.unwrap(), seen.held.unwrap());
    assert_eq!(spend.confirmed_nanousd, balance.paid);
    assert_eq!(held.unknown_nanousd, balance.unresolved);
    assert!(u64::from(balance.paid) > 0 && u64::from(balance.unresolved) > 0);
    assert_eq!(held.unknown_attempts, 1);
    assert_eq!(seen.attempts.unresolved, h.attempts("unresolved").await);
    assert_eq!(seen.attempts.settled, h.attempts("completed").await);
    assert_eq!(seen.attempts.dispatched, 3);
    for latency in Latency::ALL {
        let key = (latency, "anthropic_messages");
        assert!(counts.latency[&key].count >= 1, "{latency:?}");
    }
    assert!(
        counts
            .series
            .keys()
            .all(|series| series.protocol == "anthropic_messages")
    );

    let series = counts.series.len();
    for n in 0..MORE {
        let id = format!("synthetic-request-{n}");
        let (status, text) = h
            .post(&[("x-zipthink-session", &id), ("x-zipthink-task", &id)])
            .await;
        assert_eq!(status, 200, "{text}");
    }
    let counts = meter.counts();
    assert_eq!(counts.total(Metric::RunsAdmitted), 1 + MORE as u64);
    assert_eq!(counts.series.len(), series);
    assert_eq!(counts.total(Metric::Attempts), h.attempts("").await);
    let (status, text) = h.request("GET", "/zipthink/v1/metrics", &[], "").await;
    assert_eq!(status, 200, "{text}");
    assert!(text.contains("zipthink_attempts_total{"), "{text}");
    for absent in [
        "synthetic-request",
        "prj_test",
        "trc_",
        "run_",
        "heron",
        KEY,
    ] {
        assert!(!text.contains(absent), "{absent}");
    }
}

#[tokio::test]
async fn test_j03_3() {
    // The limits an operator sets: absent keeps the defaults, zero is refused.
    let example = include_str!("../../../config/example.yaml");
    let set = |limits: &str| InstallationConfig::from_yaml(format!("{example}{limits}").as_bytes());
    assert!(set("limits: {global: 0}\n").is_err());
    assert!(set("limits: {project: 65}\n").is_err());
    let config = set("limits: {global: 1, project: 1, provider: 1}\n").unwrap();
    let mut limits = Limits::default();
    assert_eq!(set("").unwrap().limits.global, None);
    limits.global = config.limits.global.unwrap();
    limits.project = config.limits.project.unwrap();
    limits.provider = config.limits.provider.unwrap();
    // Export is off unless it is asked for.
    assert!(!config.metrics_export);

    let mut replies = vec![unknown(), unknown(), unknown()];
    replies.push(known());
    let h = harness(replies, limits, false, "mock").await;
    assert_eq!(h.at(0).await, []);

    // Deletion backlog: one alert after one whole window, then recovery.
    h.store
        .write(|c| {
            Box::pin(async move {
                for n in 0..5 {
                    sqlx::query(
                        "INSERT INTO content_purges (project_id, run_id, kind, ref, version) \
                         VALUES ('prj_test', ?1, 'ciphertext', 'input', 1)",
                    )
                    .bind(format!("gone{n}"))
                    .execute(&mut *c)
                    .await
                    .map_err(|_| StoreError::Unavailable)?;
                }
                Ok::<_, StoreError>(())
            })
        })
        .await
        .unwrap();
    assert_eq!(h.at(10).await, []);
    assert_eq!(h.at(909).await, []);
    assert_eq!(h.at(910).await, [("stuck_cleanup", true)]);
    assert_eq!(h.at(920).await, []);
    let removed: Result<u32, ContentError> = h.content.cleanup(100).await;
    assert_eq!(removed.unwrap(), 5);
    assert_eq!(h.at(930).await, [("stuck_cleanup", false)]);

    // Throttling: eight calls wait behind the one connection.
    let project = project();
    let hour = Duration::from_secs(3_600);
    let admit = |scheduler: Scheduler| {
        let project = project.clone();
        async move { scheduler.admit(&project, "mock", Class::Job, hour).await }
    };
    let open = admit(h.scheduler.clone()).await.ok().unwrap();
    let waiting: Vec<_> = (0..8)
        .map(|_| tokio::spawn(admit(h.scheduler.clone())))
        .collect();
    within(async {
        while h.scheduler.snapshot().queued_jobs < 8 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(h.at(940).await, []);
    assert_eq!(h.at(1000).await, [("throttling", true)]);
    drop(open);
    for waiting in waiting {
        drop(within(waiting).await.unwrap());
    }
    assert_eq!(h.at(1010).await, [("throttling", false)]);

    // Database pressure: the writer is stuck and its queue fills.
    let (release, released) = oneshot::channel::<()>();
    let store = h.store.clone();
    let stuck = tokio::spawn(async move {
        let held = store.write(|_| {
            Box::pin(async move {
                let _ = released.await;
                Ok::<_, StoreError>(())
            })
        });
        held.await
    });
    let writes: Vec<_> = (0..h.store.stats().queue_limit / 2)
        .map(|_| {
            let store = h.store.clone();
            tokio::spawn(async move {
                let nothing = store.write(|_| Box::pin(async { Ok::<_, StoreError>(()) }));
                nothing.await
            })
        })
        .collect();
    within(async {
        while h.store.can_record() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(h.at(1020).await, []);
    assert_eq!(h.at(1080).await, [("database_pressure", true)]);
    release.send(()).unwrap();
    within(stuck).await.unwrap().unwrap();
    for write in writes {
        within(write).await.unwrap().unwrap();
    }
    assert_eq!(h.at(1090).await, [("database_pressure", false)]);

    // Unknown spend grows within a window, then stops.
    for _ in 0..3 {
        assert_eq!(h.post(&[]).await.0, 200);
    }
    assert_eq!(h.at(1100).await, [("unknown_spend", true)]);
    assert_eq!(h.at(1200).await, []);
    assert_eq!(h.at(1701).await, [("unknown_spend", false)]);

    // Policy errors: the privacy policy does not allow the selected connection.
    let denied = harness(Vec::new(), limits, false, "elsewhere").await;
    assert_eq!(denied.at(0).await, []);
    for _ in 0..10 {
        assert_eq!(denied.post(&[]).await.0, 403);
    }
    assert_eq!(denied.at(10).await, [("policy_errors", true)]);
    assert_eq!(denied.at(700).await, [("policy_errors", false)]);

    // Export is off; health and the bypass switch still answer.
    assert_eq!(
        h.request("GET", "/zipthink/v1/metrics", &[], "").await.0,
        404
    );
    assert_eq!(h.request("GET", "/healthz", &[], "").await.0, 200);
    let change = r#"{"enabled":true,"reason_code":"cost_spike","revision":0}"#;
    let (status, text) = h.request("PUT", "/zipthink/v1/bypass", &[], change).await;
    assert_eq!(status, 200, "{text}");
    let seen = h.operations.snapshot().await;
    assert!(seen.bypass.enabled && seen.bypass.revision == 1 && !seen.export);
    assert_eq!(h.post(&[]).await.0, 200);
}
