//! The structured decision a model may answer with, what each task requires of
//! it, its artifacts and whether a client can take one at all.
//!
//! A record is model output and therefore untrusted. [`DecisionV1::parse`]
//! checks its shape and bounds; [`Profile::check`] checks it against its task,
//! the run's sources, trusted receipts and stored artifacts. Neither judges
//! whether a cited line supports a claim. [`prepare`] asks the selected model
//! for a record and [`generate`] reads how that call ended. This crate does no
//! I/O, makes no model call and keeps everything in the memory of one request.

pub mod artifacts;
pub mod client;
pub mod evidence;
pub mod generate;
pub mod profiles;
pub mod types;

pub use artifacts::{ArtifactError, ArtifactLink, ArtifactScope, Artifacts};
pub use client::{Asked, Audience, ClientContract, NativeReason, Negotiation, negotiate};
pub use evidence::{ActionKind, Grounds, Receipts, ResolvedSource, SourceAliases};
pub use generate::{
    Binding, Candidate, Generated, Malformed, MissingContext, Outcome, PROMPT_VERSION, Place,
    Prepared, RequestContext, SCHEMA_VERSION, SourceLabel, StopClass, Structured, TextFormat,
    generate, prepare,
};
pub use profiles::{Profile, Slot, StatusRule, profile, profiles};
pub use types::{
    ActionClaim, Citation, DecisionError, DecisionV1, Finding, MAX_RECORD_BYTES, Reason, Status,
    Task,
};
