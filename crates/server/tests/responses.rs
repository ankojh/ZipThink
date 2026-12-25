//! Native Responses and continuation over real sockets, against the mock.

use std::{net::SocketAddr, sync::Arc};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{sync::Semaphore, task::JoinHandle};
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{
    ActionLog, Event, EventKind, InstallationConfig, Limit, LimitScope, NativeEnvelope,
    PageRequest, PrincipalId, ProjectId, Protocol, RunId, RunStore, StoreError, TraceId, Trust,
    builtin_registry,
    capability::{NativeFeatures, Target, resolve_capabilities},
    policy::{Storage, Usd},
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::{Transport, openai::responses};
use zipthink_runtime::Coordinator;
use zipthink_server::{
    Authenticator, Gateway, MAX_CONCURRENT_CALLS, Messages, MessagesParts, RESPONSES_PATH,
    Shutdown, SystemClock, bind, responses_routes,
};
use zipthink_store::{MemoryStore, Persistence, ResponseOwner, SqliteStore, resolve};
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const KEY: &str = "zt-test-project-key-0123456789";
const TURN1: &str = include_str!("../../../fixtures/openai/responses/turn1.json");
const EVENTS: &str = include_str!("../../../fixtures/openai/responses/turn1.sse");
const TURN2: &str = include_str!("../../../fixtures/openai/responses/turn2.json");
const ANSWER: &str = include_str!("../../../fixtures/openai/responses/turn2-response.json");
const FAILED: &str = include_str!("../../../fixtures/openai/responses/failed.sse");
const PRICES: &str = include_str!("../../../config/prices/synthetic.json");
const P: &str = "prj_test";
const Q: &str = "prj_other";
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// A request that keeps nothing at the provider.
const STATELESS: &str =
    r#"{"model":"mock-small","max_output_tokens":64,"store":false,"input":"hi"}"#;
const JSON: &str = "application/json";
const SSE: &str = "text/event-stream";

/// The mock provider and the installation's files, which outlive a restart.
struct World {
    directory: TempDir,
    config: InstallationConfig,
    clock: FakeClock,
    script: Arc<Script>,
    _upstream: MockServer,
}

/// What one process holds of the installation.
struct Process {
    store: Arc<SqliteStore>,
    ledger: Ledger,
}

async fn cap(ledger: &Ledger, project: &str, nanos: u64) {
    let limit = Limit::Cap(Usd::from_nanos(nanos).unwrap());
    let project = ProjectId::new(project).unwrap();
    let set = ledger.set_limit(project, LimitScope::Project, limit);
    set.await.unwrap();
}

struct Server {
    addr: String,
    route: Arc<Messages>,
    shutdown: Shutdown,
    serving: JoinHandle<()>,
}

/// One mock answer per `(content type, chunks)`, in order.
async fn world(replies: &[(&str, &[(u64, &str)])]) -> World {
    let steps: Vec<Value> = replies
        .iter()
        .enumerate()
        .map(|(number, (kind, chunks))| {
            let chunks: Vec<Value> = chunks
                .iter()
                .map(|(delay, text)| json!({ "delay_ms": delay, "text": text }))
                .collect();
            json!({
                "id": format!("s{number}"), "method": "POST", "path": RESPONSES_PATH,
                "response": { "headers": { "content-type": kind }, "chunks": chunks },
            })
        })
        .collect();
    let scenario = json!({ "version": 1, "name": "responses", "steps": steps });
    let scenario: Scenario = serde_json::from_value(scenario).unwrap();
    let script = Script::new(scenario).unwrap();
    script.record_requests();
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let upstream = MockServer::bind(script.clone(), Arc::new(SystemClock::default()), addr)
        .await
        .unwrap();
    // `openai` is approved for stored responses; `other` is too, under another
    // name; `plain` is not.
    let connections: String = [("openai", true), ("other", true), ("plain", false)]
        .map(|(alias, approved)| {
            format!(
                "  - {{alias: {alias}, provider: mock, base_url: \"http://{}\", \
                 auth: {{kind: none}}, models: [mock-small, mock-small-2026-01-01], \
                 allow_stored_responses: {approved}}}\n",
                upstream.addr()
            )
        })
        .concat();
    let yaml = format!(
        "version: 1\nproject: {P}\nselected: openai\nconnections:\n{connections}openai: openai\n\
         policy:\n  version: 1\n  mode: observe\n  limits:\n    deadline_ms: 30000\n    \
         max_spend_usd: \"3\"\n  privacy:\n    allowed_connections: [openai, other, plain]\n"
    );
    World {
        directory: tempfile::tempdir().unwrap(),
        config: InstallationConfig::from_yaml(yaml.as_bytes()).unwrap(),
        clock: FakeClock::new(),
        script,
        _upstream: upstream,
    }
}

impl World {
    async fn start(&self) -> Process {
        let policy = self.config.effective_policy().policy().clone();
        let data = self.directory.path().join("data");
        let clock = Arc::new(self.clock.clone());
        let Ok(Persistence::Metadata(store, _)) = resolve(&policy, &data, None, clock).await else {
            panic!("expected metadata storage")
        };
        let clock = Arc::new(SystemClock::default());
        let ledger = Ledger::open(store.clone(), clock).await.unwrap();
        for project in [P, Q] {
            cap(&ledger, project, 10_000_000_000).await;
        }
        Process { store, ledger }
    }

    /// The route on connection `alias`, for `project`'s key.
    async fn serve(&self, process: &Process, alias: &str, project: &str) -> Server {
        let storage = self.config.effective_policy().policy().storage;
        self.serve_with(process, alias, project, storage).await
    }

    /// With `Storage::None`, as `serve` runs it: no store and no ledger.
    async fn serve_with(
        &self,
        process: &Process,
        alias: &str,
        project: &str,
        storage: Storage,
    ) -> Server {
        let clock = Arc::new(SystemClock::default());
        let connection = self.config.connection(alias).unwrap();
        let mut policy = self.config.effective_policy().policy().clone();
        policy.storage = storage;
        let stored = storage != Storage::None;
        let runs: Arc<dyn RunStore> = match stored {
            true => process.store.clone(),
            false => Arc::new(MemoryStore::new(clock.clone())),
        };
        let parts = MessagesParts {
            coordinator: Coordinator::new(clock.clone(), Some(process.ledger.clone())),
            store: runs,
            capture: None,
            transport: Some(Transport::new(connection, Arc::new(|_| None)).unwrap()),
            provider: "mock".into(),
            prices: RateSheet::parse(PRICES).unwrap(),
            price_connection: "mock".into(),
            policy,
            registry: builtin_registry().unwrap(),
            sink: None,
            clock,
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT_CALLS)),
        };
        let kept = stored.then(|| process.store.clone());
        let route = Messages::responses(parts, None, connection, kept);
        let project = ProjectId::new(project).unwrap();
        let auth = Authenticator::new(project, Arc::new(FakeClock::new()));
        let auth = Arc::new(auth.with_project_key(KEY).unwrap());
        let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let addr = listener.addr().to_string();
        let gateway = Gateway::new(auth).native_routes(responses_routes(Some(route.clone())));
        let shutdown = Shutdown::new();
        let stop = shutdown.clone();
        let serving = tokio::spawn(async move {
            let _ = gateway.serve(listener, stop).await;
        });
        Server {
            addr,
            route,
            shutdown,
            serving,
        }
    }
}

impl Server {
    async fn open(&self, body: &str) -> LoopbackClient {
        let bearer = format!("Bearer {KEY}");
        let headers = [("authorization", bearer.as_str()), ("content-type", JSON)];
        let body = body.as_bytes();
        let send = LoopbackClient::send_with(&self.addr, "POST", RESPONSES_PATH, &headers, body);
        within(send).await.unwrap()
    }

    async fn post(&self, body: &str) -> (u16, Vec<u8>) {
        let mut client = self.open(body).await;
        let mut bytes = Vec::new();
        within(async {
            while let Ok(Some(chunk)) = client.chunk().await {
                bytes.extend(chunk);
            }
        })
        .await;
        (client.status(), bytes)
    }

    /// The status, field and reason of a refusal, which never repeats an ID.
    async fn refused(&self, body: &str) -> (u16, String, String) {
        let (status, reply) = self.post(body).await;
        let text = String::from_utf8(reply).unwrap();
        assert!(!text.contains("resp_"), "{text}");
        let reply: Value = serde_json::from_str(&text).unwrap();
        let field = &reply["error"]["fields"][0];
        let part = |key: &str| field[key].as_str().unwrap_or_default().to_owned();
        (status, part("field"), part("reason"))
    }

    async fn stop(self) {
        self.shutdown.trigger();
        self.serving.await.unwrap();
        self.route.drain().await;
    }
}

impl Process {
    /// Waits for `count` runs of `P` to end and returns the reason of each.
    async fn ended(&self, count: usize) -> Vec<String> {
        let project = ProjectId::new(P).unwrap();
        within(async {
            loop {
                let page = PageRequest::first(PageRequest::MAX_LIMIT);
                let mut last: Vec<Event> = Vec::new();
                for run in self.store.runs(project.clone(), page).await.unwrap() {
                    let events = self.store.events(project.clone(), run.id, 0, 100);
                    let events = events.await.unwrap();
                    last.extend(events.into_iter().map(|(_, event)| event).next_back());
                }
                last.retain(|e| matches!(e.kind, EventKind::Delivered | EventKind::Failed));
                if last.len() == count {
                    let reason = |e: &Event| e.reason_code.as_ref().unwrap().as_str().to_owned();
                    let mut reasons: Vec<String> = last.iter().map(reason).collect();
                    reasons.sort_unstable();
                    return reasons;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
    }

    /// Money that is held or unresolved, and money that is paid.
    async fn money(&self) -> (u128, u128) {
        let project = ProjectId::new(P).unwrap();
        let balance = self.ledger.balance(project, LimitScope::Project);
        let balance = balance.await.unwrap();
        let open = balance.held.nanos() + balance.unresolved.nanos();
        (open.into(), balance.paid.nanos().into())
    }
}

fn unknown() -> (u16, String, String) {
    let (field, reason) = ("previous_response_id", "unknown_response");
    (404, field.into(), reason.into())
}

/// Ownership of a continuation: principal, project, connection and expiry.
#[tokio::test]
async fn test_i02_1() {
    let turn2: (&str, &[(u64, &str)]) = (JSON, &[(0, ANSWER)]);
    let world = world(&[(SSE, &[(0, EVENTS)]), turn2, turn2, turn2]).await;
    let process = world.start().await;
    let owner = world.serve(&process, "openai", P).await;
    assert_eq!(owner.post(TURN1).await.0, 200);
    process.ended(1).await;
    let money = process.money().await;

    let foreign = world.serve(&process, "openai", Q).await;
    assert_eq!(foreign.refused(TURN2).await, unknown());
    let changed = world.serve(&process, "other", P).await;
    assert_eq!(changed.refused(TURN2).await, unknown());
    let never = TURN2.replace("resp_1", "resp_never_seen");
    assert_eq!(owner.refused(&never).await, unknown());
    // The stored row also names the principal and holds no other's claim.
    let someone = ResponseOwner {
        project: ProjectId::new(P).unwrap(),
        principal: PrincipalId::new("someone_else").unwrap(),
        connection: zipthink_core::Fingerprint::of(&[]),
    };
    let found = process
        .store
        .response_history(&someone, "resp_1", "mock-small");
    let found = found.await;
    assert_eq!(found, Err(StoreError::NotFound));

    // Without approval nothing is stored or continued; stateless goes on.
    let plain = world.serve(&process, "plain", P).await;
    let (_, field, reason) = plain.refused(TURN2).await;
    assert_eq!(
        (field.as_str(), reason.as_str()),
        ("previous_response_id", "continuation_not_approved")
    );
    // Left out, `store` is true at the provider.
    assert_eq!(plain.refused(TURN1).await.1, "store");
    let memory = world.serve_with(&process, "openai", P, Storage::None).await;
    assert_eq!(memory.refused(TURN1).await.1, "store");
    let (status, _, reason) = memory.refused(TURN2).await;
    assert_eq!(
        (status, reason.as_str()),
        (422, "not_available_with_storage_none")
    );
    assert_eq!(world.script.sends(), 1);
    assert_eq!(process.money().await, money);
    assert_eq!(plain.post(STATELESS).await.0, 200);

    // The owner still continues after a restart on the same files.
    for server in [owner, foreign, changed, plain, memory] {
        server.stop().await;
    }
    let Process { store, ledger } = process;
    drop(ledger);
    within(async {
        let mut store = store;
        loop {
            match Arc::try_unwrap(store) {
                Ok(last) => break last.close().await,
                Err(shared) => store = shared,
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    let process = world.start().await;
    let owner = world.serve(&process, "openai", P).await;
    assert_eq!(owner.post(TURN2).await, (200, ANSWER.into()));
    assert_eq!(world.script.sends(), 3);

    // After the provider's retention the ID is unknown.
    world.clock.advance_to(31 * DAY_MS);
    assert_eq!(owner.refused(TURN2).await, unknown());
    assert_eq!(world.script.sends(), 3);
}

/// Items, calls and opaque state of two turns pass unchanged.
#[tokio::test]
async fn test_i02_2() {
    // The observer is fed a byte at a time.
    let mut observer = responses::Observer::new(Some(1 << 20));
    for byte in EVENTS.as_bytes() {
        observer.observe_chunk(std::slice::from_ref(byte));
    }
    assert!(observer.is_complete());
    let ids: Vec<String> = observer
        .tool_calls()
        .into_iter()
        .map(|call| {
            assert!(call.complete);
            call.id.unwrap().as_str().to_owned()
        })
        .collect();
    assert_eq!(ids, ["call_1", "call_2"]);
    let kept = observer.ended().unwrap().kept.clone().unwrap();
    assert_eq!((kept.id.as_str(), kept.tokens), ("resp_1", Some(50)));

    // Outputs of an earlier turn's calls are unmatched claims, never confirmed.
    let mut log = ActionLog::new(ProjectId::new(P).unwrap(), None);
    responses::transcript(TURN2.as_bytes(), &mut log, Trust::Untrusted);
    let report = log.report(RunId::new("run_t").unwrap(), TraceId::new("trc_t").unwrap());
    assert_eq!((report.unmatched_results, report.actions.len()), (2, 0));

    // The one published capability row: unstored text, unedited.
    let text = NativeEnvelope::opaque(Protocol::OpenaiResponses, STATELESS.as_bytes());
    let target = Target {
        provider: "mock",
        endpoint: RESPONSES_PATH,
        api_version: Some("v1"),
    };
    let registry = builtin_registry().unwrap();
    let row = resolve_capabilities(&registry, &target, &NativeFeatures::of(&text));
    assert_eq!(row.fixture_id.as_deref(), Some("mock-responses-text"));
    assert!(row.allowed_ops.is_empty());

    // The mock holds its body open: the next turn needs only the terminal event.
    let held: &[(u64, &str)] = &[(0, EVENTS), (20_000, "data: [DONE]\n\n")];
    let world = world(&[(SSE, held), (JSON, &[(0, ANSWER)])]).await;
    let process = world.start().await;
    let server = world.serve(&process, "openai", P).await;
    let mut first = server.open(TURN1).await;
    let mut seen = Vec::new();
    within(async {
        while seen.len() < EVENTS.len() {
            seen.extend(first.chunk().await.unwrap().unwrap());
        }
    })
    .await;
    assert_eq!(seen, EVENTS.as_bytes());
    assert_eq!(server.post(TURN2).await, (200, ANSWER.into()));
    let sent = world.script.requests();
    assert_eq!(sent[0].body, TURN1.as_bytes());
    // Same item order, call IDs, previous ID and opaque block, byte for byte.
    assert_eq!(sent[1].body, TURN2.as_bytes());
    assert_eq!(sent[1].path, RESPONSES_PATH);
}

/// Failure, settlement of billed history, and what may not be sent.
#[tokio::test]
async fn test_i02_3() {
    let incomplete = ANSWER
        .replace("resp_2", "resp_3")
        .replace(r#""status": "completed", "previous"#, r#""status": "incomplete", "incomplete_details": {"reason": "max_output_tokens"}, "previous"#);
    let whole = TURN1.replace(r#""stream": true,"#, "");
    let long = ANSWER
        .replace("resp_2", "resp_long")
        .replace(r#""input_tokens": 1000"#, r#""input_tokens": 300000"#);
    let failed_body = r#"{"id":"resp_f","object":"response","status":"failed","error":{"code":"server_error"},"output":[]}"#;
    let replies: &[(&str, &[(u64, &str)])] = &[
        (SSE, &[(0, FAILED)]),
        (JSON, &[(0, failed_body)]),
        (SSE, &[(0, EVENTS)]),
        (JSON, &[(0, ANSWER)]),
        (JSON, &[(0, &incomplete)]),
        (JSON, &[(0, &long)]),
        (JSON, &[(0, ANSWER)]),
    ];
    let world = world(replies).await;
    let process = world.start().await;
    let server = world.serve(&process, "openai", P).await;

    // Finished text, then a failure and a late error: not a success, one send,
    // the hold stays and the response cannot be continued.
    let stream = TURN1.replace("Why did CI fail?", "Fix it");
    assert_eq!(server.post(&stream).await, (200, FAILED.into()));
    assert_eq!(process.ended(1).await, ["stream_error"]);
    let (held, paid) = process.money().await;
    assert!(held > 0 && paid == 0);
    let after = TURN2.replace("resp_1", "resp_failed");
    assert_eq!(server.refused(&after).await, unknown());
    // A whole body that says it failed is not an answer either.
    assert_eq!(server.post(&whole).await.0, 200);
    assert_eq!(process.ended(2).await, ["stream_error", "upstream_error"]);
    assert_eq!(world.script.sends(), 2);

    // Reported usage holds the history already, so it is charged once:
    // 20 in and 30 out, then 600 in, 400 cached and 50 out.
    let held = process.money().await.0;
    assert_eq!(server.post(TURN1).await.0, 200);
    process.ended(3).await;
    assert_eq!(server.post(TURN2).await.0, 200);
    process.ended(4).await;
    let first = 20 * 2_000 + 30 * 5_000;
    let second = 600 * 2_000 + 400 * 1_000 + 50 * 5_000;
    assert_eq!(process.money().await, (held, first + second));

    assert_eq!(server.post(TURN2).await.0, 200);
    let reasons = process.ended(5).await;
    assert!(reasons.contains(&"truncated".to_owned()), "{reasons:?}");

    // What cannot be bounded or is run by the provider is never sent.
    for extra in [
        r#""background":true"#,
        r#""conversation":"conv_1""#,
        r#""prompt":{"id":"pmpt_1"}"#,
        r#""tools":[{"type":"web_search"}]"#,
        r#""input":[{"type":"item_reference","id":"msg_1"}]"#,
        r#""input":[{"type":"mcp_approval_response","approval_request_id":"a","approve":true}]"#,
        r#""input":[{"role":"user","content":[{"type":"input_file","file_id":"file_1"}]}]"#,
    ] {
        let body = format!(r#"{{"model":"mock-small","max_output_tokens":64,{extra}}}"#);
        assert_eq!(server.refused(&body).await.0, 422, "{extra}");
    }
    assert_eq!(world.script.sends(), 5);

    // The next turn's bound includes the history. Under a cap that leaves
    // room for a cent, a short history fits and a long one does not.
    assert_eq!(server.post(&whole).await.0, 200);
    process.ended(6).await;
    let (held, paid) = process.money().await;
    let spent = u64::try_from(held + paid).unwrap();
    cap(&process.ledger, P, spent + 10_000_000).await;
    let turn = |previous: &str| {
        format!(
            r#"{{"model":"mock-small","max_output_tokens":64,"previous_response_id":"{previous}","input":"and?"}}"#
        )
    };
    let (status, ..) = server.refused(&turn("resp_long")).await;
    assert_eq!(status, 422);
    // Another model may count the same history higher, so its bound is the
    // whole window.
    let other = turn("resp_3").replace("mock-small", "mock-small-2026-01-01");
    assert_eq!(server.refused(&other).await.2, "over_cap");
    assert_eq!(world.script.sends(), 6);
    assert_eq!(server.post(&turn("resp_3")).await.0, 200);
    assert_eq!(world.script.sends(), 7);
}
