//! ZipThink inside a Rust application, with no gateway and no listener.
//!
//! [`Client`] calls the services that the gateway's routes call, so policy,
//! accounting and cancellation are the same. The application establishes who is
//! calling and passes that [`Principal`] on every call. Everything runs on the
//! caller's tokio runtime.

mod answer;
mod client;

/// Of the public names here and of `contracts/v1/sdk/`.
pub const SDK_CONTRACT_VERSION: &str = "1";

pub use answer::{Answer, SourceReader};
pub use client::{
    BuildError, Client, ClientBuilder, Input, Inspection, Original, Recipient, RunOptions, Work,
};

pub use zipthink_accounting::{Charge, Ledger, RateSheet};
pub use zipthink_context::{CallerStore, RunSources};
pub use zipthink_core::{
    ActionReport, AttemptId, AttemptRecord, AttemptState, BoxFuture, ByteRange, CONTRACT_VERSION,
    CallerRecord, CallerSources, Clock, DeliveryState, ErrorCode, Event, EventKind, EventSink,
    FieldError, IdempotencyKey, JobId, Limit, LimitScope, Moment, NativeEnvelope, Operation,
    PrincipalId, ProjectId, Protocol, Provider, ProviderChunks, ProviderReply, Recovered, Resolve,
    RunError, RunId, RunRecord, RunRequest, RunStore, SafeError, Scope as Principal, SessionId,
    SinkError, SourceCaller, SourceHandle, SourceLimits, SourceMapping, SourceStore, TaskId,
    TraceId, Unavailable,
    config::{Connection, InstallationConfig},
    policy::{EffectivePolicy, PartialPolicy, Usd, compile_policy},
};
pub use zipthink_decision::{
    Asked, Audience, ClientContract, ClientOffer, Delivery, HANDOFF_VERSION, HandoffV1,
    NativeCause, Route, Task,
};
pub use zipthink_engine::{Plan, SESSION_HEADER, TASK_HEADER};
pub use zipthink_eval::jobs::{
    Created, JobMode, JobQueue, JobRequest, JobState, JobStatus, Jobs, JobsParts, SuiteSource,
    Variants,
};
/// The clock of a running application.
pub use zipthink_fixtures::SystemClock;
#[cfg(feature = "http")]
pub use zipthink_providers::{SecretLookup, environment_lookup};
/// A store that keeps run metadata in memory and writes no file.
pub use zipthink_store::{MemoryStore, SqliteStore};
