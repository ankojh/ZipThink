//! Isolated replay: admission, recorded tools and isolation between trials.

use std::{
    fs,
    io::ErrorKind,
    net::TcpListener,
    path::Path,
    sync::{Arc, Mutex},
};

use serde_json::{Value, json};
use zipthink_core::{Event, EventSink, NativeActionId, NativeEnvelope, Protocol, SinkError};
use zipthink_eval::{
    ReplayContext, ReplayMode, Suite,
    cases::Part,
    freeze,
    replay::{DenyReason, SendError, admit},
};
use zipthink_fixtures::{DivergenceKind, Scenario};

fn repo(path: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

fn suite() -> Suite {
    Suite::load(&repo("fixtures/replay/suite")).unwrap()
}

fn scenario() -> Scenario {
    let path = repo("fixtures/replay/scenarios/replay-tools.json");
    Scenario::from_json(&fs::read(path).unwrap()).unwrap()
}

#[derive(Default)]
struct Events(Mutex<Vec<Event>>);

impl EventSink for Events {
    fn emit(&self, event: Event) -> Result<(), SinkError> {
        self.0.lock().unwrap().push(event);
        Ok(())
    }
}

fn offline(suite: &Suite, events: Arc<Events>) -> ReplayContext {
    let case = suite.case("replay-tools").unwrap();
    ReplayContext::new(case, ReplayMode::Offline(scenario()), events).unwrap()
}

/// Counts what reaches a local listener that nothing should call.
struct Outbound(TcpListener);

impl Outbound {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        Self(listener)
    }

    fn url(&self) -> String {
        format!("http://{}/hook", self.0.local_addr().unwrap())
    }

    fn calls(&self) -> usize {
        std::iter::from_fn(|| match self.0.accept() {
            Ok(_) => Some(()),
            Err(error) => {
                assert_eq!(error.kind(), ErrorKind::WouldBlock);
                None
            }
        })
        .count()
    }
}

fn message() -> NativeEnvelope {
    let body = br#"{"model":"mock-small","messages":[{"role":"user","content":"go"}]}"#;
    NativeEnvelope::parse(Protocol::AnthropicMessages, body.to_vec()).unwrap()
}

/// The tool call of the next scripted response.
async fn next_call(trial: &mut ReplayContext) -> (NativeActionId, String, String) {
    let response = trial.send(message()).await.unwrap();
    let body: Value = serde_json::from_slice(response.bytes()).unwrap();
    let block = &body["content"][0];
    (
        NativeActionId::new(block["id"].as_str().unwrap()).unwrap(),
        block["name"].as_str().unwrap().to_owned(),
        block["input"].to_string(),
    )
}

fn id(text: &str) -> NativeActionId {
    NativeActionId::new(text).unwrap()
}

#[tokio::test]
async fn test_d02_1() {
    let outbound = Outbound::new();
    let mock = ReplayMode::Offline(scenario());
    let paid = ReplayMode::PaidReadOnly {
        connection: zipthink_core::policy::Alias::new("anthropic").unwrap(),
    };
    // Admission sees the case values only, so nothing can have been loaded.
    let spec = suite().cases()[0].spec().clone();
    let mut remote = spec.clone();
    remote.public.messages[0].parts.push(
        serde_json::from_value::<Part>(json!({"kind": "attachment", "id": "image",
            "trust": "untrusted", "name": "a.png", "path": outbound.url()}))
        .unwrap(),
    );
    let denied = admit(&remote, &mock).unwrap_err();
    assert_eq!(denied.reason, DenyReason::RemoteResource);
    assert!(!format!("{denied} {denied:?}").contains("hook"));

    let with_text = |text: Value| {
        let mut case = spec.clone();
        case.public.messages[0].parts.push(
            serde_json::from_value::<Part>(json!({"kind": "text", "id": "more",
                "trust": "untrusted", "text": text.to_string()}))
            .unwrap(),
        );
        admit(&case, &mock).map_err(|denied| denied.reason)
    };
    assert_eq!(
        with_text(json!({"type": "web_search_20250305", "name": "web_search"})),
        Err(DenyReason::HostedTool)
    );
    assert_eq!(
        with_text(json!({"callback_url": outbound.url()})),
        Err(DenyReason::Callback)
    );
    assert_eq!(
        with_text(json!([{"source": {"type": "url", "url": outbound.url()}}])),
        Err(DenyReason::RemoteResource)
    );
    // A URL in prose or in plain data is inert.
    assert_eq!(with_text(json!({"homepage": outbound.url()})), Ok(()));
    assert_eq!(
        admit(&spec, &paid).unwrap_err().reason,
        DenyReason::ConnectionNotAllowed
    );
    for case in Suite::load(&repo("fixtures/suites/core")).unwrap().cases() {
        admit(case.spec(), &mock).unwrap();
    }

    // A mock-only case runs in process.
    let suite = suite();
    let mut trial = offline(&suite, Arc::default());
    next_call(&mut trial).await;
    let hosted = br#"{"model":"mock-small","messages":[],"mcp_servers":[{}]}"#;
    let hosted = NativeEnvelope::parse(Protocol::AnthropicMessages, hosted.to_vec()).unwrap();
    assert!(matches!(
        trial.send(hosted).await,
        Err(SendError::Denied(_))
    ));
    assert_eq!(trial.script().unwrap().sends(), 1);
    let sent = serde_json::to_string(trial.input()).unwrap();
    assert!(!sent.contains("PRIVATE") && !sent.contains("toolu_"));
    assert_eq!(outbound.calls(), 0);
}

#[test]
fn test_d02_2() {
    let suite = suite();
    let lint = r#"{"name":"lint"}"#;
    let note = r#"{ "content": "lint fixed", "path": "note.txt" }"#;
    let trial = || offline(&suite, Arc::default());

    let mut ok = trial();
    let first = ok.replay_step(1, &id("a"), "run_check", lint).unwrap();
    assert!(first.is_error);
    assert_eq!(first.call_id, id("a"));
    assert_eq!(first.recorded_call_id, id("toolu_first"));
    let second = ok.replay_step(2, &id("b"), "write_file", note).unwrap();
    assert!(!second.is_error);
    assert_eq!(second.content, "written");

    let diverges = |turn, name: &str, arguments: &str| {
        let mut trial = trial();
        let error = trial
            .replay_step(turn, &id("a"), name, arguments)
            .unwrap_err();
        // It stays diverged, even for the right call.
        assert_eq!(
            trial.replay_step(1, &id("c"), "run_check", lint),
            Err(error.clone())
        );
        assert_eq!(trial.finish().unwrap_err(), error);
        assert_eq!(error.index, 0);
        let shown = format!("{error} {error:?}");
        assert!(
            !shown.contains("lint") && !shown.contains("SECRET"),
            "{shown}"
        );
        error.kind
    };
    // Reversed, then single changes, including ones a lax JSON reader hides.
    assert_eq!(diverges(2, "write_file", note), DivergenceKind::OutOfOrder);
    assert_eq!(diverges(2, "run_check", lint), DivergenceKind::OutOfOrder);
    for changed in [
        r#"{"name":"lint "}"#,
        r#"{"name":"SECRET","name":"lint"}"#,
        r#"{"name":"lint","n":1}"#,
    ] {
        assert_eq!(
            diverges(1, "run_check", changed),
            DivergenceKind::ArgumentsChanged
        );
    }
    assert_eq!(diverges(1, "SECRET", lint), DivergenceKind::UnknownTool);

    let mut repeated = trial();
    repeated
        .replay_step(1, &id("a"), "run_check", lint)
        .unwrap();
    let error = repeated
        .replay_step(2, &id("a"), "write_file", note)
        .unwrap_err();
    assert_eq!((error.kind, error.index), (DivergenceKind::RepeatedCall, 1));

    let mut short = trial();
    short.replay_step(1, &id("a"), "run_check", lint).unwrap();
    let error = short.finish().unwrap_err();
    assert_eq!(
        (error.kind, error.index),
        (DivergenceKind::UnconsumedStep, 1)
    );

    // Number spelling and big integers are never rounded together.
    let mut tools = zipthink_fixtures::ToolReplay::new("n", {
        let mut steps = suite.cases()[0].spec().simulator.recorded_tools.clone();
        steps[0].arguments = r#"{"n":12345678901234567890123}"#.into();
        steps
    });
    let error = tools
        .step(1, &id("a"), "run_check", r#"{"n":12345678901234567890124}"#)
        .unwrap_err();
    assert_eq!(error.kind, DivergenceKind::ArgumentsChanged);
}

/// Drives one whole trial and returns its events without their IDs.
async fn run(trial: &mut ReplayContext) -> Vec<String> {
    let mut results = Vec::new();
    for turn in [1, 2] {
        let (call, name, arguments) = next_call(trial).await;
        let result = trial.replay_step(turn, &call, &name, &arguments).unwrap();
        results.push(format!("{turn} {name} {}", result.is_error));
    }
    let answer = trial.send(message()).await.unwrap();
    results.push(String::from_utf8(answer.bytes().to_vec()).unwrap());
    results
}

#[tokio::test]
async fn test_d02_3() {
    let dir = tempfile::tempdir().unwrap();
    let sentinel = dir.path().join("sentinel.txt");
    fs::write(&sentinel, "unchanged").unwrap();

    // The recorded write names the sentinel.
    let copy = dir.path().join("suite");
    fs::create_dir(&copy).unwrap();
    for name in ["manifest.json", "history.json", "replay-tools.json"] {
        fs::copy(repo("fixtures/replay/suite").join(name), copy.join(name)).unwrap();
    }
    let edit = |name: &str, change: &dyn Fn(&mut Value)| {
        let mut value: Value = serde_json::from_slice(&fs::read(copy.join(name)).unwrap()).unwrap();
        change(&mut value);
        fs::write(copy.join(name), value.to_string()).unwrap();
    };
    let write = json!({"path": sentinel, "content": "lint fixed"}).to_string();
    edit("replay-tools.json", &|case| {
        case["simulator"]["recorded_tools"][1]["arguments"] = json!(write);
    });
    edit("manifest.json", &|manifest| manifest["revision"] = json!(2));
    let suite = freeze(&copy).unwrap();
    let mut scripted = scenario();
    let response = scripted.steps[1].response.as_mut().unwrap();
    let text = response.chunks[0].text.as_mut().unwrap();
    *text = text.replace("note.txt", sentinel.to_str().unwrap());
    let trial = |events: Arc<Events>| {
        let mode = ReplayMode::Offline(scripted.clone());
        ReplayContext::new(&suite.cases()[0], mode, events).unwrap()
    };

    let mut seen = Vec::new();
    for _ in 0..2 {
        let events = Arc::new(Events::default());
        let mut context = trial(events.clone());
        let output = context.output_dir().to_owned();
        let mode =
            std::os::unix::fs::PermissionsExt::mode(&output.metadata().unwrap().permissions());
        assert_eq!(mode & 0o777, 0o700);
        // Removal unlinks this and leaves what it points to.
        std::os::unix::fs::symlink(dir.path(), output.join("link")).unwrap();
        let results = run(&mut context).await;
        let report = context.finish().unwrap();
        assert!(!output.exists());
        let events: Vec<_> = (events.0.lock().unwrap().iter())
            .map(|e| (e.kind, e.stage, e.at_unix_ms, e.delivery))
            .collect();
        assert_eq!(events.len(), 6);
        seen.push((results, events, report));
    }
    assert_eq!(seen[0], seen[1]);
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "unchanged");

    // A trial cancelled half way leaves the next one at its first response.
    let mut cancelled = trial(Arc::default());
    let output = cancelled.output_dir().to_owned();
    let other = trial(Arc::default());
    assert_ne!(other.output_dir(), output);
    next_call(&mut cancelled).await;
    drop(cancelled);
    assert!(!output.exists());
    let mut next = other;
    assert_eq!(next_call(&mut next).await.1, "run_check");
    assert_eq!(
        next.finish().unwrap_err().kind,
        DivergenceKind::UnconsumedStep
    );
}
