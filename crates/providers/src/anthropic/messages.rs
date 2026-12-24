//! Side views of `/v1/messages` request and response bodies.

use std::collections::BTreeMap;

use serde_json::{Value, value::RawValue};
use zipthink_core::capability::caller_tool_tokens;

/// No current Claude model accepts more input than this; a longer prompt is
/// rejected before it is billed.
/// <https://platform.claude.com/docs/en/build-with-claude/context-windows>
const CONTEXT_WINDOW: u64 = 1_000_000;
/// The system prompt the provider adds when tools are defined, at its largest.
/// <https://platform.claude.com/docs/en/about-claude/pricing>
const TOOL_PROMPT_TOKENS: u64 = 804;
/// Message and system framing that no byte of the body stands for.
const FRAMING_TOKENS: u64 = 1_000;
/// More than the largest image costs, however few bytes encode it.
const IMAGE_TOKENS: u64 = 6_000;

/// Body keys whose cost is covered by the input and output bounds. A key that
/// is not here may start provider work that nothing below counts.
const BOUNDED_KEYS: [&str; 16] = [
    "model",
    "messages",
    "max_tokens",
    "system",
    "stop_sequences",
    "stream",
    "temperature",
    "top_p",
    "top_k",
    "metadata",
    "service_tier",
    "tools",
    "tool_choice",
    "thinking",
    "output_config",
    "cache_control",
];

/// The facts of a request that decide what it can cost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub max_tokens: Option<u64>,
    /// The most input tokens the provider can bill, or `None` when the request
    /// can start work with no such limit, such as a server tool.
    pub max_input_tokens: Option<u64>,
    /// It asks the provider to run a tool: a server tool, an MCP server, or a
    /// tool type that is not known to run at the caller. No policy approves
    /// one in this version.
    pub hosted_tools: bool,
    /// Fast mode, which has its own rates.
    pub fast: bool,
    pub inference_geo: Option<String>,
}

impl Request {
    /// Reads a body that has already parsed with unique keys. `None` if it is
    /// not a JSON object.
    pub fn read(body: &[u8]) -> Option<Self> {
        let Ok(Value::Object(mut fields)) = serde_json::from_slice(body) else {
            return None;
        };
        let speed = fields.remove("speed");
        let geo = fields.remove("inference_geo");
        // What caller-run Anthropic tools add beyond their bytes.
        let mut overhead = 0u64;
        let mut hosted_tools = fields.contains_key("mcp_servers");
        let tools = fields.get("tools").and_then(Value::as_array);
        for tool in tools.into_iter().flatten() {
            match tool.get("type").map(Value::as_str) {
                None | Some(Some("custom")) => {}
                Some(kind) => match kind.and_then(caller_tool_tokens) {
                    Some(tokens) => overhead = overhead.saturating_add(tokens),
                    None => hosted_tools = true,
                },
            }
        }
        let bounded = !hosted_tools && fields.keys().all(|k| BOUNDED_KEYS.contains(&k.as_str()));
        let max_input_tokens = bounded.then(|| {
            // A token is at least one byte of text, so the length of the body
            // bounds what is written out in it.
            let mut tokens = body.len() as u64 + FRAMING_TOKENS + overhead;
            if fields.contains_key("tools") {
                tokens += TOOL_PROMPT_TOKENS;
            }
            let mut outside = false;
            for value in fields.values() {
                count_media(value, &mut tokens, &mut outside);
            }
            if outside {
                CONTEXT_WINDOW
            } else {
                tokens.min(CONTEXT_WINDOW)
            }
        });
        Some(Self {
            max_tokens: fields.get("max_tokens").and_then(Value::as_u64),
            max_input_tokens,
            hosted_tools,
            fast: speed.as_ref().and_then(Value::as_str) == Some("fast"),
            inference_geo: geo.and_then(|g| g.as_str().map(str::to_owned)),
        })
    }
}

/// Adds the cost of images. `outside` is set for content whose size the body
/// does not show: a URL, an uploaded file, or a PDF with compressed pages.
fn count_media(value: &Value, tokens: &mut u64, outside: &mut bool) {
    match value {
        Value::Array(items) => {
            for item in items {
                count_media(item, tokens, outside);
            }
        }
        Value::Object(fields) => {
            let kind = fields.get("type").and_then(Value::as_str);
            let source = fields.get("source").and_then(|s| s.get("type"));
            let source = source.and_then(Value::as_str);
            match (kind, source) {
                (Some("image"), Some("base64")) => *tokens = tokens.saturating_add(IMAGE_TOKENS),
                (Some("document"), Some("text" | "content")) => {}
                (Some("image" | "document"), _) => *outside = true,
                _ => {}
            }
            for item in fields.values() {
                count_media(item, tokens, outside);
            }
        }
        _ => {}
    }
}

/// How the provider says an answer ended. None of these says that the task
/// was done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// The model finished its turn, or asked for a tool.
    Finished,
    Refusal,
    /// Cut off at `max_tokens` or at the context window.
    Truncated,
    /// Stopped to be continued by another request.
    Paused,
    /// No reason, or one this version does not know.
    Unknown,
}

impl Stop {
    /// Reads a `stop_reason`.
    pub fn of(reason: Option<&str>) -> Self {
        match reason {
            Some("end_turn" | "stop_sequence" | "tool_use") => Self::Finished,
            Some("refusal") => Self::Refusal,
            Some("max_tokens" | "model_context_window_exceeded") => Self::Truncated,
            Some("pause_turn") => Self::Paused,
            _ => Self::Unknown,
        }
    }
}

/// What a whole, non-streaming response body says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The `usage` object as written, for the accounting reader.
    pub usage: Option<Vec<u8>>,
    pub stop: Stop,
    /// The body has the provider's error shape.
    pub is_error: bool,
    /// The body is a message.
    pub is_message: bool,
}

impl Response {
    pub fn read(body: &[u8]) -> Self {
        let fields: BTreeMap<String, &RawValue> = serde_json::from_slice(body).unwrap_or_default();
        let text = |name| -> Option<String> { serde_json::from_str(fields.get(name)?.get()).ok() };
        let kind = text("type");
        let is_object = |name| fields.get(name).is_some_and(|v| v.get().starts_with('{'));
        let stop = Stop::of(text("stop_reason").as_deref());
        Self {
            usage: is_object("usage").then(|| fields["usage"].get().into()),
            stop,
            is_error: kind.as_deref() == Some("error") && is_object("error"),
            is_message: kind.as_deref() == Some("message"),
        }
    }
}

/// Whether the provider does not bill an error response with this status:
/// "Failed requests aren't charged." A timeout (504) is left out, since the
/// work may have finished.
/// <https://support.claude.com/en/articles/8977456-how-do-i-pay-for-my-claude-api-usage>
pub fn unbilled_error(status: u16) -> bool {
    matches!(status, 400 | 401 | 402 | 403 | 404 | 413 | 429 | 500 | 529)
}
