//! Injected I/O. Implementations live outside this crate.
//!
//! The traits are object safe (`Arc<dyn Provider>`) and bound to no async
//! runtime. Implement an async method with `Box::pin(async move { .. })`.

use std::{fmt, future::Future, pin::Pin, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{
    envelope::NativeEnvelope,
    error::{DeliveryState, ErrorCode, RunError, Stage},
    id::{AttemptId, ProjectId, ReasonCode, RunId, TaskId, TraceId},
    run::{RunRequest, Usage},
};

/// A boxed future, so async trait methods stay object safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A model provider.
pub trait Provider: Send + Sync {
    /// Sends the request's native bytes at most once and buffers the response.
    /// Retries belong to the coordinator. Dropping the future cancels the wait,
    /// but does not prove that nothing was sent.
    ///
    /// A streaming method can be added later with a default that returns
    /// `unsupported`, leaving existing implementations valid.
    fn send(&self, request: RunRequest) -> BoxFuture<'_, Result<NativeEnvelope, RunError>>;
}

/// Durable or in-memory event storage.
pub trait Store: Send + Sync {
    /// Appends to the run's log and returns the sequence number it assigned.
    fn append(&self, event: Event) -> BoxFuture<'_, Result<u64, StoreError>>;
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
