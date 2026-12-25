//! A model's request for text that was left out of what it was sent. Its JSON
//! is `contracts/v1/context-request.schema.json`. It names sources and ranges,
//! grants no access to them and is untrusted: decode it, then check it.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The name a client negotiates this format by.
pub const CONTEXT_REQUEST_FORMAT: &str = "zipthink.context-request.1";

/// Why the text is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryReason {
    /// Evidence for the answer is not in the text.
    MissingEvidence,
    /// A condition or constraint on it is not.
    MissingConstraint,
    /// The exact wording is needed.
    ExactText,
}

/// One source, or a byte range of its text. `start` and `end` come together;
/// without them the whole source is asked for.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextRef {
    /// A source handle as text.
    #[serde(rename = "ref")]
    pub handle: String,
    pub revision: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<u64>,
}

impl fmt::Debug for ContextRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextRef")
            .field("revision", &self.revision)
            .field("start", &self.start)
            .field("end", &self.end)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextRequest {
    pub reason: RecoveryReason,
    pub needs_context: Vec<ContextRef>,
}
