//! Side views of `/v1/responses` bodies and streams. They read a copy of the
//! bytes and never write any, so opaque items and unknown events pass as they
//! came.
//! <https://developers.openai.com/api/reference/resources/responses>

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use zipthink_core::{ActionLog, EvidenceRef, NativeActionId, Reported, Trust};

use super::{
    Stop, StreamCall,
    chat::{FRAMING_TOKENS, MAX_ITEMS, Refusal, action_id},
};
use crate::sse::Frames;

/// The largest input any priced model accepts, so also the most that a request
/// and the history it continues can come to.
/// <https://developers.openai.com/api/docs/models/gpt-6.2-sol>
pub const MAX_INPUT_TOKENS: u64 = super::chat::MAX_INPUT_TOKENS;
/// The documented request fields whose cost the bounds cover. A paid request
/// may hold no other one.
const BOUNDED_KEYS: &[&str] = &[
    "background",
    "include",
    "input",
    "instructions",
    "max_output_tokens",
    "max_tool_calls",
    "metadata",
    "model",
    "parallel_tool_calls",
    "previous_response_id",
    "prompt_cache_key",
    "reasoning",
    "safety_identifier",
    "service_tier",
    "store",
    "stream",
    "stream_options",
    "temperature",
    "text",
    "tool_choice",
    "tools",
    "top_logprobs",
    "top_p",
    "truncation",
    "user",
];

/// The facts of a request that decide what it can cost and keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub max_output_tokens: u64,
    /// Without the history of `previous`.
    pub max_input_tokens: u64,
    /// The provider is asked to keep the response. Left out, it does.
    pub stores: bool,
    /// The response this one continues.
    pub previous: Option<String>,
}

impl Request {
    /// Reads a body that has already parsed with unique keys. With `priced`,
    /// settings that change the price of a call are refused too, and so are
    /// fields that are not known to be covered by the bounds.
    pub fn read(body: &[u8], priced: bool) -> Result<Self, Refusal> {
        let fields: Map<String, Value> = serde_json::from_slice(body).unwrap_or_default();
        let given = |key: &str| fields.get(key).filter(|value| !value.is_null());

        for key in [
            "background",
            "background_options",
            "conversation",
            "prompt",
            "context_management",
            "moderation",
        ] {
            if given(key).is_some_and(|value| *value != Value::Bool(false)) {
                return Err(Refusal::Hosted(key));
            }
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
        let max_output_tokens =
            given("max_output_tokens")
                .and_then(Value::as_u64)
                .ok_or(Refusal::Unbounded(
                    "max_output_tokens",
                    "set_max_output_tokens",
                ))?;
        let stores = match given("store") {
            None => true,
            Some(Value::Bool(stores)) => *stores,
            Some(_) => return Err(Refusal::Unbounded("store", "not_true_or_false")),
        };
        let previous = match given("previous_response_id") {
            None => None,
            Some(Value::String(id)) if usable_id(id) => Some(id.clone()),
            Some(_) => {
                return Err(Refusal::Unbounded(
                    "previous_response_id",
                    "not_a_response_id",
                ));
            }
        };

        // A token is at least one byte of text, so the length of the body
        // bounds what is written out in it. Media and opaque items can cost
        // more than their bytes.
        let mut written = true;
        let items = given("input").and_then(Value::as_array);
        for item in items.into_iter().flatten() {
            written &= read_item(item)?;
        }
        let max_input_tokens = if written {
            (body.len() as u64 + FRAMING_TOKENS).min(MAX_INPUT_TOKENS)
        } else {
            MAX_INPUT_TOKENS
        };
        Ok(Self {
            max_output_tokens,
            max_input_tokens,
            stores,
            previous,
        })
    }
}

/// Whether the input tokens of one item are bounded by its bytes. Only items
/// that the caller itself carries out are sent: nothing that refers to work or
/// files the provider holds.
fn read_item(item: &Value) -> Result<bool, Refusal> {
    let kind = match item.get("type").and_then(Value::as_str) {
        Some(kind) => kind,
        None if item.get("role").is_some() => "message",
        // An ID alone refers to a stored item.
        None => return Err(Refusal::Hosted("input")),
    };
    let mut written = match kind {
        "message"
        | "function_call"
        | "function_call_output"
        | "custom_tool_call"
        | "custom_tool_call_output" => true,
        "reasoning" | "compaction" => false,
        _ => return Err(Refusal::Hosted("input")),
    };
    let parts = ["content", "output"].into_iter();
    let parts = parts.filter_map(|key| item.get(key)?.as_array()).flatten();
    for part in parts {
        let given = |key: &str| part.get(key).is_some_and(|value| !value.is_null());
        // The provider would fetch or look up something of unknown size.
        if given("file_id") || given("file_url") {
            return Err(Refusal::Hosted("input"));
        }
        written &= matches!(
            part.get("type").and_then(Value::as_str),
            Some("input_text" | "output_text" | "refusal" | "reasoning_text" | "summary_text")
        );
    }
    Ok(written)
}

fn usable_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 512
}

fn is_call(item: &Value) -> bool {
    matches!(
        item.get("type").and_then(Value::as_str),
        Some("function_call" | "custom_tool_call")
    )
}

/// What a stored response leaves behind for the turn that continues it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub id: String,
    /// The reported input and output tokens: the history of the next turn.
    pub tokens: Option<u64>,
}

/// How a response object says it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Completed,
    Incomplete,
    Failed,
    /// Still running, or nothing that is known.
    Other,
}

/// What a response object says: a whole body, or the one in a terminal event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The `usage` object, for the accounting reader.
    pub usage: Option<Vec<u8>>,
    pub service_tier: Option<String>,
    pub status: Status,
    pub stop: Stop,
    /// The body has the provider's error shape.
    pub is_error: bool,
    /// The body is a response object.
    pub is_response: bool,
    /// The calls by output index, `None` where the ID cannot be kept.
    pub calls: Vec<(u64, Option<NativeActionId>)>,
    /// Set if the response ended in a state that can be continued.
    pub kept: Option<Kept>,
}

impl Response {
    pub fn read(body: &[u8]) -> Self {
        Self::of(&serde_json::from_slice(body).unwrap_or_default())
    }

    /// The model answered, whole or cut off.
    pub fn is_answer(&self) -> bool {
        self.is_response && matches!(self.status, Status::Completed | Status::Incomplete)
    }

    fn of(fields: &Value) -> Self {
        let text = |key: &str| fields.get(key).and_then(Value::as_str);
        let output = fields.get("output").and_then(Value::as_array);
        let output = output.map(Vec::as_slice).unwrap_or_default();
        let refused = output
            .iter()
            .filter_map(|item| item.get("content")?.as_array())
            .flatten()
            .any(|part| part.get("type").and_then(Value::as_str) == Some("refusal"));
        let status = match text("status") {
            Some("completed") => Status::Completed,
            Some("incomplete") => Status::Incomplete,
            Some("failed" | "cancelled") => Status::Failed,
            _ => Status::Other,
        };
        let why = fields.pointer("/incomplete_details/reason");
        let stop = match (status, why.and_then(Value::as_str)) {
            (Status::Incomplete, Some("content_filter")) => Stop::Refusal,
            (Status::Completed | Status::Incomplete, _) if refused => Stop::Refusal,
            (Status::Completed, _) => Stop::Finished,
            (Status::Incomplete, Some("max_output_tokens")) => Stop::Truncated,
            _ => Stop::Unknown,
        };
        let usage = fields.get("usage").filter(|usage| usage.is_object());
        let count = |key: &str| usage?.get(key)?.as_u64();
        let kept = text("id")
            .filter(|id| usable_id(id))
            .filter(|_| matches!(status, Status::Completed | Status::Incomplete))
            .map(|id| Kept {
                id: id.to_owned(),
                tokens: count("input_tokens")
                    .zip(count("output_tokens"))
                    .and_then(|(input, output)| input.checked_add(output)),
            });
        Self {
            usage: usage.and_then(|usage| serde_json::to_vec(usage).ok()),
            service_tier: text("service_tier").map(str::to_owned),
            status,
            stop,
            is_error: fields.get("error").is_some_and(Value::is_object),
            is_response: text("object") == Some("response"),
            calls: (0..)
                .zip(output)
                .filter(|(_, item)| is_call(item))
                .map(|(index, item)| (index, action_id(item, "call_id")))
                .collect(),
            kept,
        }
    }
}

/// Adds the calls and results of a request to `log`, and returns the turn an
/// answer to it takes. An output whose call is in an earlier response, which is
/// not held, counts as unmatched.
pub fn transcript(body: &[u8], log: &mut ActionLog, trust: Trust) -> u32 {
    let fields: Value = serde_json::from_slice(body).unwrap_or_default();
    let items = fields.get("input").and_then(Value::as_array);
    let items = items.map(Vec::as_slice).unwrap_or_default();
    for (at, item) in items.iter().enumerate() {
        let turn = u32::try_from(at).unwrap_or(u32::MAX);
        match item.get("type").and_then(Value::as_str) {
            _ if is_call(item) => match action_id(item, "call_id") {
                Some(id) => {
                    log.request(turn, id);
                }
                None => log.skip(),
            },
            Some("function_call_output" | "custom_tool_call_output") => {
                let evidence = EvidenceRef::new(format!("msg.{at}.0")).ok();
                match (action_id(item, "call_id"), evidence) {
                    (Some(id), Some(evidence)) => {
                        log.result(turn, &id, Reported::Success, trust, evidence);
                    }
                    _ => log.skip(),
                }
            }
            _ => {}
        }
    }
    let turns = u32::try_from(items.len().max(1)).unwrap_or(u32::MAX);
    log.close_before(turns.saturating_sub(1));
    turns
}

struct Call {
    id: Option<NativeActionId>,
    done: bool,
}

/// Reads a stream a chunk at a time. Only a terminal event ends it: a text or
/// item that is "done" is provisional. After a framing limit or a malformed
/// event it reports nothing more and the stream is never complete.
#[derive(Default)]
pub struct Observer {
    frames: Frames,
    /// The response of the terminal event.
    ended: Option<Response>,
    /// Its bytes, if the answer is wanted and fits.
    message: Option<Vec<u8>>,
    errored: bool,
    failed: bool,
    /// By output index.
    calls: BTreeMap<u64, Call>,
    limit: Option<usize>,
}

impl Observer {
    /// With `assemble`, the final response object is kept if it is at most
    /// that many bytes.
    pub fn new(assemble: Option<usize>) -> Self {
        Self {
            limit: assemble,
            ..Self::default()
        }
    }

    /// Whether an event that `bytes` complete carries part of the answer.
    pub fn observe_chunk(&mut self, bytes: &[u8]) -> bool {
        let mut useful = false;
        if self.ended.is_some() || self.errored || self.failed {
            return useful;
        }
        let mut frames = std::mem::take(&mut self.frames);
        let within = frames.read(bytes, |_, data| {
            match self.dispatch(data) {
                Some(part) => useful |= part,
                None => self.failed = true,
            }
            !(self.ended.is_some() || self.errored || self.failed)
        });
        self.frames = frames;
        self.failed |= !within;
        useful
    }

    /// The terminal event, once it has arrived.
    pub fn ended(&self) -> Option<&Response> {
        self.ended.as_ref()
    }

    /// `response.completed` or `response.incomplete` arrived.
    pub fn is_complete(&self) -> bool {
        let answered = self.ended.as_ref().is_some_and(|response| {
            matches!(response.status, Status::Completed | Status::Incomplete)
        });
        answered && !self.failed
    }

    /// `response.failed` or `error` arrived.
    pub fn has_error(&self) -> bool {
        self.errored
    }

    /// Some of the stream could not be read, so its counts are unknown.
    pub fn has_failed(&self) -> bool {
        self.failed
    }

    pub fn stop(&self) -> Stop {
        self.ended
            .as_ref()
            .map_or(Stop::Unknown, |response| response.stop)
    }

    pub fn tool_calls(&self) -> Vec<StreamCall> {
        let completed = self
            .ended
            .as_ref()
            .is_some_and(|response| response.status == Status::Completed);
        self.calls
            .iter()
            .map(|(&index, call)| StreamCall {
                index,
                id: call.id.clone(),
                complete: call.done || completed,
            })
            .collect()
    }

    /// The final response object, if it was asked for and the stream is
    /// complete.
    pub fn into_message(self) -> Option<Vec<u8>> {
        let complete = self.is_complete();
        self.message.filter(|_| complete)
    }

    /// `None` if the event cannot be read.
    fn dispatch(&mut self, data: &[u8]) -> Option<bool> {
        if data == b"[DONE]" {
            return Some(false);
        }
        let data: Map<String, Value> = serde_json::from_slice(data).ok()?;
        let kind = data.get("type").and_then(Value::as_str)?;
        match kind {
            "response.completed" | "response.incomplete" | "response.failed" => {
                let response = data.get("response").filter(|value| value.is_object())?;
                let mut ended = Response::of(response);
                let status = match kind {
                    "response.completed" => Status::Completed,
                    "response.incomplete" => Status::Incomplete,
                    _ => Status::Failed,
                };
                // A failure said by either the event or the object is one.
                if status == Status::Failed || ended.status == Status::Failed {
                    (ended.status, ended.stop, ended.kept) = (Status::Failed, Stop::Unknown, None);
                } else if ended.status != status {
                    return None;
                }
                for (index, id) in std::mem::take(&mut ended.calls) {
                    self.call(index, id, false)?;
                }
                self.errored = ended.status == Status::Failed;
                self.message = self.limit.and_then(|limit| {
                    let bytes = serde_json::to_vec(response).ok()?;
                    (bytes.len() <= limit).then_some(bytes)
                });
                self.ended = Some(ended);
                Some(false)
            }
            "error" => {
                self.errored = true;
                Some(false)
            }
            "response.output_item.added" | "response.output_item.done" => {
                let item = data.get("item")?;
                if is_call(item) {
                    let index = data.get("output_index")?.as_u64()?;
                    let done = kind == "response.output_item.done";
                    self.call(index, action_id(item, "call_id"), done)?;
                }
                Some(true)
            }
            // Anything else, known or not, is only passed on.
            _ => Some(kind.ends_with(".delta")),
        }
    }

    fn call(&mut self, index: u64, id: Option<NativeActionId>, done: bool) -> Option<()> {
        if !self.calls.contains_key(&index) && self.calls.len() == MAX_ITEMS {
            return None;
        }
        let call = self.calls.entry(index).or_insert(Call { id: None, done });
        call.id = call.id.take().or(id);
        call.done |= done;
        Some(())
    }
}
