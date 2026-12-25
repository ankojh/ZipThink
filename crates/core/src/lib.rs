//! Shared ZipThink domain logic. This crate has no HTTP, SQL or browser dependencies.
//!
//! Wire bytes live in [`NativeEnvelope`]; everything serializable is content-free
//! metadata. Run I/O is injected through the traits in [`ports`]; [`config`]
//! reads the one local settings file.

pub mod actions;
pub mod brief;
pub mod capability;
pub mod changes;
pub mod config;
pub mod context_request;
pub mod envelope;
pub mod error;
pub mod events;
pub mod id;
pub mod limits;
pub mod policy;
pub mod ports;
pub mod record;
pub mod run;
pub mod sources;

pub use actions::{ActionLog, ActionRef, ActionReport, ActionState, Reported, Trust};
pub use brief::{BriefClause, BriefDraft, BriefSource, BriefV1};
pub use changes::ChangeRecord;
pub use config::{ApprovedSuite, InstallationConfig, JudgeConfig, builtin_registry};
pub use context_request::{CONTEXT_REQUEST_FORMAT, ContextRef, ContextRequest, RecoveryReason};
pub use envelope::{
    Block, BlockKind, BlockPath, EnvelopeMeta, Field, NativeEnvelope, ParsedView, Protocol, Role,
    Upstream,
};
pub use error::{
    DeliveryState, ErrorCode, FieldError, Origin, RetryClass, RunError, SafeError, Stage,
};
pub use id::{
    AttemptId, AuditId, EndpointId, EvidenceRef, IdError, JobId, NativeActionId, PrincipalId,
    ProjectId, ReasonCode, RunId, SessionId, SourceRef, TaskId, TraceId, UpstreamRequestId,
};
pub use limits::{Balance, Denial, Limit, LimitScope};
pub use policy::{ActivePolicy, EffectivePolicy, Layer, PartialPolicy, PolicyV1, compile_policy};
pub use ports::{
    BoxFuture, Clock, ClockError, Event, EventKind, EventSink, Moment, Provider, ProviderChunks,
    ProviderReply, RunStore, SinkError, Store, StoreError,
};
pub use record::{
    Admission, Admitted, AttemptRecord, AttemptState, Cursor, Fingerprint, IdempotencyKey,
    PageRequest, RunRecord, SessionRecord, TaskRecord,
};
pub use run::{
    CONTRACT_VERSION, Extensions, Measure, Operation, RunHeader, RunMeta, RunOutcome, RunRequest,
    Scope, TaskOutcome, Usage,
};

pub use sources::{
    ByteRange, CallerRecord, CallerSources, HandleSource, NewSource, OsHandles, PutError,
    Recovered, Resolve, SessionGrant, SourceCaller, SourceHandle, SourceLimits, SourceMapping,
    SourceStore, Unavailable,
};

/// Version of the ZipThink core.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
