//! What was done to a run's request and answer: positions and fixed codes,
//! never content.

use serde::{Deserialize, Serialize};

use crate::AttemptId;

/// Which body the attempt was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SentContext {
    /// The request as it came.
    Original,
    Reduced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    NotMade,
    Accepted,
    Rejected,
}

/// How the delivered answer is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// The provider's reply, as it came.
    ProviderReply,
    VerifiedCandidate,
    CheckedTemplate,
    NoSafeOutput,
    /// The call failed before any answer came back.
    NotReceived,
}

/// Where a result was turned away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectionStage {
    Decision,
    Rendering,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejection {
    pub stage: RejectionStage,
    /// Fixed check codes.
    pub checks: Vec<String>,
    /// The attempt whose output was rejected.
    pub attempt_id: Option<AttemptId>,
}

/// One range of one block of the original request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRange {
    pub id: String,
    /// `replaced`, `kept` (the replacement needs it) or `evidence`.
    pub role: String,
    /// The block's structural position, such as `messages.0.p1`.
    pub block: String,
    /// UTF-8 bytes of the block's decoded text.
    pub start: u64,
    pub end: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub id: String,
    /// `repeat`, `omission` or `brief`.
    pub operation: String,
    /// The original bytes were sent after all.
    pub restored: bool,
    pub sources: Vec<SourceRange>,
}

/// The record of one run, written once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRecord {
    pub sent: SentContext,
    /// A fixed code: why that body was sent.
    pub reason: String,
    /// Codes of what else the plan found.
    pub notes: Vec<String>,
    /// What the sizes and ranges count. `bytes` is not provider tokens.
    pub token_method: String,
    pub original_size: u64,
    pub sent_size: u64,
    pub changes: Vec<Change>,
    pub decision: Decision,
    pub answer: Answer,
    pub rejection: Option<Rejection>,
    /// The attempt that was sent this body.
    pub attempt_id: Option<AttemptId>,
}
