//! Which parts of a native request may be compressed, and where their bytes lie.
//!
//! [`Context::index`] walks a body without changing it. [`Context::eligible`]
//! lists what a later step may edit and [`Context::check_edit`] maps an edit of
//! decoded text to raw bytes. [`sources`] keeps originals in request memory for
//! recovery, [`dedup`] replaces exact repeats, [`extract`] leaves out the
//! passages that do not bear on the current request, [`brief`] takes a helper's
//! rewrite and [`verify`] checks the edits of all three before anything is sent.
//! This crate does no I/O and makes no model call; time comes only from an
//! injected clock.

/// Every source of this crate. A result measured with one version of them says
/// nothing about another.
pub const SOURCES: [&[u8]; 10] = [
    include_bytes!("lib.rs"),
    include_bytes!("blocks.rs"),
    include_bytes!("brief.rs"),
    include_bytes!("dedup.rs"),
    include_bytes!("extract.rs"),
    include_bytes!("protect.rs"),
    include_bytes!("restore.rs"),
    include_bytes!("sources.rs"),
    include_bytes!("splice.rs"),
    include_bytes!("verify.rs"),
];

pub mod blocks;
pub mod brief;
pub mod dedup;
pub mod extract;
pub mod protect;
mod restore;
pub mod sources;
mod splice;
pub mod verify;

pub use blocks::{
    Anchors, Block, BlockId, Context, EditPolicy, Grant, Interval, LineRange, NativePath, RawSpan,
    Source, Text, TextSpan, UserEdits,
};
pub use brief::{BriefChange, Candidate, Plan, Profile, Route, plan};
pub use dedup::{
    ByteCount, Change, ChangeReason, Cleaned, Counting, Occurrence, Operation, Options,
    Restoration, clean,
};
pub use extract::{
    Citation, Group, Link, Omission, OmissionReason, Passage, Report, Score, Selection,
    SelectionOptions, select,
};
pub use protect::{Protected, Reason, protect};
pub use restore::{Restored, restore};
pub use sources::{CallerStore, RunSources, RunSourcesGuard, map_block};
pub use verify::{
    Action, BlockCheck, Changes, EditKind, Finding, ProposedEdit, RangeCheck, ValidationReport,
    Verification, VerifiedEnvelope, verify, verify_change,
};
