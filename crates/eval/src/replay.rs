//! One isolated trial of one verified case.
//!
//! A [`ReplayContext`] owns everything a trial can change: its scripted
//! provider, frozen clock, ID counter, tool cursor and output directory. Nothing
//! is shared between trials, and dropping it, finished or not, removes the
//! directory. It holds the model-visible input and the recorded tool steps, never
//! the case's private expectations.
//!
//! Offline, the only provider is the in-process mock of `zipthink-fixtures`:
//! there is no way to give a context a connection, a transport or a credential.
//! Paid read-only contexts hold no provider at all; their runner dispatches and
//! calls [`admit`] before it reserves anything.

use std::{collections::BTreeSet, fmt, fs, path::Path, sync::Arc};

use serde::Serialize;
use serde_json::Value;
use tempfile::TempDir;
use zipthink_core::{
    Clock, DeliveryState, Event, EventKind, EventSink, NativeActionId, NativeEnvelope, Operation,
    PrincipalId, ProjectId, Provider, RunError, RunHeader, RunId, RunRequest, Scope, Stage, TaskId,
    TraceId, capability::caller_tool_tokens, policy::Alias,
};
use zipthink_fixtures::{
    DivergenceKind, FrozenClock, MatchedCall, MockProvider, RecordedResult, ReplayDiverged,
    Scenario, Script, ScriptErrorKind, ToolReplay,
};

use crate::cases::{Case, CaseV1, Part, ProviderInput, is_label};

/// Nesting beyond this is refused rather than left unread.
const MAX_DEPTH: usize = 64;

/// Tool types a provider runs itself. A type is one of these, or one of these
/// followed by `_` and a version or suffix.
const HOSTED: [&str; 7] = [
    "web_search",
    "web_fetch",
    "code_execution",
    "tool_search",
    "file_search",
    "code_interpreter",
    "mcp",
];

const CALLBACKS: [&str; 4] = ["callback", "callbacks", "callback_url", "webhook_url"];

/// How a trial may reach a model. There is no default.
#[derive(Debug, Clone)]
pub enum ReplayMode {
    /// Scripted responses only.
    Offline(Scenario),
    /// A runner may send to this connection, spending money. Tools are still
    /// only replayed.
    PaidReadOnly { connection: Alias },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenyReason {
    RemoteResource,
    HostedTool,
    Callback,
    /// The case does not allow its sources to go to this connection.
    ConnectionNotAllowed,
    /// The scripted responses are invalid, repeat or wait on time.
    InvalidScript,
    /// A request that cannot be read cannot be screened.
    UnreadableRequest,
    /// This context has no provider to send with.
    NoProvider,
    OutputDirectory,
}

/// Why nothing was loaded, reserved or sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Denied {
    pub case_id: String,
    pub reason: DenyReason,
    /// A position in the case or request, such as `messages[0].parts[1]`.
    pub at: String,
}

impl Denied {
    fn new(case_id: &str, reason: DenyReason, at: impl Into<String>) -> Self {
        // An unverified case can put anything in its ID.
        let case_id = if is_label(case_id) { case_id } else { "?" };
        Self {
            case_id: case_id.to_owned(),
            reason,
            at: at.into(),
        }
    }
}

impl fmt::Display for Denied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "replay denied: {:?} (case {})",
            self.reason, self.case_id
        )?;
        if !self.at.is_empty() {
            write!(f, " at {}", self.at)?;
        }
        Ok(())
    }
}

impl std::error::Error for Denied {}

/// The one admission check of both modes. It reads the case file's values
/// only: it opens no file and no connection, so it runs before an attachment is
/// loaded and before anything is reserved.
///
/// It refuses structured references: a URL as a path or setting, and JSON that
/// names a hosted tool, a callback or a remote source. A URL in prose or a log
/// is inert text.
pub fn admit(case: &CaseV1, mode: &ReplayMode) -> Result<(), Denied> {
    let deny = |reason, at: String| Err(Denied::new(&case.case_id, reason, at));
    if let ReplayMode::PaidReadOnly { connection } = mode
        && !(case.allowed_connections.iter()).any(|name| name == connection.as_str())
    {
        return deny(
            DenyReason::ConnectionNotAllowed,
            "allowed_connections".into(),
        );
    }
    let document = |text: &str, at: String| {
        let text = text.trim_start();
        if !text.starts_with(['{', '[']) {
            return Ok(());
        }
        match serde_json::from_str::<Value>(text) {
            Ok(value) => match refused(&value, false, 0) {
                Some(reason) => deny(reason, at),
                None => Ok(()),
            },
            Err(_) => Ok(()),
        }
    };
    for (m, message) in case.public.messages.iter().enumerate() {
        for (p, part) in message.parts.iter().enumerate() {
            let at = format!("public.messages[{m}].parts[{p}]");
            match part {
                Part::Attachment { path, .. } if is_url(path) => {
                    return deny(DenyReason::RemoteResource, at);
                }
                Part::Attachment { .. } => {}
                Part::Text { text, .. } => document(text, at)?,
                Part::ToolCall { arguments, .. } => document(arguments, at)?,
                Part::ToolResult { content, .. } => document(content, at)?,
            }
        }
    }
    let simulator = &case.simulator;
    for (n, block) in simulator.omitted.iter().enumerate() {
        if is_url(&block.path) {
            return deny(
                DenyReason::RemoteResource,
                format!("simulator.omitted[{n}]"),
            );
        }
    }
    for (n, tool) in simulator.recorded_tools.iter().enumerate() {
        let at = format!("simulator.recorded_tools[{n}]");
        document(&tool.arguments, at.clone())?;
        document(&tool.result, at)?;
    }
    for (name, value) in &simulator.parameters {
        let reason = if CALLBACKS.contains(&name.as_str()) {
            Some(DenyReason::Callback)
        } else if name == "mcp_servers" {
            Some(DenyReason::HostedTool)
        } else {
            refused(value, true, 0)
        };
        if let Some(reason) = reason {
            // The key is case content, so it is not repeated.
            return deny(reason, "simulator.parameters".into());
        }
    }
    Ok(())
}

/// The same rules for an outgoing request body. Call it before reserving for or
/// sending a request built from a case.
pub fn admit_request(case_id: &str, native: &NativeEnvelope) -> Result<(), Denied> {
    let deny = |reason| Err(Denied::new(case_id, reason, "request"));
    match serde_json::from_slice::<Value>(native.bytes()) {
        Ok(body) => refused(&body, false, 0).map_or(Ok(()), deny),
        Err(_) => deny(DenyReason::UnreadableRequest),
    }
}

/// A scheme or a network path, where a relative file path belongs.
fn is_url(text: &str) -> bool {
    text.starts_with("//")
        || text.split_once(':').is_some_and(|(scheme, _)| {
            scheme.len() > 1
                && scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
        })
}

fn is_hosted(kind: &str) -> bool {
    HOSTED.iter().any(|hosted| {
        kind.strip_prefix(hosted)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('_'))
    })
}

/// What a structured value asks a provider to reach or run. With `settings`,
/// any string holding a URL counts.
fn refused(value: &Value, settings: bool, depth: usize) -> Option<DenyReason> {
    if depth > MAX_DEPTH {
        return Some(DenyReason::UnreadableRequest);
    }
    let object = match value {
        Value::String(text) => {
            return (settings && text.contains("://")).then_some(DenyReason::RemoteResource);
        }
        Value::Array(items) => {
            return items
                .iter()
                .find_map(|item| refused(item, settings, depth + 1));
        }
        Value::Object(object) => object,
        _ => return None,
    };
    let kind = object.get("type").and_then(Value::as_str);
    if kind.is_some_and(is_hosted) || object.contains_key("mcp_servers") {
        return Some(DenyReason::HostedTool);
    }
    // A typed tool definition is either the caller's own or the provider's.
    let tools = object.get("tools").and_then(Value::as_array);
    let foreign = |tool: &Value| {
        tool.get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| {
                !matches!(kind, "custom" | "function") && caller_tool_tokens(kind).is_none()
            })
    };
    if tools.is_some_and(|tools| tools.iter().any(foreign)) {
        return Some(DenyReason::HostedTool);
    }
    if CALLBACKS
        .iter()
        .any(|key| object.get(*key).is_some_and(|value| !value.is_null()))
    {
        return Some(DenyReason::Callback);
    }
    let remote_source = match kind {
        Some("url") => object.contains_key("url"),
        Some("file") => object.contains_key("file_id"),
        _ => false,
    };
    let remote_field = ["image_url", "file_url"].iter().any(|key| {
        object.get(*key).is_some_and(|value| {
            let url = value.as_str().or_else(|| value.get("url")?.as_str());
            url.is_some_and(|url| !url.starts_with("data:"))
        })
    });
    if remote_source || remote_field {
        return Some(DenyReason::RemoteResource);
    }
    object.iter().find_map(|(key, value)| {
        // Schemas and a call's own arguments describe or carry data.
        let data = matches!(key.as_str(), "input_schema" | "properties" | "schema")
            || (key == "input" && kind == Some("tool_use"));
        (!data)
            .then(|| refused(value, settings, depth + 1))
            .flatten()
    })
}

/// Why a send gave no response.
#[derive(Debug)]
pub enum SendError {
    Diverged(ReplayDiverged),
    Denied(Denied),
    /// A scripted provider failure, as a live call would report it.
    Run(RunError),
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Diverged(error) => error.fmt(f),
            Self::Denied(error) => error.fmt(f),
            Self::Run(error) => write!(f, "scripted provider failed: {:?}", error.safe().code),
        }
    }
}

impl std::error::Error for SendError {}

/// What a completed trial did. It holds no content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplayReport {
    pub case_id: String,
    pub case_digest: String,
    /// Model requests sent to the scripted provider.
    pub sends: u64,
    pub tools: Vec<MatchedCall>,
}

struct Offline {
    script: Arc<Script>,
    provider: MockProvider,
}

/// One trial. Make a new one for every case, arm and repeat.
pub struct ReplayContext {
    case_id: String,
    case_digest: String,
    input: ProviderInput,
    offline: Option<Offline>,
    tools: ToolReplay,
    events: Arc<dyn EventSink>,
    /// IDs count from the start of the trial.
    sends: u64,
    /// The request a job's runner prepared for this trial.
    request: Option<NativeEnvelope>,
    /// The last response, for the job to score. Never part of the report.
    answer: Option<NativeEnvelope>,
    output: TempDir,
}

impl ReplayContext {
    /// The prepared request of a job's trial; `None` outside one.
    pub fn request(&self) -> Option<&NativeEnvelope> {
        self.request.as_ref()
    }

    pub(crate) fn set_request(&mut self, request: NativeEnvelope) {
        self.request = Some(request);
    }

    pub fn new(case: &Case, mode: ReplayMode, events: Arc<dyn EventSink>) -> Result<Self, Denied> {
        let spec = case.spec();
        admit(spec, &mode)?;
        let deny = |reason| Denied::new(case.case_id(), reason, "");
        let offline = match mode {
            ReplayMode::Offline(scenario) => {
                // A frozen clock would never end a scripted delay.
                let delayed = scenario.steps.iter().any(|step| {
                    step.delay_ms != 0
                        || (step.response.iter().flat_map(|r| &r.chunks))
                            .any(|chunk| chunk.delay_ms != 0)
                });
                if scenario.repeat || delayed {
                    return Err(deny(DenyReason::InvalidScript));
                }
                let script = Script::new(scenario).map_err(|_| deny(DenyReason::InvalidScript))?;
                let provider = MockProvider::new(script.clone(), Arc::new(FrozenClock));
                Some(Offline { script, provider })
            }
            ReplayMode::PaidReadOnly { .. } => None,
        };
        Ok(Self {
            case_id: case.case_id().to_owned(),
            case_digest: case.digest().to_owned(),
            input: case.provider_input(),
            offline,
            tools: ToolReplay::new(case.case_id(), spec.simulator.recorded_tools.clone()),
            events,
            sends: 0,
            request: None,
            answer: None,
            output: output_dir().map_err(|_| deny(DenyReason::OutputDirectory))?,
        })
    }

    pub fn case_id(&self) -> &str {
        &self.case_id
    }

    /// The only part of the case a model may be given.
    pub fn input(&self) -> &ProviderInput {
        &self.input
    }

    /// A private directory of this trial, removed with it.
    pub fn output_dir(&self) -> &Path {
        self.output.path()
    }

    pub fn clock(&self) -> Arc<dyn Clock> {
        Arc::new(FrozenClock)
    }

    /// The offline trial's script, for a runner that serves it over loopback.
    pub fn script(&self) -> Option<&Arc<Script>> {
        self.offline.as_ref().map(|offline| &offline.script)
    }

    pub(crate) fn take_answer(&mut self) -> Option<NativeEnvelope> {
        self.answer.take()
    }

    /// Sends one model request to the scripted provider.
    pub async fn send(&mut self, native: NativeEnvelope) -> Result<NativeEnvelope, SendError> {
        if let Some(diverged) = self.tools.diverged() {
            return Err(SendError::Diverged(diverged.clone()));
        }
        admit_request(&self.case_id, &native).map_err(SendError::Denied)?;
        let Some(offline) = &self.offline else {
            let denied = Denied::new(&self.case_id, DenyReason::NoProvider, "");
            return Err(SendError::Denied(denied));
        };
        self.sends += 1;
        let request = request(self.sends, native).map_err(SendError::Run)?;
        let emit = |kind, delivery| {
            let at = FrozenClock.now().unwrap_or(zipthink_core::Moment {
                unix_ms: 0,
                monotonic: std::time::Duration::ZERO,
            });
            let mut event = Event::new(&request, at, Stage::Dispatch, kind);
            event.delivery = delivery;
            // Export is optional and never changes a trial.
            let _ = self.events.emit(event);
        };
        emit(EventKind::DispatchIntent, None);
        match offline.provider.send(request.clone()).await {
            Ok(response) => {
                emit(EventKind::Delivered, Some(DeliveryState::Completed));
                self.answer = Some(response.clone());
                Ok(response)
            }
            Err(error) => {
                emit(EventKind::Failed, Some(error.safe().delivery));
                let refused = offline
                    .script
                    .check_finished()
                    .is_err_and(|e| e.kind != ScriptErrorKind::Unused);
                if refused {
                    let index = offline.script.records().len();
                    let diverged = (self.tools).diverge(DivergenceKind::UnexpectedRequest, index);
                    return Err(SendError::Diverged(diverged));
                }
                Err(SendError::Run(error))
            }
        }
    }

    /// Answers a requested tool call from the recording. Nothing runs.
    pub fn replay_step(
        &mut self,
        turn: u32,
        call_id: &NativeActionId,
        name: &str,
        arguments: &str,
    ) -> Result<RecordedResult, ReplayDiverged> {
        self.tools.step(turn, call_id, name, arguments)
    }

    /// Ends the trial and removes its directory. Every recorded tool step and
    /// every required scripted response must have been used.
    pub fn finish(mut self) -> Result<ReplayReport, ReplayDiverged> {
        self.tools.finish()?;
        if let Some(offline) = &self.offline
            && offline.script.check_finished().is_err()
        {
            let index = offline.script.records().len();
            return Err(self
                .tools
                .diverge(DivergenceKind::UnconsumedResponse, index));
        }
        Ok(ReplayReport {
            case_id: self.case_id,
            case_digest: self.case_digest,
            sends: self.sends,
            tools: self.tools.matched().to_vec(),
        })
    }
}

/// Removal, on drop, unlinks a symlink inside the directory and never follows
/// it.
fn output_dir() -> std::io::Result<TempDir> {
    use std::os::unix::fs::PermissionsExt as _;
    tempfile::Builder::new()
        .prefix("zipthink-replay-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
}

/// The request of send `n`, with IDs that are the same in every trial.
fn request(n: u64, native: NativeEnvelope) -> Result<RunRequest, RunError> {
    let id = |prefix: &str, n: u64| format!("{prefix}_{n:032x}");
    let trace = TraceId::new(id("trc", n)).expect("a counter is a valid ID");
    let scope = Scope {
        principal: PrincipalId::new("prn_replay").expect("valid"),
        project: ProjectId::new("prj_replay").expect("valid"),
        operations: BTreeSet::from([Operation::Run]),
    };
    let header = RunHeader {
        task_id: Some(TaskId::new(id("task", 1)).expect("valid")),
        ..RunHeader::default()
    };
    let run = RunId::new(id("run", n)).expect("valid");
    Ok(RunRequest::new(trace, scope, header, native)?.with_run_id(run))
}
