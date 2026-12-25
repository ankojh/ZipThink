//! What differs between the native protocols that share the send path of
//! [`crate::messages`]: the facts of a request, what an answer says, and how
//! usage and tool calls are read. Admission, spending, sending, recording and
//! capture are the same for all of them.

use axum::http::HeaderMap;
use zipthink_accounting::{Basis, Measurement};
use zipthink_core::{
    ActionLog, ErrorCode, NativeEnvelope, Protocol, TraceId, Trust, capability::Registry,
};
use zipthink_providers::anthropic::{
    blocks,
    messages::{Request, Response as Answer, Stop, unbilled_error},
    stream::{Observer, StreamCall},
};
use zipthink_providers::openai::responses::Kept;

/// One native protocol. A new one implements this and mounts its own route.
pub(crate) trait Dialect: Send + Sync {
    fn protocol(&self) -> Protocol;

    /// The endpoint ID that runs are admitted under.
    fn endpoint(&self) -> &'static str;

    /// Whether the planner and local input understand this protocol.
    fn plans(&self) -> bool {
        false
    }

    /// Reads what a parsed request can cost, refusing what may not be sent.
    fn request(
        &self,
        native: &NativeEnvelope,
        headers: &HeaderMap,
        connection: Served<'_>,
    ) -> Result<Facts, Refused>;

    /// What a whole response body says.
    fn answer(&self, body: &[u8]) -> Whole;

    /// Whether the provider says that it does not bill this error status.
    fn unbilled(&self, status: u16) -> bool;

    /// A reader for a streamed answer. With `assemble`, it also puts the answer
    /// together, in at most that many bytes.
    fn observer(&self, assemble: Option<usize>) -> Box<dyn Observe>;

    /// Adds the request's tool calls and results to `log`, and returns the turn
    /// its answer takes. `None` if the request cannot be read.
    fn transcript(
        &self,
        request: &NativeEnvelope,
        trace: &TraceId,
        log: &mut ActionLog,
    ) -> Option<u32>;

    /// Adds the tool calls of a whole response body to `log`.
    fn answer_calls(&self, body: &[u8], trace: &TraceId, log: &mut ActionLog, turn: u32);
}

/// The connection a request would go to.
pub(crate) struct Served<'a> {
    pub provider: &'a str,
    pub registry: &'a Registry,
}

/// A request that is not sent: the error code, the field and why.
pub(crate) type Refused = (ErrorCode, &'static str, &'static str);

/// What bounds and prices one request.
pub(crate) struct Facts {
    /// `None` when the request can start work with no limit on its input.
    pub max_input_tokens: Option<u64>,
    pub max_output_tokens: u64,
    /// The fast tier, which has its own rates.
    pub fast: bool,
    /// Every location it may run in, for the bound.
    pub bound_at: &'static [&'static str],
    /// The location its usage is priced at if the answer names none.
    pub priced_at: String,
    /// The provider is asked to keep the response.
    pub stores: bool,
    /// The stored response this request continues.
    pub previous: Option<String>,
}

/// What a whole, non-streaming response says.
pub(crate) struct Whole {
    pub usage: Option<Measurement>,
    pub stop: Stop,
    /// The body has the provider's error shape.
    pub is_error: bool,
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

/// The Anthropic Messages protocol.
pub(crate) struct Messages;

impl Dialect for Messages {
    fn protocol(&self) -> Protocol {
        Protocol::AnthropicMessages
    }

    fn endpoint(&self) -> &'static str {
        "v1.messages"
    }

    fn plans(&self) -> bool {
        true
    }

    fn request(
        &self,
        native: &NativeEnvelope,
        headers: &HeaderMap,
        connection: Served<'_>,
    ) -> Result<Facts, Refused> {
        let facts = Request::read(native.bytes()).ok_or((
            ErrorCode::MalformedRequest,
            "body",
            "not_an_object",
        ))?;
        let max_output_tokens =
            facts
                .max_tokens
                .ok_or((ErrorCode::MalformedRequest, "max_tokens", "required"))?;
        if facts.hosted_tools {
            return Err((ErrorCode::Unsupported, "tools", "hosted_tool_not_approved"));
        }
        for value in headers.get_all("anthropic-beta") {
            let approved = value.to_str().is_ok_and(|list| {
                list.split(',').all(|name| {
                    let registry = connection.registry;
                    registry.approves_beta(connection.provider, name.trim())
                })
            });
            if !approved {
                let code = ErrorCode::Unsupported;
                return Err((code, "anthropic-beta", "beta_not_approved"));
            }
        }
        let geo = facts.inference_geo.as_deref();
        Ok(Facts {
            max_input_tokens: facts.max_input_tokens,
            max_output_tokens,
            fast: facts.fast,
            bound_at: locations(geo),
            priced_at: geo.unwrap_or("global").to_owned(),
            stores: false,
            previous: None,
        })
    }

    fn answer(&self, body: &[u8]) -> Whole {
        let answer = Answer::read(body);
        let usage = answer.usage.as_deref();
        Whole {
            usage: usage.map(Measurement::anthropic_messages),
            stop: answer.stop,
            is_error: answer.is_error,
            is_answer: answer.is_message,
            failed: false,
            kept: None,
        }
    }

    fn unbilled(&self, status: u16) -> bool {
        unbilled_error(status)
    }

    fn observer(&self, assemble: Option<usize>) -> Box<dyn Observe> {
        Box::new(MessageStream {
            observer: Observer::new(assemble),
            start: None,
            delta: None,
        })
    }

    fn transcript(
        &self,
        request: &NativeEnvelope,
        trace: &TraceId,
        log: &mut ActionLog,
    ) -> Option<u32> {
        let index = blocks::index(request, trace).ok()?;
        index.transcript(log, Trust::Untrusted);
        Some(index.messages)
    }

    fn answer_calls(&self, body: &[u8], trace: &TraceId, log: &mut ActionLog, turn: u32) {
        let body = NativeEnvelope::parse(Protocol::AnthropicMessages, body);
        if let Ok(found) = body.map(|body| blocks::index(&body, trace))
            && let Ok(found) = found
        {
            found.answer(log, turn);
        }
    }
}

struct MessageStream {
    observer: Observer,
    /// The partial `usage` of `message_start`.
    start: Option<Vec<u8>>,
    /// The latest cumulative `usage` of a `message_delta`.
    delta: Option<Vec<u8>>,
}

impl Observe for MessageStream {
    fn read(&mut self, chunk: &[u8]) -> bool {
        use zipthink_providers::anthropic::stream::Event;
        let mut useful = false;
        for event in self.observer.observe_chunk(chunk) {
            useful |= event.is_useful();
            match event {
                Event::MessageStart { usage } => self.start = usage,
                Event::MessageDelta { usage: Some(usage) } => self.delta = Some(usage),
                _ => {}
            }
        }
        useful
    }

    fn is_complete(&self) -> bool {
        self.observer.is_complete()
    }

    fn has_error(&self) -> bool {
        self.observer.has_error()
    }

    fn has_failed(&self) -> bool {
        self.observer.has_failed()
    }

    fn stop(&self) -> Stop {
        self.observer.stop()
    }

    /// Counts are final only once the terminal event has arrived after a
    /// cumulative output count. Unreadable streams have unknown counts.
    fn usage(&self) -> Option<(Measurement, bool)> {
        let readable = !self.has_failed() && (self.start.is_some() || self.delta.is_some());
        let delta = self.delta.as_deref().map(Measurement::anthropic_messages);
        let done = self.is_complete();
        let billable = done && delta.as_ref().is_some_and(|d| d.counters.output.is_some());
        readable.then(|| {
            let mut measured = self.start.as_deref().map_or_else(
                || Measurement::missing(Basis::Separate),
                |usage| Measurement::anthropic_messages(usage).interim(),
            );
            if let Some(later) = delta {
                measured.update(later);
            }
            if billable {
                (measured, true)
            } else {
                (measured.interim(), false)
            }
        })
    }

    fn tool_calls(&self) -> Vec<StreamCall> {
        self.observer.tool_calls().to_vec()
    }

    fn into_message(self: Box<Self>) -> Option<Vec<u8>> {
        self.observer.into_message()
    }
}

/// Where a call may run. Without a named location the workspace default
/// applies, which may be the dearer US one.
pub(crate) fn locations(named: Option<&str>) -> &'static [&'static str] {
    match named {
        Some("global") => &["global"],
        Some("us") => &["us"],
        _ => &["global", "us"],
    }
}
