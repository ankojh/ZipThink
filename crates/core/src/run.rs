//! The run contract: who asks, what is sent, and what came back.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::{
    envelope::{EnvelopeMeta, NativeEnvelope, Upstream},
    error::{DeliveryState, ErrorCode, RunError},
    id::{PrincipalId, ProjectId, RunId, SessionId, TaskId, TraceId, UpstreamRequestId},
};

/// Version this build writes. Any `1` or `1.<minor>` is accepted.
pub const CONTRACT_VERSION: &str = "1";

/// An operation a principal may be granted in its project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Operation {
    Run,
    ReadTraces,
    ReadContent,
    DeleteContent,
    RecordOutcome,
    Compare,
    Review,
    ManagePolicies,
    Bypass,
}

/// The authenticated scope. Build it from server-side credentials only, never
/// from client headers or body fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub principal: PrincipalId,
    pub project: ProjectId,
    pub operations: BTreeSet<Operation>,
}

impl Scope {
    pub fn allows(&self, operation: Operation) -> bool {
        self.operations.contains(&operation)
    }
}

/// Optional data under namespaced keys such as `acme.ticket`. Values keep
/// their exact JSON bytes. Do not put secrets or prompt text here.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(try_from = "BTreeMap<String, Box<RawValue>>")]
pub struct Extensions(BTreeMap<String, Box<RawValue>>);

/// An extension key is not `namespace.name`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidExtensionKey;

impl fmt::Display for InvalidExtensionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("extension keys must be namespaced")
    }
}

impl TryFrom<BTreeMap<String, Box<RawValue>>> for Extensions {
    type Error = InvalidExtensionKey;

    fn try_from(map: BTreeMap<String, Box<RawValue>>) -> Result<Self, InvalidExtensionKey> {
        let namespaced = |key: &String| {
            key.len() <= 128
                && key.contains('.')
                && key.split('.').all(|part| {
                    !part.is_empty()
                        && part.bytes().all(|b| {
                            b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b)
                        })
                })
        };
        if map.keys().all(namespaced) {
            Ok(Self(map))
        } else {
            Err(InvalidExtensionKey)
        }
    }
}

impl Extensions {
    /// The exact JSON text of one value.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(|value| value.get())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Extensions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Extensions(<{} redacted>)", self.0.len())
    }
}

/// The client-chosen part of a run. The project is not here: it comes from [`Scope`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunHeader {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Reuse to add a run to an existing task. A new ID is made when omitted.
    /// The store must check that the handle belongs to the project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskId>,
    #[serde(default, skip_serializing_if = "Extensions::is_empty")]
    pub extensions: Extensions,
}

impl Default for RunHeader {
    fn default() -> Self {
        Self {
            version: CONTRACT_VERSION.into(),
            session_id: None,
            task_id: None,
            extensions: Extensions::default(),
        }
    }
}

impl RunHeader {
    /// Decodes client JSON. The major version is checked before the other
    /// fields, so a newer shape reports `unsupported_version`.
    pub fn from_json(json: &[u8], trace_id: &TraceId) -> Result<Self, RunError> {
        #[derive(Deserialize)]
        struct Version {
            version: String,
        }
        let malformed = || RunError::new(ErrorCode::MalformedRequest, trace_id.clone());
        let probe: Version = serde_json::from_slice(json).map_err(|_| malformed())?;
        check_version(&probe.version, trace_id)?;
        // The serde message can quote input, so it is dropped.
        serde_json::from_slice(json).map_err(|_| malformed())
    }
}

fn check_version(version: &str, trace_id: &TraceId) -> Result<(), RunError> {
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    if major == "1" && !minor.is_empty() && minor.bytes().all(|b| b.is_ascii_digit()) {
        Ok(())
    } else {
        Err(
            RunError::new(ErrorCode::UnsupportedVersion, trace_id.clone())
                .with_field("version", "unsupported_major_version"),
        )
    }
}

/// One admitted client request, ready for a provider. Cloning is cheap.
#[derive(Debug, Clone)]
pub struct RunRequest {
    scope: Scope,
    header: RunHeader,
    task_id: TaskId,
    run_id: RunId,
    trace_id: TraceId,
    native: NativeEnvelope,
    headers: ProtocolHeaders,
}

#[derive(Clone, Default)]
struct ProtocolHeaders(Vec<(String, String)>);

impl fmt::Debug for ProtocolHeaders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} redacted>", self.0.len())
    }
}

impl RunRequest {
    /// Admits a request: checks the version and the `Run` grant, then assigns a
    /// new run ID. The server makes `trace_id` when the request arrives.
    pub fn new(
        trace_id: TraceId,
        scope: Scope,
        header: RunHeader,
        native: NativeEnvelope,
    ) -> Result<Self, RunError> {
        check_version(&header.version, &trace_id)?;
        if !scope.allows(Operation::Run) {
            return Err(RunError::new(ErrorCode::Denied, trace_id));
        }
        // Generation fails only if the OS cannot supply randomness.
        let internal = |_| {
            RunError::new(ErrorCode::Internal, trace_id.clone())
                .with_delivery(DeliveryState::NotSent)
        };
        let run_id = RunId::generate().map_err(internal)?;
        let task_id = match &header.task_id {
            Some(id) => id.clone(),
            None => TaskId::generate().map_err(internal)?,
        };
        Ok(Self {
            scope,
            header,
            task_id,
            run_id,
            trace_id,
            native,
            headers: ProtocolHeaders::default(),
        })
    }

    /// The same run with what one call of it sends: its body and the protocol
    /// headers that go with it, such as `anthropic-version`. No credential.
    pub fn for_call(mut self, native: NativeEnvelope, headers: Vec<(String, String)>) -> Self {
        self.native = native;
        self.headers = ProtocolHeaders(headers);
        self
    }

    /// See [`RunRequest::for_call`]. Empty for a run that was only admitted.
    pub fn protocol_headers(&self) -> &[(String, String)] {
        &self.headers.0
    }

    /// Replaces the random run ID, for deterministic harnesses.
    pub fn with_run_id(mut self, run_id: RunId) -> Self {
        self.run_id = run_id;
        self
    }

    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    pub fn project_id(&self) -> &ProjectId {
        &self.scope.project
    }

    pub fn session_id(&self) -> Option<&SessionId> {
        self.header.session_id.as_ref()
    }

    pub fn task_id(&self) -> &TaskId {
        &self.task_id
    }

    pub fn run_id(&self) -> &RunId {
        &self.run_id
    }

    /// Whether the client named an existing task, rather than starting one.
    pub fn resumes_task(&self) -> bool {
        self.header.task_id.is_some()
    }

    pub fn trace_id(&self) -> &TraceId {
        &self.trace_id
    }

    pub fn extensions(&self) -> &Extensions {
        &self.header.extensions
    }

    pub fn native(&self) -> &NativeEnvelope {
        &self.native
    }

    /// The content-free record of this run.
    pub fn meta(&self) -> RunMeta {
        RunMeta {
            version: CONTRACT_VERSION.into(),
            project_id: self.scope.project.clone(),
            principal_id: self.scope.principal.clone(),
            session_id: self.header.session_id.clone(),
            task_id: self.task_id.clone(),
            run_id: self.run_id.clone(),
            trace_id: self.trace_id.clone(),
            native: self.native.meta(),
            extensions: self.header.extensions.clone(),
        }
    }
}

/// Serializable metadata of a [`RunRequest`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunMeta {
    pub version: String,
    pub project_id: ProjectId,
    pub principal_id: PrincipalId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    pub task_id: TaskId,
    pub run_id: RunId,
    pub trace_id: TraceId,
    pub native: EnvelopeMeta,
    #[serde(default, skip_serializing_if = "Extensions::is_empty")]
    pub extensions: Extensions,
}

/// A value and how it is known. Unknown is never zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub enum Measure<T> {
    /// Does not apply, or the provider has no such counter.
    Absent,
    /// Applies, but the value is not known.
    #[default]
    Unknown,
    Estimated(T),
    Measured(T),
}

/// Token counters. Total input is `input + cache_read + cache_write`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Ordinary input, excluding cache reads and writes.
    pub input_tokens: Measure<u64>,
    pub cache_read_tokens: Measure<u64>,
    pub cache_write_tokens: Measure<u64>,
    /// All output, including reasoning.
    pub output_tokens: Measure<u64>,
    /// Already counted in `output_tokens`.
    pub reasoning_tokens: Measure<u64>,
}

/// Verified result of the task, independent of [`DeliveryState`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutcome {
    /// Nothing has verified it. A delivered answer alone stays here.
    #[default]
    Unknown,
    Succeeded,
    Failed,
}

/// Content-free result of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunOutcome {
    pub version: String,
    pub task_id: TaskId,
    pub run_id: RunId,
    pub trace_id: TraceId,
    pub delivery: DeliveryState,
    pub task: TaskOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_request_id: Option<UpstreamRequestId>,
    pub usage: Usage,
}

impl RunOutcome {
    /// A fully received response: transport completed, task success and usage unknown.
    pub fn delivered(request: &RunRequest, response: &NativeEnvelope) -> Self {
        let upstream: Option<&Upstream> = response.upstream();
        Self {
            version: CONTRACT_VERSION.into(),
            task_id: request.task_id.clone(),
            run_id: request.run_id.clone(),
            trace_id: request.trace_id.clone(),
            delivery: DeliveryState::Completed,
            task: TaskOutcome::Unknown,
            upstream_status: upstream.map(|u| u.status),
            upstream_request_id: upstream.and_then(|u| u.request_id.clone()),
            usage: Usage::default(),
        }
    }
}
