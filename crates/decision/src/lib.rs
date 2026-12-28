//! The structured decision a model may answer with, what each task requires of
//! it, its artifacts and whether a client can take one at all.
//!
//! A record is model output and therefore untrusted. [`DecisionV1::parse`]
//! checks its shape and bounds; [`Profile::check`] checks it against its task,
//! the run's sources, trusted receipts and stored artifacts. [`validate`] adds
//! what the cited text shows about each claim, and alone makes a
//! [`ValidatedDecision`], which [`render`] turns into text and [`ExpansionRequest`]
//! asks a smaller model to explain; only [`verify_render`] makes text that may
//! be delivered, from that explanation or the template. [`prepare`] asks the selected model
//! for a record and [`generate`] reads how that call ended. This crate does no
//! I/O, makes no model call and keeps everything in the memory of one request.

pub mod artifacts;
pub mod client;
pub mod evidence;
pub mod expand;
pub mod fidelity;
pub mod generate;
pub mod handoff;
pub mod profiles;
mod reply;
pub mod templates;
pub mod types;
pub mod validate;

pub use artifacts::{ArtifactError, ArtifactLink, ArtifactScope, Artifacts};
pub use client::{Asked, Audience, ClientContract, NativeReason, Negotiation, negotiate};
pub use evidence::{
    ActionKind, EvidenceText, Grounds, Receipts, ResolvedSource, SourceAliases, SourceTexts,
};
pub use expand::{
    Allowlist, Blocked, EXPANSION_MAX_TOKENS, EXPANSION_PROMPT_VERSION, ExpansionRequest,
    ProvisionalExpansion, Rejected,
};
pub use fidelity::{
    Check as FidelityCheck, Delivered, Disposition, Fallback, FidelityReport, Method, Output,
    Review, Verification, Vote, verify_render,
};
pub use generate::{
    Binding, Candidate, Generated, Malformed, MissingContext, Outcome, PROMPT_VERSION, Place,
    Prepared, REPAIR_VERSION, RequestContext, SCHEMA_VERSION, SourceLabel, Structured, TextFormat,
    generate, prepare, repair_request,
};
pub use handoff::{
    Claim, ClientOffer, Delivery, HANDOFF_VERSION, HandoffDecision, HandoffError, HandoffV1,
    NativeCause, Provenance, RecipientScope, Reference, ReferenceKind, Route, negotiate_handoff,
};
pub use profiles::{Profile, Slot, StatusRule, profile, profiles};
pub use reply::StopClass;
pub use templates::{
    Form, Heading, Item, LATEST_REVISION, Part, RenderError, RenderPlan, Rendered, Section,
    Template, TemplateId, Value, browser_html, escape_text, plain_text, render, render_with,
    template,
};
pub use types::{
    ActionClaim, Citation, DecisionError, DecisionV1, Finding, MAX_RECORD_BYTES, Reason, Status,
    Task,
};
pub use validate::{Check, FailureClass, Support, ValidatedDecision, ValidationFailure, validate};
