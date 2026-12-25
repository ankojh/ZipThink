//! `POST /v1/chat/completions`, served natively by the OpenAI connection on the
//! send path of [`crate::messages`]: the client's bytes go unchanged, once, and
//! every send is reserved, recorded and settled. Nothing is edited or planned.

use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Extension, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::post,
};
use zipthink_accounting::Measurement;
use zipthink_core::{
    ActionLog, ErrorCode, NativeEnvelope, Protocol, TraceId, Trust, config::OPENAI_PROVIDER,
};
use zipthink_providers::{
    anthropic::{messages::Stop, stream::StreamCall},
    openai::chat::{self, Observer, Refusal, Request},
};

use crate::{
    auth::Identity,
    dialect::{Dialect, Facts, Observe, Refused, Served, Whole},
    error::LocalError,
    messages::{Messages, respond_to},
};

/// Where the route is mounted.
pub const CHAT_PATH: &str = "/v1/chat/completions";

/// The OpenAI Chat Completions protocol.
pub(crate) struct ChatCompletions;

/// The usage of one answer. Only the standard tier has configured rates, so
/// any other one that the provider names leaves the cost unknown.
fn measure(usage: &[u8], tier: Option<&str>) -> Measurement {
    let mut measured = Measurement::openai_chat(usage);
    measured.service_tier = tier.filter(|&tier| tier != "default").map(str::to_owned);
    measured
}

impl Dialect for ChatCompletions {
    fn protocol(&self) -> Protocol {
        Protocol::OpenaiChatCompletions
    }

    fn endpoint(&self) -> &'static str {
        "v1.chat.completions"
    }

    fn request(
        &self,
        native: &NativeEnvelope,
        _: &HeaderMap,
        connection: Served<'_>,
    ) -> Result<Facts, Refused> {
        let priced = connection.provider == OPENAI_PROVIDER;
        let request = Request::read(native.bytes(), priced).map_err(|refusal| match refusal {
            Refusal::Unbounded(field, reason) => (ErrorCode::MalformedRequest, field, reason),
            Refusal::Hosted(field) => {
                let code = ErrorCode::Unsupported;
                (code, field, "provider_work_not_approved")
            }
        })?;
        Ok(Facts {
            max_input_tokens: Some(request.max_input_tokens),
            max_output_tokens: request.max_output_tokens,
            fast: false,
            bound_at: &["global"],
            priced_at: "global".into(),
            stores: false,
            previous: None,
        })
    }

    fn answer(&self, body: &[u8]) -> Whole {
        let answer = chat::Response::read(body);
        let tier = answer.service_tier.as_deref();
        Whole {
            usage: answer.usage.as_deref().map(|usage| measure(usage, tier)),
            stop: answer.stop,
            is_error: answer.is_error,
            is_answer: answer.is_completion,
            failed: false,
            kept: None,
        }
    }

    /// OpenAI does not document which failed requests are free, so every error
    /// keeps the hold.
    fn unbilled(&self, _: u16) -> bool {
        false
    }

    fn observer(&self, assemble: Option<usize>) -> Box<dyn Observe> {
        Box::new(ChunkStream {
            observer: Observer::new(assemble),
            usage: None,
            tier: None,
        })
    }

    fn transcript(
        &self,
        request: &NativeEnvelope,
        _: &TraceId,
        log: &mut ActionLog,
    ) -> Option<u32> {
        Some(chat::transcript(request.bytes(), log, Trust::Untrusted))
    }

    fn answer_calls(&self, body: &[u8], _: &TraceId, log: &mut ActionLog, turn: u32) {
        for call in chat::Response::read(body).calls {
            match call {
                Some(id) => {
                    log.request(turn, id);
                }
                None => log.skip(),
            }
        }
    }
}

struct ChunkStream {
    observer: Observer,
    /// Every usage report so far, as one.
    usage: Option<Vec<u8>>,
    tier: Option<String>,
}

impl Observe for ChunkStream {
    fn read(&mut self, chunk: &[u8]) -> bool {
        let mut useful = false;
        for event in self.observer.observe_chunk(chunk) {
            useful |= event.useful;
            // Totals of the whole call, so a repeat replaces and never adds.
            self.usage = event.usage.or(self.usage.take());
            self.tier = event.service_tier.or(self.tier.take());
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

    /// Without a usage chunk nothing is known. Nothing asks for one on the
    /// client's behalf.
    fn usage(&self) -> Option<(Measurement, bool)> {
        let usage = self.usage.as_deref().filter(|_| !self.has_failed())?;
        let measured = measure(usage, self.tier.as_deref());
        Some(
            match self.is_complete() && measured.counters.output.is_some() {
                true => (measured, true),
                false => (measured.interim(), false),
            },
        )
    }

    fn tool_calls(&self) -> Vec<StreamCall> {
        self.observer.tool_calls()
    }

    fn into_message(self: Box<Self>) -> Option<Vec<u8>> {
        self.observer.into_message()
    }
}

async fn post_chat(
    State(route): State<Option<Arc<Messages>>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match route {
        Some(route) => respond_to(route, trace, identity, headers, body).await,
        // Never the selected connection instead.
        None => LocalError::new(ErrorCode::Unsupported, &trace)
            .with_field("openai", "set_openai_to_an_openai_connection")
            .into_response(),
    }
}

/// The routes to mount under the native router. Without an OpenAI connection
/// the route refuses every request.
pub fn chat_routes(chat: Option<Arc<Messages>>) -> Router {
    Router::new()
        .route(CHAT_PATH, post(post_chat))
        // The gateway has already read the body within its own limit.
        .layer(DefaultBodyLimit::disable())
        .with_state(chat)
}
