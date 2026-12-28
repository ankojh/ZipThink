//! Run contract and error types.

use std::{
    collections::BTreeSet,
    fs,
    path::Path,
    pin::pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
    time::Duration,
};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use zipthink_core::*;

const REQUEST_ID: &str = "req_abc123";

fn contract(path: &str) -> Vec<u8> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/v1");
    fs::read(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn scope() -> Scope {
    Scope {
        principal: PrincipalId::new("prn_test").unwrap(),
        project: ProjectId::new("prj_test").unwrap(),
        operations: BTreeSet::from([Operation::Run]),
    }
}

fn parse(bytes: &[u8]) -> NativeEnvelope {
    NativeEnvelope::parse(Protocol::OpenaiResponses, bytes).unwrap()
}

fn request(header: RunHeader) -> RunRequest {
    let native = parse(&contract("examples/responses-request.json"));
    RunRequest::new(TraceId::generate().unwrap(), scope(), header, native).unwrap()
}

/// The mock futures never wait.
fn ready<T>(future: impl Future<Output = T>) -> T {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("mock future was not ready"),
    }
}

#[test]
fn test_a02_1() {
    let compact =
        br#"{"model":"m","input":[{"role":"user","content":[{"type":"input_text","text":"hi"}]},{"type":"function_call_output","output":"x"},{"type":"new_block","content":"y"}]}"#;
    let spaced = br#"{ "model" : "m",
        "input" : [ { "role" : "user", "content" : [ { "type" : "input_text", "text" : "hi" } ] },
        { "type" : "function_call_output", "output" : "x" }, { "type" : "new_block", "content" : "y" } ] }"#;
    let (a, b) = (parse(compact), parse(spaced));
    assert_eq!(a.view(), b.view());
    assert_eq!(a.bytes(), compact);
    assert_eq!(b.bytes(), spaced);
    assert_eq!(
        b.block_bytes(0).unwrap(),
        br#"{ "type" : "input_text", "text" : "hi" }"#
    );
    let kinds: Vec<_> = a.view().blocks.iter().map(|block| block.kind).collect();
    assert_eq!(
        kinds,
        [BlockKind::Text, BlockKind::ToolResult, BlockKind::Other]
    );
    assert!(!format!("{a:?} {:?}", a.view()).contains("hi"));
    assert!(
        NativeEnvelope::parse(
            Protocol::OpenaiResponses,
            &br#"{"input":[],"input":[]}"#[..]
        )
        .is_err()
    );

    assert!(ProjectId::new("").is_err());
    let trace = TraceId::new("trc_test").unwrap();
    let error = RunHeader::from_json(br#"{"version":"2","new_shape":true}"#, &trace).unwrap_err();
    assert_eq!(error.safe().code, ErrorCode::UnsupportedVersion);
    // Construction is the only way to get a request, so no provider can see these.
    let header = RunHeader {
        version: "2".into(),
        ..RunHeader::default()
    };
    let error = RunRequest::new(trace.clone(), scope(), header, a.clone()).unwrap_err();
    assert_eq!(error.http_status(), 422);
    assert_eq!(error.safe().delivery, DeliveryState::NotSent);
    let mut denied = scope();
    denied.operations.clear();
    let error = RunRequest::new(trace, denied, RunHeader::default(), a).unwrap_err();
    assert_eq!(error.safe().code, ErrorCode::Denied);
}

#[test]
fn test_a02_2() {
    let key = "sk-SYNTHETIC-SECRET-MARKER";
    let body = format!(r#"{{"error":{{"message":"rate limited for key {key}"}}}}"#);
    let error = RunError::upstream(
        TraceId::new("trc_test").unwrap(),
        429,
        Some(UpstreamRequestId::new(REQUEST_ID).unwrap()),
    )
    .with_upstream_body(parse(body.as_bytes()));

    let json = serde_json::to_value(&error).unwrap();
    assert_eq!(json["origin"], "provider");
    assert_eq!(json["upstream_status"], 429);
    assert_eq!(json["upstream_request_id"], REQUEST_ID);
    assert_eq!(error.http_status(), 429);
    for shown in [json.to_string(), format!("{error:?} {error:#?} {error}")] {
        assert!(!shown.contains(key), "leaked: {shown}");
    }
    assert!(std::error::Error::source(&error).is_none());
    assert_eq!(error.upstream_body().unwrap().bytes(), body.as_bytes());

    let response = parse(br#"{"output":[{"type":"message","content":[{"type":"output_text","text":"All tests pass."}]}]}"#)
        .with_upstream(Upstream {
            status: 200,
            request_id: None,
        });
    let outcome = RunOutcome::delivered(&request(RunHeader::default()), &response);
    assert_eq!(outcome.delivery, DeliveryState::Completed);
    assert_eq!(outcome.task, TaskOutcome::Unknown);
    assert_eq!(outcome.usage.input_tokens, Measure::Unknown);
}

struct FixedProvider(Mutex<Vec<RunId>>);

impl Provider for FixedProvider {
    fn send(&self, request: RunRequest) -> BoxFuture<'_, Result<NativeEnvelope, RunError>> {
        Box::pin(async move {
            self.0.lock().unwrap().push(request.run_id().clone());
            Ok(parse(br#"{"output":[]}"#))
        })
    }
}

struct BrokenStore;

impl Store for BrokenStore {
    fn append(&self, _: Event) -> BoxFuture<'_, Result<u64, StoreError>> {
        Box::pin(async { Err(StoreError::Unavailable) })
    }
}

/// Validates an example against its schema and round-trips it through `T`.
fn round_trip<T: Serialize + DeserializeOwned>(name: &str) -> String {
    let schema: Value = serde_json::from_slice(&contract(&format!("{name}.schema.json"))).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let example = contract(&format!("examples/{name}.json"));
    let typed: T = serde_json::from_slice(&example).unwrap();
    let written = serde_json::to_string(&typed).unwrap();
    let before: Value = serde_json::from_slice(&example).unwrap();
    let after: Value = serde_json::from_str(&written).unwrap();
    assert_eq!(before, after, "{name} changed");
    assert!(
        validator.is_valid(&after),
        "{name} does not match its schema"
    );
    let mut extra = after;
    extra["unnamespaced"] = json!(true);
    assert!(!validator.is_valid(&extra));
    written
}

#[test]
fn test_a02_3() {
    let provider = Arc::new(FixedProvider(Mutex::default()));
    let dynamic: Arc<dyn Provider> = provider.clone();
    let header: RunHeader = RunHeader::from_json(
        &contract("examples/run-header.json"),
        &TraceId::new("t").unwrap(),
    )
    .unwrap();
    let (first, second) = (request(header.clone()), request(header));
    assert_eq!(first.task_id(), second.task_id());
    for run in [first.clone(), second] {
        ready(dynamic.send(run)).unwrap();
    }
    let sent = provider.0.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_ne!(sent[0], sent[1]);

    // The extension value keeps its spacing and number text.
    let ticket = r#"{"id": "CI-01",  "priority": 2.50}"#;
    assert_eq!(first.extensions().get("acme.ticket"), Some(ticket));
    assert!(round_trip::<RunHeader>("run-header").contains(ticket));
    round_trip::<RunMeta>("run");
    round_trip::<RunOutcome>("run-outcome");
    round_trip::<SafeError>("error");
    round_trip::<Event>("event");
    round_trip::<SourceMapping>("source");
    round_trip::<BriefV1>("brief");
    round_trip::<ContextRequest>("context-request");
    round_trip::<zipthink_decision::DecisionV1>("decision");
    let native = contract("examples/responses-request.json");
    assert_eq!(first.native().bytes(), native);
    assert_eq!(first.native().view().blocks.len(), 4);
    let meta = serde_json::to_string(&first.meta()).unwrap();
    assert!(meta.contains(ticket) && !meta.contains("API_BASE_URL"));

    let at = Moment {
        unix_ms: 1,
        monotonic: Duration::ZERO,
    };
    let store: Arc<dyn Store> = Arc::new(BrokenStore);
    let event = Event::new(&first, at, Stage::Validation, EventKind::Admitted);
    let failure = ready(store.append(event)).unwrap_err();
    let error = failure.into_run_error(first.trace_id().clone());
    assert_eq!(error.safe().code, ErrorCode::StoreUnavailable);
    assert_eq!(error.safe().stage, Stage::Storage);
}
