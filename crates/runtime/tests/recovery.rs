//! One bounded recovery of text a request was sent without.

use std::{
    collections::{BTreeSet, HashMap},
    fs,
    net::SocketAddr,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};
use zipthink_accounting::{Evidence, Receipt, Reservation, Unbounded};
use zipthink_context::{
    ByteCount, Context, Grant, RunSources, RunSourcesGuard, SelectionOptions, select,
};
use zipthink_core::{
    ActionLog, ActionReport, BoxFuture, CONTEXT_REQUEST_FORMAT, InstallationConfig, NativeActionId,
    NativeEnvelope, NewSource, PrincipalId, ProjectId, Protocol, PutError, Recovered, Resolve,
    RunId, Scope, SourceCaller, SourceHandle, SourceLimits, SourceStore, TraceId, Unavailable,
    config::DEFAULT_DATA_CLASS,
    policy::{Alias, Usd},
    run::Operation,
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::{CancellationToken, Transport, header::HeaderMap};
use zipthink_runtime::{
    Attempt, Call, Coordinator, Kind, Outcome, Recovery, RecoveryError, RecoveryLimits, RunBudget,
    RunSpec, Step,
};
use zipthink_test_support::{FakeClock, within};

const OK: &str = r#""response":{"chunks":[{"text":"{}"}]}"#;
const LIMITED: &str =
    r#""response":{"status":429,"headers":{"retry-after-ms":"0"},"chunks":[{"text":"{}"}]}"#;

fn fixture(name: &str) -> Vec<u8> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/recovery");
    fs::read(dir.join(name)).unwrap()
}

fn project() -> ProjectId {
    ProjectId::new("p").unwrap()
}

fn run() -> RunId {
    RunId::new("run_a").unwrap()
}

fn trace() -> TraceId {
    TraceId::new("trc_a").unwrap()
}

fn free() -> Result<Reservation, Unbounded> {
    Ok(Reservation {
        amount: Usd::default(),
        currency: "USD".into(),
        rate_version: "test".into(),
    })
}

/// A run's sources that counts the reads made of them.
struct Counted {
    inner: RunSourcesGuard,
    reads: AtomicUsize,
}

impl SourceStore for Counted {
    fn put<'a>(
        &'a self,
        caller: &'a SourceCaller,
        source: NewSource<'a>,
    ) -> BoxFuture<'a, Result<SourceHandle, PutError>> {
        self.inner.put(caller, source)
    }

    fn resolve<'a>(
        &'a self,
        caller: &'a SourceCaller,
        request: &'a Resolve,
    ) -> BoxFuture<'a, Result<Recovered, Unavailable>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.inner.resolve(caller, request)
    }

    fn revoke<'a>(
        &'a self,
        caller: &'a SourceCaller,
        handle: &'a SourceHandle,
    ) -> BoxFuture<'a, Result<(), Unavailable>> {
        self.inner.revoke(caller, handle)
    }

    fn expire(&self) -> BoxFuture<'_, Result<u32, Unavailable>> {
        self.inner.expire()
    }
}

/// One run: its first call shortened, its sources retained.
struct Harness {
    context: Context,
    selection: zipthink_context::Selection,
    store: Counted,
    store_clock: FakeClock,
    caller: SourceCaller,
    coordinator: Coordinator,
    budget: RunBudget,
    transport: Transport,
    script: Arc<Script>,
    actions: ActionReport,
    handles: HashMap<&'static str, String>,
    _server: MockServer,
}

async fn harness(responses: &[&str], rounds: u32) -> Harness {
    let steps: Vec<String> = responses
        .iter()
        .enumerate()
        .map(|(i, step)| {
            format!(r#"{{"id":"s{i}","method":"POST","path":"/v1/responses",{step}}}"#)
        })
        .collect();
    let scenario = format!(
        r#"{{"version":1,"name":"e07","steps":[{}]}}"#,
        steps.join(",")
    );
    let scenario: Scenario = serde_json::from_str(&scenario).unwrap();
    let script = Script::new(scenario).unwrap();
    script.record_requests();
    let clock = FakeClock::new();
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
    max_recovery_rounds: {rounds}
    deadline_ms: 10000
    max_spend_usd: "1"
  privacy:
    allowed_connections: [mock]
"#,
        server.addr()
    );
    let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
    let transport = Transport::new(config.connection("mock").unwrap(), Arc::new(|_| None)).unwrap();
    let coordinator = Coordinator::new(Arc::new(clock), None);
    let spec = RunSpec {
        project: project(),
        run: run(),
        job: None,
        trace: trace(),
    };
    let policy = Arc::new(config.effective_policy().policy().clone());
    let budget = coordinator
        .budget(spec, policy, &CancellationToken::new())
        .unwrap();

    let native = NativeEnvelope::parse(Protocol::OpenaiResponses, fixture("request.json")).unwrap();
    let grant = Grant {
        destinations: BTreeSet::from([Alias::new("mock").unwrap()]),
        attachments: BTreeSet::from([(0, None), (1, None)]),
        ..Grant::default()
    };
    let context = Context::index(&native, &run(), &trace(), &grant).unwrap();
    let options = SelectionOptions {
        floor: 0,
        limit: 10_000,
        ..SelectionOptions::default()
    };
    let mut selection = select(&context, &options);
    let scope = Scope {
        principal: PrincipalId::new("u").unwrap(),
        project: project(),
        operations: BTreeSet::from([Operation::Run]),
    };
    let caller = SourceCaller::new(scope, None, run(), Duration::from_secs(60));
    let store_clock = FakeClock::new();
    let limits = SourceLimits::default();
    let open = || RunSources::open(Arc::new(store_clock.clone()), caller.clone(), limits);
    let store = Counted {
        inner: open(),
        reads: AtomicUsize::new(0),
    };
    selection.retain(&context, &store, &caller).await.unwrap();
    // The same text held by another store: a handle this run never gave out.
    let mut other = select(&context, &options);
    other.retain(&context, &*open(), &caller).await.unwrap();
    let handle = |from: &zipthink_context::Selection, at: usize| {
        let handle = from.omissions()[at].handle.as_ref().unwrap();
        handle.as_str().to_owned()
    };
    let handles = HashMap::from([
        ("$log", handle(&selection, 0)),
        ("$notes", handle(&selection, 1)),
        ("$foreign", handle(&other, 0)),
    ]);
    Harness {
        actions: ActionLog::new(project(), None).report(run(), trace()),
        context,
        selection,
        store,
        store_clock,
        caller,
        coordinator,
        budget,
        transport,
        script,
        handles,
        _server: server,
    }
}

impl Harness {
    fn recovery(&self) -> Recovery<'_> {
        Recovery::negotiate(
            Some(CONTEXT_REQUEST_FORMAT),
            &self.context,
            self.selection.proposals(&self.context),
            self.selection.omissions(),
            RecoveryLimits::default(),
        )
        .unwrap()
    }

    /// The first main call, sent with the shortened body.
    async fn first(&self) -> Attempt {
        let body = self.selection.body().to_vec();
        let native = NativeEnvelope::parse(Protocol::OpenaiResponses, body).unwrap();
        let call = Call {
            kind: Kind::Main,
            transport: &self.transport,
            native: &native,
            headers: &HeaderMap::new(),
            data_class: DEFAULT_DATA_CLASS,
            origin: None,
            bound: &free(),
            admit: None,
        };
        within(self.coordinator.dispatch(&self.budget, call))
            .await
            .unwrap()
    }

    async fn ask(
        &self,
        recovery: &mut Recovery<'_>,
        request: &[u8],
    ) -> Result<Outcome, RecoveryError> {
        let step = Step {
            coordinator: &self.coordinator,
            budget: &self.budget,
            store: &self.store,
            caller: &self.caller,
            transport: &self.transport,
            headers: &HeaderMap::new(),
            data_class: DEFAULT_DATA_CLASS,
            origin: None,
            actions: &self.actions,
            price: &|_| free(),
            counting: &ByteCount,
            admit: None,
        };
        within(recovery.recover(request, step)).await
    }

    /// The request of one case of `cases.json`, with this run's handles.
    fn case(&self, name: &str) -> (Vec<u8>, String) {
        let cases: Value = serde_json::from_slice(&fixture("cases.json")).unwrap();
        let cases = cases.as_array().unwrap();
        let case = cases.iter().find(|c| c["name"] == name).unwrap();
        let mut request = case["request"].to_string();
        for (name, handle) in &self.handles {
            request = request.replace(name, handle);
        }
        let outcome = case["outcome"].as_str().unwrap().to_owned();
        (request.into_bytes(), outcome)
    }

    /// Asks one case and checks the outcome the fixture names.
    async fn expect(&self, recovery: &mut Recovery<'_>, name: &str) {
        let (request, expected) = self.case(name);
        let outcome = self.ask(recovery, &request).await.unwrap();
        assert_eq!(outcome.name(), expected, "{name}");
    }

    fn reads(&self) -> usize {
        self.store.reads.load(Ordering::Relaxed)
    }
}

/// Reads an answer to its end, with a known cost.
async fn finish(mut attempt: Attempt) {
    within(attempt.read_to_end(1024)).await.unwrap();
    let receipt = Receipt {
        source_id: attempt.id().as_str().into(),
        currency: "USD".into(),
        amount: Usd::default(),
    };
    let finished = attempt.finish(Some(Evidence::Receipt(receipt)));
    within(finished).await.unwrap();
}

async fn recovered(h: &Harness, recovery: &mut Recovery<'_>, request: &[u8]) {
    match h.ask(recovery, request).await.unwrap() {
        Outcome::Recovered(second) => {
            assert_eq!(second.revision, 2);
            finish(second.attempt).await;
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn test_e07_1() {
    let h = harness(&[OK, OK], 1).await;
    finish(h.first().await).await;
    let handle = &h.handles["$log"];
    let one = |handle: &str| json!({"ref": handle, "revision": 1});
    let list = |needs: Vec<Value>| {
        json!({"reason": "missing_evidence", "needs_context": needs})
            .to_string()
            .into_bytes()
    };
    let mut unknown = serde_json::from_slice::<Value>(&list(vec![one(handle)])).unwrap();
    unknown["url"] = json!("https://example.invalid/");
    let range =
        |start: u64, end: u64| json!({"ref": handle, "revision": 1, "start": start, "end": end});
    let invalid = [
        list(vec![one("https://example.invalid/log")]),
        list(vec![one("src_123")]),
        list(Vec::new()),
        list(vec![one(handle); 17]),
        list(vec![range(9, 9)]),
        list(vec![range(9, 3)]),
        list(vec![range(0, 70_000)]),
        list(vec![json!({"ref": handle, "revision": 1, "start": 0})]),
        unknown.to_string().into_bytes(),
        b"give me everything".to_vec(),
    ];
    let mut recovery = h.recovery();
    for request in invalid {
        let refused = h.ask(&mut recovery, &request).await;
        assert!(matches!(refused, Err(RecoveryError::InvalidContextRequest)));
    }
    assert_eq!((h.reads(), h.script.sends()), (0, 1));

    // Two reordered copies of one range are one lookup and one set.
    let (request, _) = h.case("repeated_list");
    recovered(&h, &mut recovery, &request).await;
    assert_eq!(h.reads(), 1);
    let outcome = h.ask(&mut recovery, &h.case("omitted_error").0).await;
    assert_eq!(outcome.unwrap().name(), "clarification_required");
    assert_eq!((h.reads(), h.script.sends()), (1, 2));

    let format = Some("zipthink.context-request.0");
    let sent = h.selection.proposals(&h.context);
    let omissions = h.selection.omissions();
    let limits = RecoveryLimits::default();
    assert!(Recovery::negotiate(format, &h.context, sent, omissions, limits).is_none());
}

#[tokio::test]
async fn test_e07_2() {
    let h = harness(&[OK, OK], 1).await;
    finish(h.first().await).await;
    let mut recovery = h.recovery();
    // Neither says which source exists, and nothing is sent.
    h.expect(&mut recovery, "foreign_source").await;
    h.expect(&mut recovery, "never_supplied").await;
    assert_eq!(h.reads(), 0);

    // All or nothing: a good source beside an unknown one restores neither.
    let (request, _) = h.case("omitted_error");
    let mut both: Value = serde_json::from_slice(&request).unwrap();
    let foreign = json!({"ref": h.handles["$foreign"], "revision": 1});
    both["needs_context"].as_array_mut().unwrap().push(foreign);
    let outcome = h.ask(&mut recovery, both.to_string().as_bytes()).await;
    assert_eq!(outcome.unwrap().name(), "clarification_required");
    assert_eq!(h.script.sends(), 1);

    recovered(&h, &mut recovery, &request).await;
    let sent = String::from_utf8(h.script.requests()[1].body.clone()).unwrap();
    // The error and the status linked to it, in order. The paragraph beside
    // them and the other block stay out.
    let error = sent.find("The linker gave up").unwrap();
    assert!(error < sent.find("nonzero status").unwrap());
    assert!(sent.contains("[left out here: 1 line, line 7]"));
    assert!(!sent.contains("billing host"));
    assert!(!sent.contains("signing passphrase"));
    assert_eq!(recovery.source_map().0, 2);
    assert_eq!(recovery.source_map().1.edits.len(), 2);

    let h = harness(&[OK], 1).await;
    finish(h.first().await).await;
    h.store_clock.advance_to(60_000);
    h.expect(&mut h.recovery(), "expired_reference").await;
    assert_eq!((h.reads(), h.script.sends()), (1, 1));
}

#[tokio::test]
async fn test_e07_3() {
    let h = harness(&[OK, OK], 1).await;
    finish(h.first().await).await;
    let mut recovery = h.recovery();
    let (request, _) = h.case("omitted_error");
    recovered(&h, &mut recovery, &request).await;
    assert_eq!(h.budget.recoveries_left(), 0);
    h.expect(&mut recovery, "repeated_list").await;
    h.expect(&mut recovery, "budget_exhausted").await;
    assert_eq!(h.script.sends(), 2);

    // A rate limit does not buy the round a second send.
    let h = harness(&[OK, LIMITED, OK], 1).await;
    finish(h.first().await).await;
    let outcome = h.ask(&mut h.recovery(), &request_for(&h)).await;
    assert_eq!(outcome.unwrap().name(), "recovered");
    assert_eq!(h.script.sends(), 2);

    // Disabled.
    let h = harness(&[OK], 0).await;
    finish(h.first().await).await;
    let outcome = h.ask(&mut h.recovery(), &request_for(&h)).await;
    assert_eq!(outcome.unwrap().name(), "exhausted");

    // An answer still being read, one already going to the client, a tool call
    // that is open and a cancelled run start nothing.
    for state in ["unfinished", "unknown", "committed", "action", "cancelled"] {
        let mut h = harness(&[OK], 1).await;
        let attempt = h.first().await;
        let mut open = None;
        match state {
            "unfinished" => open = Some(attempt),
            "unknown" => drop(attempt),
            "committed" => {
                attempt.commit();
                finish(attempt).await;
            }
            _ => finish(attempt).await,
        }
        if state == "action" {
            let mut log = ActionLog::new(project(), None);
            log.request(0, NativeActionId::new("call_1").unwrap());
            h.actions = log.report(run(), trace());
        }
        if state == "cancelled" {
            h.budget.cancel();
        }
        let outcome = h.ask(&mut h.recovery(), &request_for(&h)).await;
        assert_eq!(outcome.unwrap().name(), "unavailable", "{state}");
        assert_eq!((h.reads(), h.script.sends()), (0, 1), "{state}");
        drop(open);
    }
}

fn request_for(h: &Harness) -> Vec<u8> {
    h.case("omitted_error").0
}
