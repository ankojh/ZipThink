//! Injected I/O. Implementations live outside this crate.
//!
//! The traits are object safe (`Arc<dyn Provider>`) and bound to no async
//! runtime. Implement an async method with `Box::pin(async move { .. })`.

use std::{fmt, future::Future, pin::Pin, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{
    actions::ActionReport,
    changes::ChangeRecord,
    envelope::NativeEnvelope,
    error::{DeliveryState, ErrorCode, RunError, Stage},
    events::Route,
    id::{AttemptId, ProjectId, ReasonCode, RunId, TaskId, TraceId, UpstreamRequestId},
    record::{
        Admission, Admitted, AttemptRecord, AttemptState, PageRequest, RunRecord, SessionRecord,
        TaskRecord,
    },
    run::{RunRequest, Usage},
};

/// A boxed future, so async trait methods stay object safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A model provider.
pub trait Provider: Send + Sync {
    /// Sends the request's native bytes at most once and buffers the response.
    /// Retries belong to the coordinator. Dropping the future cancels the wait,
    /// but does not prove that nothing was sent.
    fn send(&self, request: RunRequest) -> BoxFuture<'_, Result<NativeEnvelope, RunError>>;

    /// [`Provider::send`] with the response body pulled a chunk at a time.
    /// Implement it to stream; as it is, the whole answer is one chunk.
    fn open(&self, request: RunRequest) -> BoxFuture<'_, Result<ProviderReply, RunError>> {
        let sent = self.send(request);
        Box::pin(async move { Ok(ProviderReply::whole(sent.await?)) })
    }
}

/// The body of one provider response. The next chunk is made only when it is
/// asked for, which is the backpressure. Dropping it cancels the response.
pub trait ProviderChunks: Send {
    /// `None` once the body is complete. A failure is final.
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, RunError>>;
}

/// A response head and its body. `Debug` shows no body.
pub struct ProviderReply {
    pub status: u16,
    pub request_id: Option<UpstreamRequestId>,
    pub chunks: Box<dyn ProviderChunks>,
}

impl ProviderReply {
    /// A buffered response. Without [`NativeEnvelope::upstream`] it is a 200.
    pub fn whole(response: NativeEnvelope) -> Self {
        let upstream = response.upstream();
        Self {
            status: upstream.map_or(200, |upstream| upstream.status),
            request_id: upstream.and_then(|upstream| upstream.request_id.clone()),
            chunks: Box::new(Whole(Some(response.bytes().to_vec()))),
        }
    }
}

impl fmt::Debug for ProviderReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderReply")
            .field("status", &self.status)
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}

struct Whole(Option<Vec<u8>>);

impl ProviderChunks for Whole {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, RunError>> {
        let chunk = self.0.take();
        Box::pin(async move { Ok(chunk) })
    }
}

/// Durable or in-memory event storage.
pub trait Store: Send + Sync {
    /// Appends to the run's log and returns the sequence number it assigned,
    /// starting at 1. The run must exist, and the event's task and trace must
    /// be the run's.
    fn append(&self, event: Event) -> BoxFuture<'_, Result<u64, StoreError>>;
}

/// Projects, sessions, tasks, runs and attempts beside the event log. Every
/// call is scoped to one project; another project's ID is `NotFound`.
///
/// `Unavailable` from a write, or dropping its future, leaves the outcome
/// unknown: the write may still commit. Never send to a provider after either.
///
/// List calls return the newest first, ordered by creation time then ID, at
/// most [`PageRequest::MAX_LIMIT`] items.
pub trait RunStore: Store {
    /// Records a run, once per idempotency key. It creates the project, the
    /// session and a new task as needed. A key reused with another
    /// fingerprint is `Conflict`; a resumed task that does not exist is
    /// `NotFound`. An `Existing` answer is for reading metadata only: it is
    /// never a reason to send again.
    fn admit(&self, admission: Admission) -> BoxFuture<'_, Result<Admitted, StoreError>>;

    /// Records the route chosen for an admitted run, once. A store that keeps no
    /// history ignores it.
    fn record_route(
        &self,
        _project: ProjectId,
        _run: RunId,
        _route: Route,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async { Ok(()) })
    }

    /// Records what was sent for a run, once. A store that keeps no history
    /// ignores it.
    fn record_changes(
        &self,
        _project: ProjectId,
        _run: RunId,
        _record: ChangeRecord,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async { Ok(()) })
    }

    /// Adds an attempt in [`AttemptState::Reserved`]. A used ID is `Conflict`.
    fn create_attempt(
        &self,
        project: ProjectId,
        run: RunId,
        attempt: AttemptId,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Moves an attempt, if [`AttemptState::can_become`] allows it, else
    /// `Conflict`. Only one caller can win a move. Send only after the move to
    /// `DispatchIntent` returned `Ok`.
    fn transition_attempt(
        &self,
        project: ProjectId,
        attempt: AttemptId,
        to: AttemptState,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    fn run(&self, project: ProjectId, run: RunId) -> BoxFuture<'_, Result<RunRecord, StoreError>>;

    fn attempt(
        &self,
        project: ProjectId,
        attempt: AttemptId,
    ) -> BoxFuture<'_, Result<AttemptRecord, StoreError>>;

    /// The run's attempts, oldest first.
    fn attempts(
        &self,
        project: ProjectId,
        run: RunId,
    ) -> BoxFuture<'_, Result<Vec<AttemptRecord>, StoreError>>;

    /// Events with a sequence number above `after`, in order, at most `limit`
    /// and never more than [`PageRequest::MAX_LIMIT`].
    fn events(
        &self,
        project: ProjectId,
        run: RunId,
        after: u64,
        limit: u32,
    ) -> BoxFuture<'_, Result<Vec<(u64, Event)>, StoreError>>;

    fn sessions(
        &self,
        project: ProjectId,
        page: PageRequest,
    ) -> BoxFuture<'_, Result<Vec<SessionRecord>, StoreError>>;

    fn tasks(
        &self,
        project: ProjectId,
        page: PageRequest,
    ) -> BoxFuture<'_, Result<Vec<TaskRecord>, StoreError>>;

    fn runs(
        &self,
        project: ProjectId,
        page: PageRequest,
    ) -> BoxFuture<'_, Result<Vec<RunRecord>, StoreError>>;

    /// Attempts awaiting reconciliation.
    fn unresolved_attempts(
        &self,
        project: ProjectId,
        page: PageRequest,
    ) -> BoxFuture<'_, Result<Vec<AttemptRecord>, StoreError>>;
}

/// Time source, injected so tests can control it. Read time and wait only
/// through it, so a fake clock can drive every delay and deadline.
pub trait Clock: Send + Sync {
    fn now(&self) -> Result<Moment, ClockError>;

    /// Completes once [`Moment::monotonic`] has reached `deadline`, at once if
    /// it already has. Dropping the future releases the timer.
    fn sleep_until(&self, deadline: Duration) -> BoxFuture<'_, Result<(), ClockError>>;
}

/// Optional export of events.
pub trait EventSink: Send + Sync {
    /// Must not block: queue the event, or fail with [`SinkError`].
    fn emit(&self, event: Event) -> Result<(), SinkError>;

    /// Called after append with the store's per-run sequence.
    fn recorded(&self, _seq: u64, event: Event) -> Result<(), SinkError> {
        self.emit(event)
    }

    /// The tool calls of one run: IDs, states and counts, never names,
    /// arguments or results. Must not block. Ignored unless overridden.
    fn actions(&self, _report: ActionReport) -> Result<(), SinkError> {
        Ok(())
    }
}

/// One reading of both clocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moment {
    /// Milliseconds since the Unix epoch, UTC. Record this.
    pub unix_ms: u64,
    /// Time since a fixed process-local origin. Use this for budgets; never store it.
    pub monotonic: Duration,
}

/// Lifecycle point of an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EventKind {
    Arrived,
    Admitted,
    /// Recorded before the network operation.
    DispatchIntent,
    FirstUpstreamEvent,
    FirstContent,
    Delivered,
    Failed,
}

/// A content-free event. The store assigns its sequence number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub version: String,
    pub project_id: ProjectId,
    pub task_id: TaskId,
    pub run_id: RunId,
    pub trace_id: TraceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<AttemptId>,
    pub at_unix_ms: u64,
    pub stage: Stage,
    pub kind: EventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<ReasonCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<DeliveryState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

impl Event {
    /// An event for `request`; set the optional fields afterwards.
    pub fn new(request: &RunRequest, at: Moment, stage: Stage, kind: EventKind) -> Self {
        Self {
            version: crate::run::CONTRACT_VERSION.into(),
            project_id: request.project_id().clone(),
            task_id: request.task_id().clone(),
            run_id: request.run_id().clone(),
            trace_id: request.trace_id().clone(),
            attempt_id: None,
            at_unix_ms: at.unix_ms,
            stage,
            kind,
            reason_code: None,
            delivery: None,
            usage: None,
        }
    }
}

/// Why a store operation failed. Carries no driver message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StoreError {
    Unavailable,
    Conflict,
    NotFound,
}

impl StoreError {
    /// The run error for this failure. Set the delivery state if a send already happened.
    pub fn into_run_error(self, trace_id: TraceId) -> RunError {
        let code = match self {
            Self::Unavailable => ErrorCode::StoreUnavailable,
            Self::Conflict => ErrorCode::Conflict,
            Self::NotFound => ErrorCode::NotFound,
        };
        RunError::new(code, trace_id).with_stage(Stage::Storage)
    }
}

/// The clock could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockError;

/// The event was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SinkError;

macro_rules! plain_errors {
    ($($name:ident => $text:literal,)*) => {$(
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str($text)
            }
        }

        impl std::error::Error for $name {}
    )*};
}

plain_errors! {
    StoreError => "store operation failed",
    ClockError => "clock unavailable",
    SinkError => "event sink rejected the event",
}
