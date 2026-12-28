//! F07: checked text for a person, a record for an agent, and nothing for a
//! client that did not opt in.

use std::{collections::BTreeSet, ffi::OsString, net::SocketAddr, sync::Arc, time::Duration};

use serde_json::{Value, json};
use tempfile::TempDir;
use zipthink_accounting::{Evidence, Ledger, Receipt, Reservation, Unbounded};
use zipthink_context::RunSources;
use zipthink_core::{
    ActionLog, ActionReport, Admission, AttemptId, ByteRange, EndpointId, Fingerprint,
    InstallationConfig, Limit, LimitScope, NativeEnvelope, NewSource, Operation, PolicyV1,
    PrincipalId, ProjectId, Protocol, Resolve, RunId, RunStore, Scope, SessionId, SourceCaller,
    SourceHandle, SourceLimits, SourceMapping, SourceStore, TaskId, TraceId, Unavailable,
    config::DEFAULT_DATA_CLASS, policy::Alias, policy::Usd,
};
use zipthink_decision::*;
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::{CancellationToken, Transport, header::HeaderMap};
use zipthink_runtime::{
    Answered, Coordinator, OutputResult, OutputStep, Recipient, Renderer, Retained, RunBudget,
    RunSpec, Switches, deliver_output,
};
use zipthink_store::{CaptureSettings, KeyLookup, Persistence, SessionSources, resolve};
use zipthink_test_support::{FakeClock, within};

const BUILD: &str = include_str!("../../../fixtures/decisions/build.json");
const REQUEST: &str = r#"{"model":"mock-small","max_output_tokens":500,"store":false,"input":[{"role":"user","content":"Why did the test fail?"}]}"#;
const KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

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

fn settle(attempt: &AttemptId, _: u16, _: &[u8]) -> Option<Evidence> {
    Some(Evidence::Receipt(Receipt {
        source_id: attempt.as_str().into(),
        currency: "USD".into(),
        amount: Usd::from_nanos(10).unwrap(),
    }))
}

/// A scripted reply whose usage says which call it was.
fn message(text: &str, tokens: u32) -> Value {
    let body = json!({"object": "response", "status": "completed",
        "output": [{"type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": text}]}],
        "usage": {"input_tokens": tokens, "output_tokens": tokens}});
    json!({"chunks": [{"text": body.to_string()}]})
}

fn log() -> String {
    let warnings = "WARN retrying source map lookup\n".repeat(79);
    format!(
        "$ npm test\n{warnings}config/test.ts:17:9\nError: API_BASE_URL is unset\n\
         Process exited with code 1"
    )
}

/// The build diagnosis, and the same evidence left in conflict.
fn records() -> [Value; 2] {
    let build: Value = serde_json::from_str(BUILD).unwrap();
    let mut conflict = build.clone();
    conflict["status"] = json!("conflict");
    let exit = json!({"claim": "Process exited with code 1", "evidence": ["log:83"]});
    conflict["findings"].as_array_mut().unwrap().push(exit);
    [build, conflict]
}

fn caller(session: &str, run: &str, policy: &PolicyV1) -> SourceCaller {
    let scope = Scope {
        principal: PrincipalId::new("u").unwrap(),
        project: project(),
        operations: BTreeSet::from([Operation::Run]),
    };
    let session = Some(SessionId::new(session).unwrap());
    let run = RunId::new(run).unwrap();
    SourceCaller::new(scope, session, run, Duration::from_secs(60)).with_retention(policy)
}

struct Harness {
    coordinator: Coordinator,
    budget: RunBudget,
    script: Arc<Script>,
    transport: Transport,
    /// The originating run.
    origin: SourceCaller,
    policy: PolicyV1,
    /// Retains for the session; `request_only` ends with the run.
    session: SessionSources,
    actions: ActionReport,
    _server: MockServer,
    _directory: TempDir,
}

async fn harness(replies: &[Value]) -> Harness {
    let steps: Vec<Value> = replies
        .iter()
        .enumerate()
        .map(|(i, response)| {
            json!({"id": format!("s{i}"), "method": "POST", "path": "/v1/responses",
                "response": response})
        })
        .collect();
    let scenario = json!({"version": 1, "name": "f07", "steps": steps});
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
    deadline_ms: 10000
    max_spend_usd: "1"
  privacy:
    source_retention: session
    allowed_connections: [mock]
"#,
        server.addr()
    );
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let transport = Transport::new(config.connection("mock").unwrap(), Arc::new(|_| None)).unwrap();
    let policy = config.effective_policy().policy().clone();
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let persistence = resolve(&policy, &data, None, store_clock.clone())
        .await
        .unwrap();
    let Persistence::Metadata(store, content) = persistence else {
        panic!("expected metadata")
    };
    let keys: KeyLookup = Arc::new(|_| Some(OsString::from(KEY)));
    let capture = CaptureSettings {
        key_ref: "CONTENT_KEY".into(),
        keys,
        ttl: Duration::from_secs(60),
        secrets: Vec::new(),
    };
    let session = SessionSources::open(content, &policy, capture, SourceLimits::default())
        .await
        .unwrap();
    let ledger = Ledger::open(store.clone(), store_clock).await.unwrap();
    let cap = Limit::Cap(Usd::from_nanos(1000).unwrap());
    ledger
        .set_limit(project(), LimitScope::Project, cap)
        .await
        .unwrap();
    let coordinator = Coordinator::new(Arc::new(clock), Some(ledger));
    let run = RunId::new("run_a").unwrap();
    let trace = TraceId::new("trc_a").unwrap();
    store
        .admit(Admission {
            project_id: project(),
            principal_id: PrincipalId::new("u").unwrap(),
            session_id: Some(SessionId::new("ses_a").unwrap()),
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
        .budget(spec, Arc::new(policy.clone()), &CancellationToken::new())
        .unwrap();
    Harness {
        coordinator,
        budget,
        script,
        transport,
        origin: caller("ses_a", "run_a", &policy),
        policy,
        session,
        actions: ActionLog::new(project(), None).report(run, trace),
        _server: server,
        _directory: directory,
    }
}

fn request() -> NativeEnvelope {
    NativeEnvelope::parse(Protocol::OpenaiResponses, REQUEST.as_bytes().to_vec()).unwrap()
}

async fn retain(store: &dyn SourceStore, caller: &SourceCaller) -> Retained {
    let text = log();
    let allowed = SourceMapping {
        source: "run_a/input.0".into(),
        revision: 1,
        ranges: vec![ByteRange::new(0, text.len() as u64)],
    };
    let destinations = BTreeSet::from([Alias::new("mock").unwrap()]);
    let source = NewSource {
        allowed: &allowed,
        text: &text,
        destinations: &destinations,
    };
    Retained {
        alias: "log".into(),
        handle: store.put(caller, source).await.unwrap(),
        revision: 1,
        bytes: text.len() as u64,
    }
}

async fn read(
    store: &dyn SourceStore,
    caller: &SourceCaller,
    handle: &SourceHandle,
) -> Result<(), Unavailable> {
    let resolve = Resolve {
        handle: handle.clone(),
        revision: 1,
        ranges: vec![ByteRange::new(0, log().len() as u64)],
        destination: Alias::new("mock").unwrap(),
    };
    store.resolve(caller, &resolve).await.map(drop)
}

/// One buffered delivery, to a person, or to the agent `recipient`.
async fn deliver(
    h: &Harness,
    store: &dyn SourceStore,
    retained: Retained,
    recipient: Option<(&SourceCaller, &BTreeSet<String>)>,
    delivery: Delivery,
) -> OutputResult {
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
    let artifacts = Artifacts::new(ArtifactScope::of(&h.origin));
    let labels = [SourceLabel {
        alias: "log".into(),
        revision: 1,
        place: Place {
            item: Some(1),
            block: 1,
        },
    }];
    let retained = [retained];
    let headers = HeaderMap::new();
    let receipts = Receipts::new(project(), None);
    let step = OutputStep {
        coordinator: &h.coordinator,
        budget: &h.budget,
        native: &native,
        transport: &h.transport,
        headers: &headers,
        data_class: DEFAULT_DATA_CLASS,
        origin: None,
        actions: &h.actions,
        price: &price,
        admit: None,
        settle: &settle,
        switches: Switches {
            output: true,
            handoff: true,
        },
        task: Task::ExplainCiFailure,
        client: ClientOffer {
            contract: &contract,
            audience: if recipient.is_some() {
                "agent"
            } else {
                "human"
            },
            handoff_versions: &["1"],
            delivery,
        },
        labels: &labels,
        retained: &retained,
        store,
        caller: &h.origin,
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
        recipient: recipient.map(|(caller, references)| Recipient {
            caller,
            destination: &destination,
            references,
        }),
    };
    within(deliver_output(step)).await
}

fn record_of(result: &OutputResult) -> &HandoffV1 {
    match &result.answer {
        Answered::Record(record) => record,
        other => panic!("expected a record: {other:?}"),
    }
}

fn tokens(usage: Option<&[u8]>) -> u64 {
    let usage: Value = serde_json::from_slice(usage.unwrap()).unwrap();
    usage["input_tokens"].as_u64().unwrap()
}

#[tokio::test]
async fn test_f07_2() {
    for record in records() {
        // The person's renderer answers with something that cannot be checked.
        let replies = [message(&record.to_string(), 11), message("Done!", 999)];
        let h = harness(&replies).await;
        let source = retain(&h.session, &h.origin).await;
        let human = deliver(&h, &h.session, source, None, Delivery::Buffered).await;
        let Answered::Text {
            text,
            status,
            disposition,
        } = &human.answer
        else {
            panic!("expected text: {:?}", human.answer)
        };
        assert_eq!(h.script.sends(), 2);
        assert_eq!(*disposition, Disposition::CheckedTemplate);
        assert_eq!(tokens(human.spent.native_usage.as_deref()), 11);
        let expansion = human.spent.expansion.as_ref().unwrap();
        assert_eq!(tokens(expansion.usage.as_deref()), 999);
        assert_eq!(human.spent.repair, None);

        // The agent's record says the same, for one call.
        let h = harness(&replies[..1]).await;
        let source = retain(&h.session, &h.origin).await;
        let later = caller("ses_a", "run_b", &h.policy);
        let granted = BTreeSet::from(["log".to_owned()]);
        let to = Some((&later, &granted));
        let agent = deliver(&h, &h.session, source, to, Delivery::Buffered).await;
        let envelope = record_of(&agent);
        assert_eq!(h.script.sends(), 1);
        assert_eq!(agent.spent.expansion, None);
        assert_eq!(tokens(agent.spent.native_usage.as_deref()), 11);
        assert_eq!(envelope.status, *status);
        assert_eq!(json!(envelope.unknowns), record["unknowns"]);
        let claims = &envelope.decision.findings;
        assert_eq!(claims.len(), record["findings"].as_array().unwrap().len());
        for claim in claims {
            assert!(text.text().contains(claim.claim.trim_end_matches('.')));
            let cited = String::from(claim.evidence[0].clone());
            assert!(text.text().contains(&cited), "{}", text.text());
        }
        for unknown in &envelope.unknowns {
            assert!(text.text().contains(unknown.trim_end_matches('.')));
        }
    }
}

#[tokio::test]
async fn test_f07_3() {
    let build = message(&records()[0].to_string(), 11);
    let granted = BTreeSet::from(["log".to_owned()]);

    // Request memory: gone with the originating run, for anyone.
    let h = harness(std::slice::from_ref(&build)).await;
    let memory = RunSources::open(
        Arc::new(FakeClock::new()),
        h.origin.clone(),
        SourceLimits::default(),
    );
    let source = retain(&*memory, &h.origin).await;
    let handle = source.handle.clone();
    let other = caller("ses_b", "run_b", &h.policy);
    let to = Some((&other, &granted));
    let result = deliver(&h, &*memory, source, to, Delivery::Buffered).await;
    let shared = memory.shared();
    drop(memory);
    assert_eq!(read(&*shared, &other, &handle).await, Err(Unavailable));
    assert!(!record_of(&result).availability[0].available);
    assert_eq!(record_of(&result).availability[0].handle, None);

    // Retained for the session: a later run of it gets the handle. A second
    // session does not, nor does an agent with no authorization.
    for (session, references, given) in [
        ("ses_a", granted.clone(), true),
        ("ses_b", granted.clone(), false),
        ("ses_a", BTreeSet::new(), false),
    ] {
        let h = harness(std::slice::from_ref(&build)).await;
        let source = retain(&h.session, &h.origin).await;
        let handle = source.handle.clone();
        let reader = caller(session, "run_b", &h.policy);
        let to = Some((&reader, &references));
        let result = deliver(&h, &h.session, source, to, Delivery::Buffered).await;
        let reference = &record_of(&result).availability[0];
        assert_eq!(reference.available, given, "{session}");
        assert_eq!(reference.handle.is_some(), given);
        if session == "ses_b" {
            let found = read(&h.session, &reader, &handle).await;
            assert_eq!(found, Err(Unavailable));
        }
    }

    // An immediate client: nothing is sent or replaced on its behalf.
    let h = harness(std::slice::from_ref(&build)).await;
    let source = retain(&h.session, &h.origin).await;
    let result = deliver(&h, &h.session, source, None, Delivery::Immediate).await;
    assert!(
        matches!(
            result.answer,
            Answered::Native(NativeCause::ImmediateStream)
        ),
        "{:?}",
        result.answer
    );
    assert_eq!(h.script.sends(), 0);
    assert!(!h.budget.is_committed());
}
