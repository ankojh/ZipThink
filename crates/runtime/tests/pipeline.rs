//! G03: one combined run, its bounded recovery, repair and fallback, and every
//! way it can be stopped.

use std::{
    collections::BTreeSet,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::{Notify, Semaphore};
use zipthink_accounting::{Evidence, Ledger, Receipt, Reservation, Unbounded};
use zipthink_context::{Grant, Profile, Route, RunSources};
use zipthink_core::{
    ActionLog, ActionReport, Admission, AttemptId, BoxFuture, ByteRange, CONTEXT_REQUEST_FORMAT,
    EndpointId, Fingerprint, InstallationConfig, Limit, LimitScope, NativeActionId, NativeEnvelope,
    NewSource, Operation, PolicyV1, PrincipalId, ProjectId, Protocol, RunError, RunId, RunStore,
    Scope, SessionId, SourceCaller, SourceLimits, SourceMapping, SourceStore, TaskId, TraceId,
    config::DEFAULT_DATA_CLASS, policy::Alias, policy::Usd,
};
use zipthink_decision::*;
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::{CancellationToken, Transport, header::HeaderMap};
use zipthink_runtime::{
    Admitted, Call, Compressor, Coordinator, Event, FinalRoute, InputOptions, Kind, NoResult,
    Permit, PipelineResult, PipelineStep, Renderer, Reply, RunBudget, RunSpec, RunState, Second,
    Switch, Watch, run_pipeline, transition,
};
use zipthink_store::{Persistence, resolve};
use zipthink_test_support::{FakeClock, within};

const REQUEST: &str = include_str!("../../../fixtures/e2e/combined/request.json");
const CASES: &str = include_str!("../../../fixtures/e2e/combined/cases.json");
const CONSTRAINT: &str = "Do not restart the billing service.";
/// A sentence only the original and a recovery hold.
const EVIDENCE: &str = "the service address was blank";

fn project() -> ProjectId {
    ProjectId::new("p").unwrap()
}

fn price(_: &NativeEnvelope) -> Result<Reservation, Unbounded> {
    Ok(Reservation {
        amount: Usd::from_nanos(100).unwrap(),
        currency: "USD".into(),
        rate_version: "test".into(),
    })
}

fn settle(attempt: &AttemptId, status: u16, _: &[u8]) -> Option<Evidence> {
    (status == 200).then(|| {
        Evidence::Receipt(Receipt {
            source_id: attempt.as_str().into(),
            currency: "USD".into(),
            amount: Usd::from_nanos(10).unwrap(),
        })
    })
}

/// The scripted provider replies of one case.
fn replies(case: &str) -> Vec<Value> {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let names = cases["cases"][case].as_array().unwrap().iter();
    names
        .map(|name| {
            let reply = &cases["replies"][name.as_str().unwrap()];
            let part = match reply["refusal"].as_str() {
                Some(refusal) => json!({"type": "refusal", "refusal": refusal}),
                None => json!({"type": "output_text", "text": reply["text"]}),
            };
            let body = json!({"object": "response", "status": "completed",
                "output": [{"type": "message", "role": "assistant", "content": [part]}],
                "usage": {"input_tokens": 7, "output_tokens": 7}});
            json!({"status": reply["status"].as_u64().unwrap_or(200),
                "chunks": [{"text": body.to_string()}]})
        })
        .collect()
}

/// Parks the run when it enters `at`, until released.
struct Park {
    at: RunState,
    reached: Notify,
    release: Notify,
}

impl Park {
    fn at(at: RunState) -> Self {
        Self {
            at,
            reached: Notify::new(),
            release: Notify::new(),
        }
    }
}

impl Watch for Park {
    fn entered(&self, state: RunState) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if state == self.at {
                self.reached.notify_one();
                self.release.notified().await;
            }
        })
    }
}

struct Harness {
    coordinator: Coordinator,
    budget: RunBudget,
    script: Arc<Script>,
    transport: Transport,
    store: Arc<zipthink_store::SqliteStore>,
    caller: SourceCaller,
    actions: ActionReport,
    /// Every attempt that was marked for sending.
    dispatched: Arc<Mutex<BTreeSet<String>>>,
    /// One permit, held by the main connection's calls while they are open.
    queue: Arc<Semaphore>,
    _server: MockServer,
    _directory: TempDir,
}

struct Options {
    compressor: bool,
    delivery: Delivery,
    /// A tool call of the run that has no result yet.
    open_action: bool,
}

const COMBINED: Options = Options {
    compressor: true,
    delivery: Delivery::Buffered,
    open_action: false,
};

async fn harness(case: &str, options: &Options) -> Harness {
    let steps: Vec<Value> = replies(case)
        .iter()
        .enumerate()
        .map(|(i, response)| {
            json!({"id": format!("s{i}"), "method": "POST", "path": "/v1/responses",
                "response": response})
        })
        .collect();
    let scenario = json!({"version": 1, "name": "g03", "steps": steps});
    let scenario: Scenario = serde_json::from_value(scenario).unwrap();
    let script = Script::new(scenario).unwrap();
    script.record_requests();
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
    deadline_ms: 10000
    max_spend_usd: "1"
  privacy:
    allowed_connections: [mock]
"#,
        server.addr()
    );
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let transport = Transport::new(config.connection("mock").unwrap(), Arc::new(|_| None)).unwrap();
    let policy: PolicyV1 = config.effective_policy().policy().clone();
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let persistence = resolve(&policy, &data, None, store_clock.clone())
        .await
        .unwrap();
    let Persistence::Metadata(store, _) = persistence else {
        panic!("expected metadata")
    };
    let ledger = Ledger::open(store.clone(), store_clock).await.unwrap();
    let cap = Limit::Cap(Usd::from_nanos(1000).unwrap());
    ledger
        .set_limit(project(), LimitScope::Project, cap)
        .await
        .unwrap();
    let coordinator = Coordinator::new(Arc::new(clock), Some(ledger));
    let run = RunId::new("run_a").unwrap();
    let trace = TraceId::new("trc_a").unwrap();
    let principal = PrincipalId::new("u").unwrap();
    let session = Some(SessionId::new("ses_a").unwrap());
    store
        .admit(Admission {
            project_id: project(),
            principal_id: principal.clone(),
            session_id: session.clone(),
            task_id: TaskId::new("task_a").unwrap(),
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
        run: run.clone(),
        job: None,
        trace: trace.clone(),
    };
    let budget = coordinator
        .budget(spec, Arc::new(policy), &CancellationToken::new())
        .unwrap();
    let dispatched = Arc::new(Mutex::new(BTreeSet::new()));
    let seen = dispatched.clone();
    budget.gate_dispatch(Arc::new(move |_, attempt: AttemptId| {
        seen.lock().unwrap().insert(attempt.as_str().to_owned());
        Box::pin(async { Ok(()) })
    }));
    let scope = Scope {
        principal,
        project: project(),
        operations: BTreeSet::from([Operation::Run]),
    };
    let caller = SourceCaller::new(scope, session, run.clone(), Duration::from_secs(60));
    let mut log = ActionLog::new(project(), None);
    if options.open_action {
        log.request(0, NativeActionId::new("call_1").unwrap());
    }
    Harness {
        coordinator,
        budget,
        script,
        transport,
        store,
        caller,
        actions: log.report(run, trace),
        dispatched,
        queue: Arc::new(Semaphore::new(1)),
        _server: server,
        _directory: directory,
    }
}

fn request() -> NativeEnvelope {
    NativeEnvelope::parse(Protocol::OpenaiResponses, REQUEST.as_bytes().to_vec()).unwrap()
}

/// One combined run. `sources` receives a handle on the run's source store.
async fn run(
    h: &Harness,
    options: &Options,
    watch: Option<&dyn Watch>,
    sources: &mut Option<Arc<RunSources>>,
) -> PipelineResult {
    let native = request();
    let contract = ClientContract {
        strict_schema: Asked::No,
        json_only: Asked::No,
        executable_output: Asked::No,
        tools: Asked::No,
        versions: vec![1],
        audience: Audience::Human,
    };
    let destination = Alias::new("mock").unwrap();
    let grant = Grant {
        destinations: BTreeSet::from([destination.clone()]),
        attachments: BTreeSet::from([(0, None)]),
        ..Grant::default()
    };
    let guard = RunSources::open(
        Arc::new(FakeClock::new()),
        h.caller.clone(),
        SourceLimits::default(),
    );
    *sources = Some(guard.shared());
    let artifacts = Artifacts::new(ArtifactScope::of(&h.caller));
    let receipts = Receipts::new(project(), None);
    let headers = HeaderMap::new();
    let queue = h.queue.clone();
    let admit = move || -> BoxFuture<'static, Result<Permit, RunError>> {
        let queue = queue.clone();
        Box::pin(async move { Ok(Box::new(queue.acquire_owned().await.unwrap()) as Permit) })
    };
    let input = InputOptions {
        second: if options.compressor {
            let route = Route {
                connection: &destination,
                external: false,
                local_only: false,
            };
            Second::Brief(route, Profile::Labeled)
        } else {
            Second::None
        },
        ..InputOptions::default()
    };
    let step = PipelineStep {
        coordinator: &h.coordinator,
        budget: &h.budget,
        admitted: Admitted {
            input: options.compressor,
            output: true,
            fallback: true,
            reason: "selected".into(),
            model: "mock-small".into(),
            policy_revision: "policy-1".into(),
            rate_version: "test".into(),
            registry_revision: None,
        },
        native: &native,
        transport: &h.transport,
        headers: &headers,
        data_class: DEFAULT_DATA_CLASS,
        origin: None,
        actions: &h.actions,
        price: &price,
        admit: Some(&admit),
        settle: &settle,
        input,
        compressor: options.compressor.then_some(Compressor {
            transport: &h.transport,
            model: "mock-small",
            price: &price,
            settle: &settle,
        }),
        grant: &grant,
        recovery: Some(CONTEXT_REQUEST_FORMAT),
        task: Task::ExplainCiFailure,
        client: ClientOffer {
            contract: &contract,
            audience: "human",
            handoff_versions: &["1"],
            delivery: options.delivery,
        },
        destination: &destination,
        receipts: &receipts,
        artifacts: &artifacts,
        template: TemplateId {
            form: Form::Short,
            revision: LATEST_REVISION,
        },
        renderer: Some(Renderer {
            transport: &h.transport,
            model: "mock-small",
            price: &price,
            settle: &settle,
        }),
        sources: guard,
        caller: &h.caller,
        watch,
    };
    within(run_pipeline(step)).await
}

fn sent(h: &Harness, call: usize) -> String {
    String::from_utf8(h.script.requests()[call].body.clone()).unwrap()
}

/// Whether the run's sources still take or give anything.
async fn revoked(h: &Harness, sources: &RunSources) -> bool {
    let allowed = SourceMapping {
        source: "late".into(),
        revision: 1,
        ranges: vec![ByteRange::new(0, 4)],
    };
    let destinations = BTreeSet::from([Alias::new("mock").unwrap()]);
    let source = NewSource {
        allowed: &allowed,
        text: "late",
        destinations: &destinations,
    };
    sources.put(&h.caller, source).await.is_err()
}

/// The attempts the ledger counts as sent are exactly those dispatched, and
/// every other hold was released.
async fn reconciled(h: &Harness) {
    h.coordinator.drain().await;
    let kept: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT attempt_id FROM reservations WHERE state != 'released'",
    )
    .fetch_all(h.store.reader())
    .await
    .unwrap();
    let kept: BTreeSet<String> = kept.into_iter().collect();
    assert_eq!(kept, *h.dispatched.lock().unwrap());
    assert_eq!(kept.len() as u64, h.script.sends());
    let charged: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM ledger_journal WHERE kind = 'charge'")
            .fetch_one(h.store.reader())
            .await
            .unwrap();
    assert!(usize::try_from(charged).unwrap() <= kept.len());
    assert_eq!(h.queue.available_permits(), 1, "a permit leaked");
}

/// A further call of any extra kind, as the run's own code would make it.
async fn refused(h: &Harness, kind: Kind) -> String {
    let native = request();
    let headers = HeaderMap::new();
    let bound = price(&native);
    let call = Call {
        kind,
        transport: &h.transport,
        native: &native,
        headers: &headers,
        data_class: DEFAULT_DATA_CLASS,
        origin: None,
        bound: &bound,
        admit: None,
    };
    let error = h.coordinator.dispatch(&h.budget, call).await.err().unwrap();
    error.safe().fields[0].reason.to_string()
}

#[tokio::test]
async fn test_g03_1() {
    let h = harness("lost_constraint", &COMBINED).await;
    let mut sources = None;
    let result = run(&h, &COMBINED, None, &mut sources).await;

    // Compressor, main, renderer, in that order.
    assert_eq!(h.script.sends(), 3);
    assert!(sent(&h, 0).contains("\"max_output_tokens\":2048"));
    // The brief dropped the text, not the constraint.
    assert!(!sent(&h, 1).contains(EVIDENCE));
    assert!(sent(&h, 1).contains(CONSTRAINT));
    assert!(!sent(&h, 2).contains(CONSTRAINT));
    assert_eq!(result.route, FinalRoute::Optimized);
    assert_eq!(result.reason, "combined");
    assert!(matches!(result.answer, Ok(Reply::Text { .. })));
    use RunState as S;
    let path = [
        S::Plan,
        S::Prepare,
        S::Main,
        S::Render,
        S::Verify,
        S::Deliver,
        S::Terminal,
    ];
    assert_eq!(result.states, path);
    assert!(h.budget.is_committed());
    assert!(result.spent.compressor.is_some() && result.spent.native_usage.is_some());
    reconciled(&h).await;

    // Nothing is accepted after the finish.
    for event in [
        Event::Planned,
        Event::Send,
        Event::Missing,
        Event::Correct,
        Event::Accept,
        Event::Check,
        Event::Deliver,
        Event::FallBack,
        Event::Finish,
    ] {
        assert_eq!(transition(S::Terminal, event), None, "{event:?}");
    }
    assert_eq!(transition(S::Deliver, Event::Deliver), None);
    assert_eq!(transition(S::Deliver, Event::FallBack), None);
    assert_eq!(refused(&h, Kind::Main).await, "response_committed");
    assert_eq!(h.script.sends(), 3);
    assert!(revoked(&h, &sources.unwrap()).await);
}

#[tokio::test]
async fn test_g03_2() {
    // Compressor, recovery and renderer are the three extras. The recovery is
    // given the text the brief left out, and a false expansion is discarded.
    for case in ["missing_evidence", "false_expansion"] {
        let h = harness(case, &COMBINED).await;
        let park = Park::at(RunState::Verify);
        let mut sources = None;
        let drive = async {
            park.reached.notified().await;
            if case == "missing_evidence" {
                assert_eq!(h.budget.extras_left(), 0);
                for kind in [Kind::Repair, Kind::Fallback] {
                    assert_eq!(refused(&h, kind).await, "extra_calls_exhausted");
                }
            }
            park.release.notify_one();
        };
        let (result, ()) = tokio::join!(run(&h, &COMBINED, Some(&park), &mut sources), drive);
        let sends = replies(case).len() as u64;
        assert_eq!(h.script.sends(), sends, "{case}");
        if case == "missing_evidence" {
            assert!(sent(&h, 2).contains(EVIDENCE));
            assert!(result.states.contains(&RunState::Recover));
        }
        let Ok(Reply::Text { disposition, .. }) = result.answer else {
            panic!("{case}: {:?}", result.answer)
        };
        assert_eq!(disposition, Disposition::CheckedTemplate);
        reconciled(&h).await;
    }

    // Compressor, recovery and a failed repair use them up: no fallback.
    let h = harness("over_budget", &COMBINED).await;
    let result = run(&h, &COMBINED, None, &mut None).await;
    assert_eq!(h.budget.extras_left(), 0);
    assert_eq!(h.script.sends(), 4);
    assert!(result.answer.is_err(), "{:?}", result.answer);
    assert_ne!(result.route, FinalRoute::Fallback);

    // With funds, a failed repair leads to one direct call of the original.
    let plain = Options {
        compressor: false,
        ..COMBINED
    };
    for case in ["failed_repair", "failed_fallback"] {
        let h = harness(case, &plain).await;
        let result = run(&h, &plain, None, &mut None).await;
        assert_eq!(h.script.sends(), 3, "{case}");
        assert_eq!(sent(&h, 2), REQUEST, "{case}");
        assert_eq!(result.route, FinalRoute::Fallback);
        match (case, result.answer) {
            ("failed_repair", Ok(Reply::Native(_))) => assert!(h.budget.is_committed()),
            ("failed_fallback", Err(NoResult::Status(500))) => {}
            (_, other) => panic!("{case}: {other:?}"),
        }
        assert_eq!(result.states.last(), Some(&RunState::Terminal));
        reconciled(&h).await;
    }

    // A refusal, an unanswered tool call and a client that already has its
    // stream are never replaced.
    for (case, options) in [
        ("refusal", plain),
        (
            "uncertain_action",
            Options {
                compressor: false,
                open_action: true,
                ..COMBINED
            },
        ),
        (
            "stream_started",
            Options {
                compressor: false,
                delivery: Delivery::Immediate,
                ..COMBINED
            },
        ),
    ] {
        let h = harness(case, &options).await;
        let result = run(&h, &options, None, &mut None).await;
        assert_eq!(h.script.sends(), 1, "{case}");
        assert!(result.answer.is_err(), "{case}: {:?}", result.answer);
        assert_ne!(result.route, FinalRoute::Fallback, "{case}");
        reconciled(&h).await;
    }
}

#[tokio::test]
async fn test_g03_3() {
    use RunState as S;
    // Each state, and the calls made before it. `Verify` is just before the
    // commitment and `Deliver` just after.
    let states = [
        (S::Plan, 0),
        (S::Prepare, 0),
        (S::Main, 1),
        (S::Recover, 2),
        (S::Render, 3),
        (S::Verify, 4),
        (S::Deliver, 4),
    ];
    for (at, sends) in states {
        // The caller cancels, or the client goes away and the run is dropped.
        for dropped in [false, true] {
            let h = harness("missing_evidence", &COMBINED).await;
            let park = Park::at(at);
            let mut sources = None;
            if dropped {
                tokio::select! {
                    result = run(&h, &COMBINED, Some(&park), &mut sources) => {
                        panic!("{at:?} finished: {:?}", result.states)
                    }
                    () = park.reached.notified() => {}
                }
            } else {
                let drive = async {
                    park.reached.notified().await;
                    h.budget.cancel();
                    park.release.notify_one();
                };
                let (result, ()) =
                    tokio::join!(run(&h, &COMBINED, Some(&park), &mut sources), drive);
                // One answer if it was committed, none otherwise.
                assert_eq!(result.answer.is_ok(), at == S::Deliver, "{at:?}");
                assert_eq!(result.states.last(), Some(&S::Terminal));
                let delivered = result.states.iter().filter(|s| **s == S::Deliver);
                assert_eq!(delivered.count(), usize::from(at == S::Deliver));
            }
            assert_eq!(h.script.sends(), sends, "{at:?}");
            assert_eq!(h.budget.is_committed(), at == S::Deliver, "{at:?}");
            assert!(h.budget.unresolved().is_empty());
            assert!(revoked(&h, &sources.unwrap()).await, "{at:?}");
            reconciled(&h).await;
        }
    }
}

/// G04: a shortened main call that is still waiting when bypass is turned on
/// is not sent; the original goes once, in its place.
#[tokio::test]
async fn bypass_sends_the_original_for_a_queued_main() {
    let mut h = harness("missing_evidence", &COMBINED).await;
    let switch = Switch::default();
    h.coordinator = h.coordinator.with_switch(switch.clone());
    let park = Park::at(RunState::Main);
    let mut sources = None;
    let drive = async {
        park.reached.notified().await;
        switch.set(true);
        park.release.notify_one();
    };
    let (result, ()) = tokio::join!(run(&h, &COMBINED, Some(&park), &mut sources), drive);
    assert_eq!(result.route, FinalRoute::Direct, "{}", result.reason);
    assert_eq!(result.reason, "bypass");
    // The compressor before the switch, then the request as it came.
    assert_eq!(h.script.sends(), 2);
    assert_eq!(sent(&h, 1), REQUEST);
    reconciled(&h).await;
}
