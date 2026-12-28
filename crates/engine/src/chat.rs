//! The OpenAI Chat Completions dialect of the send path in [`crate::route`].

use zipthink_accounting::Measurement;
use zipthink_core::{
    ActionLog, ErrorCode, NativeEnvelope, Protocol, Trust, config::OPENAI_PROVIDER,
};
use zipthink_providers::openai::{
    Stop, StreamCall,
    chat::{self, Observer, Refusal, Request},
};

use crate::dialect::{Dialect, Facts, Observe, Refused, Whole};

/// The OpenAI Chat Completions protocol.
pub(crate) struct ChatCompletions;

/// The usage of one answer. Only the standard tier has configured rates, so
/// any other one that the provider names leaves the cost unknown.
fn measure(usage: &[u8], tier: Option<&str>) -> Measurement {
    Measurement::openai_chat(usage).at_tier(tier)
}

impl Dialect for ChatCompletions {
    fn protocol(&self) -> Protocol {
        Protocol::OpenaiChatCompletions
    }

    fn endpoint(&self) -> &'static str {
        "v1.chat.completions"
    }

    fn request(&self, native: &NativeEnvelope, provider: &str) -> Result<Facts, Refused> {
        let priced = provider == OPENAI_PROVIDER;
        let request = Request::read(native.bytes(), priced).map_err(|refusal| match refusal {
            Refusal::Unbounded(field, reason) => (ErrorCode::MalformedRequest, field, reason),
            Refusal::Hosted(field) => {
                let code = ErrorCode::Unsupported;
                (code, field, "provider_work_not_approved")
            }
        })?;
        Ok(Facts {
            max_input_tokens: request.max_input_tokens,
            max_output_tokens: request.max_output_tokens,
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
            is_answer: answer.is_completion,
            failed: false,
            kept: None,
        }
    }

    fn observer(&self, assemble: Option<usize>) -> Box<dyn Observe> {
        Box::new(ChunkStream {
            observer: Observer::new(assemble),
            usage: None,
            tier: None,
        })
    }

    fn transcript(&self, request: &NativeEnvelope, log: &mut ActionLog) -> u32 {
        chat::transcript(request.bytes(), log, Trust::Untrusted)
    }

    fn answer_calls(&self, body: &[u8], log: &mut ActionLog, turn: u32) {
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
