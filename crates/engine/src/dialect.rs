//! What differs between the native protocols that share the send path of
//! [`crate::route`]: the facts of a request, what an answer says, and how
//! usage and tool calls are read. Admission, spending, sending, recording and
//! capture are the same for all of them.

use zipthink_accounting::Measurement;
use zipthink_core::{ActionLog, ErrorCode, NativeEnvelope, Protocol};
use zipthink_providers::openai::{Stop, StreamCall, responses::Kept};

/// One native protocol. A new one implements this and mounts its own route.
pub(crate) trait Dialect: Send + Sync {
    fn protocol(&self) -> Protocol;

    /// The endpoint ID that runs are admitted under.
    fn endpoint(&self) -> &'static str;

    /// Whether the planner and local input understand this protocol.
    fn plans(&self) -> bool {
        false
    }

    /// Reads what a parsed request can cost at `provider`, refusing what may
    /// not be sent.
    fn request(&self, native: &NativeEnvelope, provider: &str) -> Result<Facts, Refused>;

    /// What a whole response body says.
    fn answer(&self, body: &[u8]) -> Whole;

    /// A reader for a streamed answer. With `assemble`, it also puts the answer
    /// together, in at most that many bytes.
    fn observer(&self, assemble: Option<usize>) -> Box<dyn Observe>;

    /// Adds the request's tool calls and results to `log`, and returns the turn
    /// its answer takes.
    fn transcript(&self, request: &NativeEnvelope, log: &mut ActionLog) -> u32;

    /// Adds the tool calls of a whole response body to `log`.
    fn answer_calls(&self, body: &[u8], log: &mut ActionLog, turn: u32);
}

/// A request that is not sent: the error code, the field and why.
pub(crate) type Refused = (ErrorCode, &'static str, &'static str);

/// What bounds and prices one request.
pub(crate) struct Facts {
    /// Without the history of `previous`.
    pub max_input_tokens: u64,
    pub max_output_tokens: u64,
    /// The provider is asked to keep the response.
    pub stores: bool,
    /// The stored response this request continues.
    pub previous: Option<String>,
}

/// What a whole, non-streaming response says.
pub(crate) struct Whole {
    pub usage: Option<Measurement>,
    pub stop: Stop,
    /// The body is an answer of this protocol.
    pub is_answer: bool,
    /// The body says that the provider's work failed.
    pub failed: bool,
    /// What a later turn may continue, if the request asked to store it.
    pub kept: Option<Kept>,
}

/// A streamed answer, read a chunk at a time from a copy of the bytes.
pub(crate) trait Observe: Send {
    /// Whether this chunk carried part of the answer.
    fn read(&mut self, chunk: &[u8]) -> bool;
    /// Once, when a terminal event names a response that can be continued.
    fn take_kept(&mut self) -> Option<Kept> {
        None
    }
    /// The stream said that it ended, and everything in it was read.
    fn is_complete(&self) -> bool;
    fn has_error(&self) -> bool;
    fn has_failed(&self) -> bool;
    fn stop(&self) -> Stop;
    /// The counts reported so far, and whether they are final. `None` if there
    /// is no report that can be read.
    fn usage(&self) -> Option<(Measurement, bool)>;
    fn tool_calls(&self) -> Vec<StreamCall>;
    fn into_message(self: Box<Self>) -> Option<Vec<u8>>;
}
