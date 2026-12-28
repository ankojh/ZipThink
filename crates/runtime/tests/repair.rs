//! F03: one repair call, within the run's own budget.

use std::{collections::BTreeSet, net::SocketAddr, sync::Arc, time::Duration};

use serde_json::{Value, json};
use tempfile::TempDir;
use zipthink_accounting::{Evidence, Ledger, Receipt, Reservation, Unbounded};
use zipthink_context::RunSources;
use zipthink_core::{
    ActionLog, ActionReport, Admission, AttemptId, ByteRange, EndpointId, Fingerprint,
    InstallationConfig, Limit, LimitScope, NativeActionId, NativeEnvelope, NewSource, PrincipalId,
    ProjectId, Protocol, RunId, RunStore, Scope, SourceCaller, SourceHandle, SourceLimits,
    SourceMapping, SourceStore, TaskId, TraceId, config::DEFAULT_DATA_CLASS, policy::Alias,
    policy::Usd, run::Operation,
};
use zipthink_decision::{
    ArtifactScope, Artifacts, EvidenceText, FailureClass, Grounds, Receipts, SourceTexts, Task,
    ValidationFailure, generate, profile, validate,
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::{CancellationToken, Transport, header::HeaderMap};
use zipthink_runtime::{
    Call, Coordinator, Kind, RepairError, RepairOutcome, RepairStep, Retained, RunBudget, RunSpec,
    repair, source_texts,
};
use zipthink_store::SqliteStore;
use zipthink_test_support::{FakeClock, within};

const VALID: &str = include_str!("../../../fixtures/decisions/build.json");
const MALFORMED: &str = include_str!("../../../fixtures/decisions/invalid/missing-array.json");
const REQUEST: &str = r#"{"model":"mock-small","max_output_tokens":500,"store":false,"input":[{"role":"user","content":"Why did the test fail?"}]}"#;

fn project() -> ProjectId {
    ProjectId::new("p").unwrap()
}

fn usd(nanos: u64) -> Usd {
    Usd::from_nanos(nanos).unwrap()
}

fn price(_: &NativeEnvelope) -> Result<Reservation, Unbounded> {
    Ok(Reservation {
        amount: usd(100),
        currency: "USD".into(),
        rate_version: "test".into(),
    })
}

fn receipt(source: &str) -> Option<Evidence> {
    Some(Evidence::Receipt(Receipt {
        source_id: source.into(),
        currency: "USD".into(),
        amount: usd(10),
    }))
}

fn settle(attempt: &AttemptId, _: u16, _: &[u8]) -> Option<Evidence> {
    receipt(attempt.as_str())
}

/// `ended` is `completed`, or why the reply is incomplete.
fn message(text: &str, ended: &str) -> String {
    let status = match ended {
        "completed" => ended,
        _ => "incomplete",
    };
    json!({"object": "response", "status": status, "incomplete_details": {"reason": ended},
        "output": [{"type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": text}]}],
        "usage": {"input_tokens": 10, "output_tokens": 10}})
    .to_string()
}

struct Harness {
    ledger: Ledger,
    coordinator: Coordinator,
    budget: RunBudget,
    script: Arc<Script>,
    transport: Transport,
    sources: SourceTexts,
    receipts: Receipts,
    artifacts: Artifacts,
    scope: ArtifactScope,
    actions: ActionReport,
    _server: MockServer,
    _directory: TempDir,
}

/// The mock answers with these replies in turn. The first call is made and
/// settled, and its reply's failure returned.
async fn harness(replies: &[(&str, &str)]) -> (Harness, ValidationFailure) {
    let steps: Vec<Value> = replies
        .iter()
        .enumerate()
        .map(|(i, (text, stop))| {
            json!({"id": format!("s{i}"), "method": "POST", "path": "/v1/responses",
                "response": {"chunks": [{"text": message(text, stop)}]}})
        })
        .collect();
    let scenario = json!({"version": 1, "name": "f03", "steps": steps});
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
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let store = Arc::new(SqliteStore::open(&data, store_clock.clone()).await.unwrap());
    let ledger = Ledger::open(store.clone(), store_clock).await.unwrap();
    ledger
        .set_limit(project(), LimitScope::Project, Limit::Cap(usd(1000)))
        .await
        .unwrap();
    let coordinator = Coordinator::new(Arc::new(clock), Some(ledger.clone()));
    let run = RunId::new("run_a").unwrap();
    let trace = TraceId::new("trc_a").unwrap();
    store
        .admit(Admission {
            project_id: project(),
            principal_id: PrincipalId::new("u").unwrap(),
            session_id: None,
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
    let policy = Arc::new(config.effective_policy().policy().clone());
    let budget = coordinator
        .budget(spec, policy, &CancellationToken::new())
        .unwrap();
    let scope = ArtifactScope {
        project: project(),
        principal: PrincipalId::new("u").unwrap(),
        run: run.clone(),
    };
    let mut sources = SourceTexts::default();
    // Lines 2 and 81 to 83 are the ones the replies cite.
    let unset = "API_BASE_URL was unset.\n";
    let filler = "Running tests.\n";
    let log = [filler, unset, &filler.repeat(78), &unset.repeat(3)].concat();
    sources.insert("log", SourceHandle::new("src_log"), 1, &log);
    let h = Harness {
        ledger,
        coordinator,
        budget,
        script,
        transport,
        sources,
        receipts: Receipts::new(project(), None),
        artifacts: Artifacts::new(scope.clone()),
        scope,
        actions: ActionLog::new(project(), None).report(run, trace),
        _server: server,
        _directory: directory,
    };
    let failure = h.first().await;
    (h, failure)
}

fn request() -> NativeEnvelope {
    NativeEnvelope::parse(Protocol::OpenaiResponses, REQUEST.as_bytes().to_vec()).unwrap()
}

impl Harness {
    fn grounds(&self) -> Grounds<'_> {
        Grounds {
            sources: &self.sources,
            receipts: &self.receipts,
            artifacts: &self.artifacts,
            scope: &self.scope,
        }
    }

    async fn first(&self) -> ValidationFailure {
        let native = request();
        let bound = price(&native);
        let call = Call {
            kind: Kind::Main,
            transport: &self.transport,
            native: &native,
            headers: &HeaderMap::new(),
            data_class: DEFAULT_DATA_CLASS,
            origin: None,
            bound: &bound,
            admit: None,
        };
        let mut attempt = within(self.coordinator.dispatch(&self.budget, call))
            .await
            .unwrap();
        let body = attempt.read_to_end(1 << 16).await.unwrap();
        attempt.finish(receipt("first")).await.unwrap();
        let profile = profile(Task::ExplainCiFailure, 1).unwrap();
        let reply = generate(profile, &body, true, &self.sources);
        validate(reply.outcome, &self.grounds(), &self.sources).expect_err("first reply fails")
    }

    async fn repair(&self, failure: ValidationFailure) -> RepairOutcome {
        let sent = request();
        let step = RepairStep {
            coordinator: &self.coordinator,
            budget: &self.budget,
            sent: &sent,
            transport: &self.transport,
            headers: &HeaderMap::new(),
            data_class: DEFAULT_DATA_CLASS,
            origin: None,
            actions: &self.actions,
            price: &price,
            admit: None,
            settle: &settle,
            profile: profile(Task::ExplainCiFailure, 1).unwrap(),
            grounds: self.grounds(),
            evidence: &self.sources,
        };
        within(repair(failure, step)).await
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

fn code(outcome: &RepairOutcome) -> &'static str {
    outcome
        .result
        .as_ref()
        .err()
        .map_or("repaired", RepairError::code)
}

#[tokio::test]
async fn test_f03_3() {
    let malformed = (MALFORMED, "completed");

    // Malformed, then valid: two sends, both charged once.
    let (h, failure) = harness(&[malformed, (VALID, "completed")]).await;
    assert_eq!(failure.class, FailureClass::Repairable);
    let outcome = h.repair(failure).await;
    assert_eq!(code(&outcome), "repaired", "{outcome:?}");
    assert_eq!(h.script.sends(), 2);
    assert_eq!(h.totals().await, (20, 0, 0));
    // The same request, with the rejected reply after the question.
    let second: Value = serde_json::from_slice(&h.script.requests()[1].body).unwrap();
    assert_eq!(second["model"], "mock-small");
    let content = &second["input"][0]["content"];
    assert_eq!(content[0]["text"], "Why did the test fail?");
    assert_eq!(content[1]["type"], "input_text");
    let rejected = content[1]["text"].as_str().unwrap();
    assert_eq!(rejected.strip_prefix("rejected_reply:\n"), Some(MALFORMED));
    let added = second["instructions"].as_str().unwrap();
    assert!(added.contains("actions_taken: missing") && !added.contains("API_BASE_URL"));

    // Malformed twice: no third send, and both are still charged.
    let (h, failure) = harness(&[malformed, malformed, (VALID, "completed")]).await;
    let outcome = h.repair(failure).await;
    assert_eq!(code(&outcome), "repair_exhausted");
    assert!(outcome.fallback_permitted);
    assert_eq!(h.script.sends(), 2);
    assert_eq!(h.budget.repairs_left(), 0);
    assert_eq!(h.totals().await, (20, 0, 0));

    // A refusal and a claimed action are not formats to correct.
    let acted = include_str!("../../../fixtures/decisions/invalid/fake-action.json");
    for (reply, fallback) in [
        (("No.", "content_filter"), false),
        ((acted, "completed"), true),
    ] {
        let (h, failure) = harness(&[reply, (VALID, "completed")]).await;
        let outcome = h.repair(failure).await;
        assert_eq!(code(&outcome), "repair_not_applicable");
        assert_eq!(outcome.fallback_permitted, fallback);
        assert_eq!(h.script.sends(), 1);
    }

    // Cancelled, already committed, or a tool call that may still run.
    for stop in ["cancelled", "committed", "action"] {
        let (mut h, failure) = harness(&[malformed, (VALID, "completed")]).await;
        match stop {
            "cancelled" => h.budget.cancel(),
            "committed" => h.budget.commit(),
            _ => {
                let mut log = ActionLog::new(project(), None);
                log.request(1, NativeActionId::new("call_01").unwrap());
                h.actions = log.report(h.actions.run_id.clone(), h.actions.trace_id.clone());
            }
        }
        let outcome = h.repair(failure).await;
        assert_eq!(code(&outcome), "repair_unsafe", "{stop}");
        assert!(!outcome.fallback_permitted, "{stop}");
        assert_eq!(h.script.sends(), 1, "{stop}");
        assert_eq!(h.totals().await, (10, 0, 0), "{stop}");
    }
}

/// Cited text is read in the caller's own scope, at the revision that was sent.
#[tokio::test]
async fn evidence_of_another_scope_or_revision_is_not_read() {
    let caller = |project: &str| {
        let scope = Scope {
            principal: PrincipalId::new("u").unwrap(),
            project: ProjectId::new(project).unwrap(),
            operations: BTreeSet::from([Operation::Run]),
        };
        let run = RunId::new("run_a").unwrap();
        SourceCaller::new(scope, None, run, Duration::from_secs(60))
    };
    let owner = caller("p");
    let clock = Arc::new(FakeClock::new());
    let store = RunSources::open(clock, owner.clone(), SourceLimits::default());
    let mock = Alias::new("mock").unwrap();
    let text = "API_BASE_URL was unset.";
    let allowed = SourceMapping {
        source: "log".into(),
        revision: 1,
        ranges: vec![ByteRange::new(0, text.len() as u64)],
    };
    let source = NewSource {
        allowed: &allowed,
        text,
        destinations: &BTreeSet::from([mock.clone()]),
    };
    let handle = store.put(&owner, source).await.unwrap();
    let kept = |revision| Retained {
        alias: "log".into(),
        handle: handle.clone(),
        revision,
        bytes: text.len() as u64,
    };
    let read = async |who: &SourceCaller, revision| {
        let texts = source_texts(&*store, who, &mock, &[kept(revision)]).await;
        texts.lines("log", revision, 1, 1)
    };
    assert!(read(&owner, 1).await.is_some());
    assert_eq!(read(&caller("other"), 1).await, None);
    assert_eq!(read(&owner, 2).await, None);
    store.revoke(&owner, &handle).await.unwrap();
    assert_eq!(read(&owner, 1).await, None);
}
