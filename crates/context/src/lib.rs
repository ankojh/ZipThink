//! Which parts of a native request may be compressed, and where their bytes lie.
//!
//! [`Context::index`] walks a body without changing it. [`Context::eligible`]
//! lists what a later step may edit and [`Context::check_edit`] maps an edit of
//! decoded text to raw bytes. [`sources`] keeps originals in request memory for
//! recovery and [`dedup`] replaces exact repeats. This crate does no I/O and
//! makes no model call; time comes only from an injected clock.

pub mod blocks;
pub mod dedup;
pub mod protect;
pub mod sources;

pub use blocks::{
    Anchors, Block, BlockId, Context, EditPolicy, Grant, Interval, LineRange, NativePath, RawSpan,
    Source, Text, TextSpan, UserEdits,
};
pub use dedup::{
    ByteCount, Change, ChangeReason, Cleaned, Counting, Occurrence, Operation, Options,
    Restoration, clean,
};
pub use protect::{Protected, Reason, protect};
pub use sources::{CallerStore, RunSources, RunSourcesGuard, map_block};
