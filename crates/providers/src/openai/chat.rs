//! Side views of `/v1/chat/completions` bodies and streams. They read a copy of
//! the bytes and never write any.
//! <https://developers.openai.com/api/docs/api-reference/chat/create>

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use zipthink_core::{ActionLog, EvidenceRef, NativeActionId, Reported, Trust};

use crate::anthropic::{messages::Stop, stream::StreamCall};
use crate::sse::Frames;

/// The largest input any priced model accepts. A longer prompt is rejected
/// before it is billed.
/// <https://developers.openai.com/api/docs/models/gpt-6.2-sol>
pub(super) const MAX_INPUT_TOKENS: u64 = 922_000;
/// Message and tool framing that no byte of the body stands for.
pub(super) const FRAMING_TOKENS: u64 = 1_000;
/// The documented request fields whose cost the bounds cover. A paid request
/// may hold no other one.
const BOUNDED_KEYS: &[&str] = &[
    "frequency_penalty",
    "function_call",
    "functions",
    "logit_bias",
    "logprobs",
    "max_completion_tokens",
    "max_tokens",
    "messages",
    "metadata",
    "modalities",
    "model",
    "n",
    "parallel_tool_calls",
    "presence_penalty",
    "prompt_cache_key",
    "reasoning_effort",
    "response_format",
    "safety_identifier",
    "seed",
    "service_tier",
    "stop",
    "store",
    "stream",
    "stream_options",
    "temperature",
    "tool_choice",
    "tools",
    "top_logprobs",
    "top_p",
    "user",
    "verbosity",
];
/// Most choices, and most tool calls, of one answer that are followed.
pub(super) const MAX_ITEMS: usize = 1024;

/// The facts of a request that decide what it can cost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The output limit of one choice times the number of choices.
    pub max_output_tokens: u64,
    pub max_input_tokens: u64,
}

/// Why a request is not sent. Each names a field and a reason, never a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Its cost cannot be bounded as written.
    Unbounded(&'static str, &'static str),
    /// It asks the provider to run a tool or to do other work.
    Hosted(&'static str),
}

impl Request {
    /// Reads a body that has already parsed with unique keys. With `priced`,
    /// settings that change the price of a call are refused too, and so are
    /// fields that are not known to be covered by the bounds.
    pub fn read(body: &[u8], priced: bool) -> Result<Self, Refusal> {
        let fields: Map<String, Value> = serde_json::from_slice(body).unwrap_or_default();
        let given = |key: &str| fields.get(key).filter(|value| !value.is_null());

        for key in [
            "web_search_options",
            "audio",
            "prediction",
            "moderation",
            "background",
            "store",
        ] {
            if given(key).is_some_and(|value| *value != Value::Bool(false)) {
                return Err(Refusal::Hosted(key));
            }
        }
        if given("modalities").is_some_and(|value| *value != json!(["text"])) {
            return Err(Refusal::Hosted("modalities"));
        }
        let tools = given("tools").and_then(Value::as_array);
        if !tools.into_iter().flatten().all(|tool| {
            matches!(
                tool.get("type").and_then(Value::as_str),
                Some("function" | "custom")
            )
        }) {
            return Err(Refusal::Hosted("tools"));
        }
        if priced {
            // Left out, the project's own setting picks the tier and its price.
            if given("service_tier").and_then(Value::as_str) != Some("default") {
                return Err(Refusal::Unbounded("service_tier", "set_to_default"));
            }
            // A longer cache lifetime has a higher write rate.
            for key in ["prompt_cache_options", "prompt_cache_retention"] {
                if given(key).is_some() {
                    return Err(Refusal::Unbounded(key, "remove_to_bound_the_cost"));
                }
            }
            // A field nobody has looked at could start paid work. Its name is
            // the client's text, so the error does not repeat it.
            let unlisted = |(key, value): (&String, &Value)| {
                !value.is_null() && !BOUNDED_KEYS.contains(&key.as_str())
            };
            if fields.iter().any(unlisted) {
                return Err(Refusal::Unbounded(
                    "body",
                    "cost_cannot_be_bounded_remove_unlisted_fields",
                ));
            }
        }

        let limit = match (given("max_completion_tokens"), given("max_tokens")) {
            (Some(limit), None) => limit.as_u64(),
            (None, Some(limit)) => limit.as_u64(),
            (Some(_), Some(_)) => {
                return Err(Refusal::Unbounded(
                    "max_tokens",
                    "set_only_one_output_limit",
                ));
            }
            (None, None) => {
                return Err(Refusal::Unbounded(
                    "max_completion_tokens",
                    "set_max_completion_tokens_or_max_tokens",
                ));
            }
        };
        let choices = given("n").map_or(Some(1), Value::as_u64);
        let max_output_tokens = limit
            .zip(choices.filter(|&n| n > 0))
            .and_then(|(limit, choices)| limit.checked_mul(choices))
            .ok_or(Refusal::Unbounded("n", "not_a_usable_output_bound"))?;

        // A token is at least one byte of text, so the length of the body
        // bounds what is written out in it. Media can cost more than its bytes,
        // and an earlier audio answer is only referred to.
        let messages = given("messages").and_then(Value::as_array);
        let media = messages.into_iter().flatten().any(|message| {
            let parts = message.get("content").and_then(Value::as_array);
            let audio = message.get("audio").is_some_and(|audio| !audio.is_null());
            audio
                || parts.into_iter().flatten().any(|part| {
                    !matches!(
                        part.get("type").and_then(Value::as_str),
                        Some("text" | "refusal")
                    )
                })
        });
        let max_input_tokens = if media {
            MAX_INPUT_TOKENS
        } else {
            (body.len() as u64 + FRAMING_TOKENS).min(MAX_INPUT_TOKENS)
        };
        Ok(Self {
            max_output_tokens,
            max_input_tokens,
        })
    }
}

/// How one choice ended.
fn choice_stop(reason: Option<&str>, refused: bool) -> Stop {
    match reason {
        Some("content_filter") => Stop::Refusal,
        _ if refused => Stop::Refusal,
        Some("stop" | "tool_calls" | "function_call") => Stop::Finished,
        Some("length") => Stop::Truncated,
        _ => Stop::Unknown,
    }
}

/// The worst way any choice ended.
fn worst(stops: impl Iterator<Item = Stop>) -> Stop {
    let rank = |stop: &Stop| match stop {
        Stop::Refusal => 3,
        Stop::Truncated => 2,
        Stop::Unknown | Stop::Paused => 1,
        Stop::Finished => 0,
    };
    stops.max_by_key(rank).unwrap_or(Stop::Unknown)
}

fn has_text(fields: &Value, key: &str) -> bool {
    let text = fields.get(key).and_then(Value::as_str);
    text.is_some_and(|text| !text.is_empty())
}

pub(super) fn action_id(value: &Value, key: &str) -> Option<NativeActionId> {
    let id = value.get(key)?.as_str()?;
    NativeActionId::new(id).ok()
}

/// What a whole, non-streaming response body says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The `usage` object, for the accounting reader.
    pub usage: Option<Vec<u8>>,
    /// The tier the provider says it used.
    pub service_tier: Option<String>,
    pub stop: Stop,
    /// The body has the provider's error shape.
    pub is_error: bool,
    /// The body is a chat completion.
    pub is_completion: bool,
    /// The calls of every choice, `None` where the ID cannot be kept.
    pub calls: Vec<Option<NativeActionId>>,
}

impl Response {
    pub fn read(body: &[u8]) -> Self {
        let fields: Value = serde_json::from_slice(body).unwrap_or_default();
        let choices = fields.get("choices").and_then(Value::as_array);
        let choices = choices.map(Vec::as_slice).unwrap_or_default();
        let calls = choices
            .iter()
            .filter_map(|choice| choice.get("message")?.get("tool_calls")?.as_array())
            .flatten()
            .map(|call| action_id(call, "id"))
            .collect();
        Self {
            usage: fields
                .get("usage")
                .filter(|usage| usage.is_object())
                .and_then(|usage| serde_json::to_vec(usage).ok()),
            service_tier: fields
                .get("service_tier")
                .and_then(Value::as_str)
                .map(str::to_owned),
            stop: worst(choices.iter().map(|choice| {
                let message = choice.get("message");
                choice_stop(
                    choice.get("finish_reason").and_then(Value::as_str),
                    message.is_some_and(|message| has_text(message, "refusal")),
                )
            })),
            is_error: fields.get("error").is_some_and(Value::is_object),
            is_completion: fields.get("object").and_then(Value::as_str) == Some("chat.completion")
                && !choices.is_empty(),
            calls,
        }
    }
}

/// Adds the calls and results of a request to `log`, and returns the turn an
/// answer to it takes.
pub fn transcript(body: &[u8], log: &mut ActionLog, trust: Trust) -> u32 {
    let fields: Value = serde_json::from_slice(body).unwrap_or_default();
    let messages = fields.get("messages").and_then(Value::as_array);
    let messages = messages.map(Vec::as_slice).unwrap_or_default();
    for (item, message) in messages.iter().enumerate() {
        let turn = u32::try_from(item).unwrap_or(u32::MAX);
        match message.get("role").and_then(Value::as_str) {
            Some("assistant") => {
                let calls = message.get("tool_calls").and_then(Value::as_array);
                for call in calls.into_iter().flatten() {
                    match action_id(call, "id") {
                        Some(id) => {
                            log.request(turn, id);
                        }
                        None => log.skip(),
                    }
                }
            }
            Some("tool") => {
                let evidence = EvidenceRef::new(format!("msg.{item}.0")).ok();
                match (action_id(message, "tool_call_id"), evidence) {
                    (Some(id), Some(evidence)) => {
                        log.result(turn, &id, Reported::Success, trust, evidence);
                    }
                    _ => log.skip(),
                }
            }
            _ => {}
        }
    }
    let turns = u32::try_from(messages.len()).unwrap_or(u32::MAX);
    log.close_before(turns.saturating_sub(1));
    turns
}

/// One server-sent event, without its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// It carries part of an answer.
    pub useful: bool,
    /// Totals of the whole call. A repeat replaces them; it is never added.
    pub usage: Option<Vec<u8>>,
    pub service_tier: Option<String>,
}

#[derive(Default)]
struct Call {
    id: Option<NativeActionId>,
    kept_id: String,
    name: String,
    /// The arguments so far, or the input of a custom tool.
    arguments: String,
    custom: bool,
}

#[derive(Default)]
struct Choice {
    finish: Option<String>,
    refused: bool,
    content: String,
    refusal: String,
    /// By the call's index within this choice.
    calls: BTreeMap<u64, Call>,
}

/// Reads a stream a chunk at a time. After a framing limit or a malformed
/// event it reports nothing more and the stream is never complete.
pub struct Observer {
    frames: Frames,
    done: bool,
    errored: bool,
    failed: bool,
    choices: BTreeMap<u64, Choice>,
    calls: usize,
    /// `id`, `created` and `model`, for the assembled answer.
    head: Map<String, Value>,
    usage: Option<Value>,
    /// Bytes of answer text that may still be kept; `None` keeps none.
    room: Option<usize>,
    limit: Option<usize>,
}

impl Observer {
    /// With `assemble`, the answer is also put together as one completion
    /// object of at most that many bytes.
    pub fn new(assemble: Option<usize>) -> Self {
        Self {
            frames: Frames::default(),
            done: false,
            errored: false,
            failed: false,
            choices: BTreeMap::new(),
            calls: 0,
            head: Map::new(),
            usage: None,
            room: assemble,
            limit: assemble,
        }
    }

    /// The events that `bytes` complete. It may split anything, anywhere.
    pub fn observe_chunk(&mut self, bytes: &[u8]) -> Vec<Event> {
        let mut events = Vec::new();
        if self.done || self.errored || self.failed {
            return events;
        }
        let mut frames = std::mem::take(&mut self.frames);
        let within = frames.read(bytes, |_, data| {
            match self.dispatch(data) {
                Some(event) => events.extend(event),
                None => self.failed = true,
            }
            !(self.done || self.errored || self.failed)
        });
        self.frames = frames;
        self.failed |= !within;
        events
    }

    /// `[DONE]` arrived and every choice that was seen has a finish reason.
    pub fn is_complete(&self) -> bool {
        self.done
            && !self.failed
            && !self.choices.is_empty()
            && self.choices.values().all(|choice| choice.finish.is_some())
    }

    pub fn has_error(&self) -> bool {
        self.errored
    }

    /// Some of the stream could not be read, so its counts are unknown.
    pub fn has_failed(&self) -> bool {
        self.failed
    }

    pub fn stop(&self) -> Stop {
        worst(
            self.choices
                .values()
                .map(|choice| choice_stop(choice.finish.as_deref(), choice.refused)),
        )
    }

    /// The tool calls seen so far, in choice and then call order. One is
    /// complete once its choice says that it ended with its calls.
    pub fn tool_calls(&self) -> Vec<StreamCall> {
        self.choices
            .values()
            .flat_map(|choice| {
                let ended = matches!(choice.finish.as_deref(), Some("tool_calls" | "stop"));
                choice.calls.iter().map(move |(&index, call)| StreamCall {
                    index,
                    id: call.id.clone(),
                    complete: ended,
                })
            })
            .collect()
    }

    /// The whole answer as a completion object, if it was asked for, the stream
    /// is complete and it fits.
    pub fn into_message(self) -> Option<Vec<u8>> {
        if !self.is_complete() {
            return None;
        }
        let limit = self.limit.filter(|_| self.room.is_some())?;
        let choices: Vec<Value> = self
            .choices
            .into_iter()
            .map(|(index, choice)| {
                let text = |text: String| (!text.is_empty()).then_some(text);
                let mut message = json!({
                    "role": "assistant",
                    "content": text(choice.content),
                    "refusal": text(choice.refusal),
                });
                if !choice.calls.is_empty() {
                    let calls = choice.calls.into_values().map(|call| {
                        let (kind, key) = if call.custom {
                            ("custom", "input")
                        } else {
                            ("function", "arguments")
                        };
                        json!({"id": call.kept_id, "type": kind,
                               kind: {"name": call.name, key: call.arguments}})
                    });
                    message["tool_calls"] = calls.collect();
                }
                json!({"index": index, "message": message, "finish_reason": choice.finish})
            })
            .collect();
        let mut whole = self.head;
        whole.insert("object".into(), "chat.completion".into());
        whole.insert("choices".into(), choices.into());
        whole.insert("usage".into(), self.usage.unwrap_or_default());
        let bytes = serde_json::to_vec(&whole).ok()?;
        (bytes.len() <= limit).then_some(bytes)
    }

    /// Takes `bytes` from the room left for the assembled answer.
    fn keep(&mut self, bytes: usize) -> bool {
        self.room = self.room.and_then(|room| room.checked_sub(bytes));
        self.room.is_some()
    }

    /// `None` if the event cannot be read.
    fn dispatch(&mut self, data: &[u8]) -> Option<Option<Event>> {
        if data == b"[DONE]" {
            self.done = true;
            return Some(None);
        }
        let data: Map<String, Value> = serde_json::from_slice(data).ok()?;
        if data.get("error").is_some_and(|error| !error.is_null()) {
            self.errored = true;
            return Some(None);
        }
        for key in ["id", "created", "model"] {
            if !self.head.contains_key(key)
                && let Some(value) = data.get(key)
                && self.keep(value.to_string().len())
            {
                self.head.insert(key.into(), value.clone());
            }
        }
        let mut useful = false;
        let choices = data.get("choices").and_then(Value::as_array);
        for choice in choices.into_iter().flatten() {
            useful |= self.choice(choice)?;
        }
        let usage = data.get("usage").filter(|usage| usage.is_object());
        if let Some(usage) = usage {
            self.usage = Some(usage.clone());
        }
        Some(Some(Event {
            useful,
            usage: usage.and_then(|usage| serde_json::to_vec(usage).ok()),
            service_tier: data
                .get("service_tier")
                .and_then(Value::as_str)
                .map(str::to_owned),
        }))
    }

    /// Whether the piece of one choice carries part of its answer.
    fn choice(&mut self, piece: &Value) -> Option<bool> {
        let index = piece.get("index")?.as_u64()?;
        if !self.choices.contains_key(&index) && self.choices.len() == MAX_ITEMS {
            return None;
        }
        let delta = piece.get("delta").unwrap_or(&Value::Null);
        let text = |key: &str| delta.get(key).and_then(Value::as_str).unwrap_or_default();
        let (content, refusal) = (text("content"), text("refusal"));
        let keep = self.keep(content.len() + refusal.len());
        let choice = self.choices.entry(index).or_default();
        choice.refused |= !refusal.is_empty();
        if keep {
            choice.content.push_str(content);
            choice.refusal.push_str(refusal);
        }
        if let Some(finish) = piece.get("finish_reason").and_then(Value::as_str) {
            choice.finish = Some(finish.to_owned());
        }
        let mut useful = !content.is_empty() || !refusal.is_empty();

        let calls = delta.get("tool_calls").and_then(Value::as_array);
        for piece in calls.into_iter().flatten() {
            useful = true;
            let at = piece.get("index")?.as_u64()?;
            let custom = piece.get("custom");
            let body = custom.or_else(|| piece.get("function"));
            let part = |key: &str| {
                let value = body.and_then(|body| body.get(key));
                value.and_then(Value::as_str).unwrap_or_default()
            };
            let name = part("name");
            let arguments = part(if custom.is_some() {
                "input"
            } else {
                "arguments"
            });
            let id = piece.get("id").and_then(Value::as_str);
            let keep = self.keep(name.len() + arguments.len());
            let choice = self.choices.get_mut(&index)?;
            if !choice.calls.contains_key(&at) {
                if self.calls == MAX_ITEMS {
                    return None;
                }
                self.calls += 1;
            }
            let call = choice.calls.entry(at).or_default();
            if call.id.is_none()
                && let Some(id) = id
                && let Ok(kept) = NativeActionId::new(id)
            {
                call.id = Some(kept);
                id.clone_into(&mut call.kept_id);
            }
            call.custom |= custom.is_some();
            if keep {
                call.name.push_str(name);
                call.arguments.push_str(arguments);
            }
        }
        Some(useful)
    }
}
