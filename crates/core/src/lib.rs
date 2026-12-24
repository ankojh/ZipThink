//! Shared ZipThink domain logic. This crate has no HTTP, SQL or browser dependencies.
//!
//! Wire bytes live in [`NativeEnvelope`]; everything serializable is content-free
//! metadata. Run I/O is injected through the traits in [`ports`]; [`config`]
//! reads the one local settings file.

pub mod capability;
pub mod config;
pub mod envelope;
pub mod error;
pub mod id;
pub mod policy;
pub mod ports;
pub mod run;

pub use config::{InstallationConfig, builtin_registry};
pub use envelope::{
    Block, BlockKind, BlockPath, EnvelopeMeta, Field, NativeEnvelope, ParsedView, Protocol, Role,
    Upstream,
};
pub use error::{
    DeliveryState, ErrorCode, FieldError, Origin, RetryClass, RunError, SafeError, Stage,
};
pub use id::{
    AttemptId, IdError, PrincipalId, ProjectId, ReasonCode, RunId, SessionId, SourceRef, TaskId,
    TraceId, UpstreamRequestId,
};
pub use policy::{ActivePolicy, EffectivePolicy, Layer, PartialPolicy, PolicyV1, compile_policy};
pub use ports::{
    BoxFuture, Clock, ClockError, Event, EventKind, EventSink, Moment, Provider, SinkError, Store,
    StoreError,
};
pub use run::{
    CONTRACT_VERSION, Extensions, Measure, Operation, RunHeader, RunMeta, RunOutcome, RunRequest,
    Scope, TaskOutcome, Usage,
};

/// Version of the ZipThink core.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
