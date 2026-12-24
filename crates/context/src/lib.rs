//! Which parts of a native request may be compressed, and where their bytes lie.
//!
//! [`Context::index`] walks a body without changing it. [`Context::eligible`]
//! lists what a later step may edit and [`Context::check_edit`] maps an edit of
//! decoded text to raw bytes. This crate is pure: no I/O, clock or model call.

pub mod blocks;
pub mod protect;

pub use blocks::{
    Anchors, Block, BlockId, Context, EditPolicy, Grant, Interval, LineRange, NativePath, RawSpan,
    Source, Text, TextSpan, UserEdits,
};
pub use protect::{Protected, Reason, protect};
