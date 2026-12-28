//! OpenAI protocols.

use zipthink_core::NativeActionId;

pub mod blocks;
pub mod chat;
pub mod responses;

/// How the provider says an answer ended. None of these says that the task
/// was done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// The model finished its turn, or asked for a tool.
    Finished,
    Refusal,
    /// Cut off at the output limit.
    Truncated,
    /// No reason, or one this version does not know.
    Unknown,
}

/// A tool call seen in a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamCall {
    pub(crate) index: u64,
    /// `None` if the ID cannot be kept as metadata.
    pub id: Option<NativeActionId>,
    /// It ended. Until then the call is provisional.
    pub complete: bool,
}
