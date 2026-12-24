//! Reads the features of a native request body.
//!
//! [`crate::envelope::ParsedView`] lists content blocks only, so this walks the
//! whole body against an allow list per protocol. A field, block type, role or
//! shape that is not listed makes the request unrecognized, which resolves to
//! unsupported.

use std::{collections::BTreeSet, fmt};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{Error as _, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};

use crate::envelope::{NativeEnvelope, Protocol};

/// Anthropic-defined tool types that the *caller* runs, each with the most
/// input tokens its definition is documented to add. A dated version that the
/// pricing page gives no figure for is not listed, so it is refused like a
/// hosted tool.
/// <https://platform.claude.com/docs/en/about-claude/pricing#specific-tool-pricing>
pub const CALLER_TOOLS: [(&str, u64); 6] = [
    ("bash_20250124", 325),
    ("text_editor_20250728", 974),
    // "466-499" of system prompt plus "about 735" per definition.
    ("computer_20251124", 1_234),
    ("computer_20250124", 1_234),
    // "About 4,590" on the dearest model.
    ("computer_toolset_20260801", 4_590),
    // "About 6,670", and "about 880" more with every optional member.
    ("browser_toolset_20260801", 7_550),
];

/// The documented overhead of a caller-run Anthropic tool type, or `None` for
/// any other type.
pub fn caller_tool_tokens(kind: &str) -> Option<u64> {
    let found = CALLER_TOOLS.iter().find(|(name, _)| *name == kind);
    found.map(|(_, tokens)| *tokens)
}

/// A block type or request flag. The declaration order is the canonical order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Feature {
    Text,
    Image,
    Document,
    ToolUse,
    ToolResult,
    /// Signed or encrypted reasoning that must be carried unchanged.
    Signed,
    /// Tool definitions.
    Tools,
    ToolChoice,
    JsonObject,
    JsonSchema,
    /// The request asks the model to reason.
    Reasoning,
    CacheControl,
    /// Depends on an earlier response held by the provider.
    Continuation,
    /// The provider keeps the response.
    Stored,
    Stream,
}

impl Feature {
    pub fn is_block(self) -> bool {
        self <= Self::Signed
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Image => "image",
            Self::Document => "document",
            Self::ToolUse => "tool_use",
            Self::ToolResult => "tool_result",
            Self::Signed => "signed",
            Self::Tools => "tools",
            Self::ToolChoice => "tool_choice",
            Self::JsonObject => "json_object",
            Self::JsonSchema => "json_schema",
            Self::Reasoning => "reasoning",
            Self::CacheControl => "cache_control",
            Self::Continuation => "continuation",
            Self::Stored => "stored",
            Self::Stream => "stream",
        }
    }
}

/// Why a body has no feature set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Problem {
    Unparsed,
    Unrecognized,
}

type Read<T = ()> = Result<T, Problem>;

/// What a request body uses.
#[derive(Clone, PartialEq, Eq)]
pub struct NativeFeatures {
    protocol: Protocol,
    model: Option<String>,
    features: Read<BTreeSet<Feature>>,
}

impl fmt::Debug for NativeFeatures {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeFeatures")
            .field("protocol", &self.protocol)
            .field("features", &self.features)
            .finish_non_exhaustive()
    }
}

impl NativeFeatures {
    pub fn of(request: &NativeEnvelope) -> Self {
        let protocol = request.protocol();
        let mut walk = Walk::default();
        let features = serde_json::from_slice::<Strict>(request.bytes())
            .map_err(|_| Problem::Unparsed)
            .and_then(|Strict(body)| walk.body(protocol, body))
            .map(|()| walk.features);
        Self {
            protocol,
            model: walk.model,
            features,
        }
    }

    pub fn protocol(&self) -> Protocol {
        self.protocol
    }

    /// Whether the body is not JSON, repeats a key or nests too deeply, so
    /// that a provider might read it differently. Such a body is not forwarded.
    pub fn is_unparsed(&self) -> bool {
        self.features == Err(Problem::Unparsed)
    }

    /// The sorted features, or `None` if anything was not recognized.
    pub fn features(&self) -> Option<&BTreeSet<Feature>> {
        self.features.as_ref().ok()
    }

    pub(super) fn parts(&self) -> Result<(Option<&str>, &BTreeSet<Feature>), &'static str> {
        match &self.features {
            Ok(features) => Ok((self.model.as_deref(), features)),
            Err(Problem::Unparsed) => Err("unparsed_body"),
            Err(Problem::Unrecognized) => Err("unrecognized_feature"),
        }
    }
}

/// JSON with unique keys, so it cannot differ from what a provider reads.
struct Strict(Value);

impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Strict;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> Result<Strict, E> {
                Ok(Strict(Value::Null))
            }
            fn visit_bool<E>(self, v: bool) -> Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_str<E>(self, v: &str) -> Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Strict, S::Error> {
                let mut items = Vec::new();
                while let Some(Strict(item)) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Strict(items.into()))
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Strict, M::Error> {
                let mut fields = Map::new();
                while let Some((key, Strict(value))) = map.next_entry::<String, Strict>()? {
                    if fields.insert(key, value).is_some() {
                        return Err(M::Error::custom("duplicate key"));
                    }
                }
                Ok(Strict(fields.into()))
            }
        }
        deserializer.deserialize_any(V)
    }
}

const UNKNOWN: Problem = Problem::Unrecognized;

fn object(value: &Value) -> Read<&Map<String, Value>> {
    value.as_object().ok_or(UNKNOWN)
}

fn array(value: &Value) -> Read<&Vec<Value>> {
    value.as_array().ok_or(UNKNOWN)
}

fn only(map: &Map<String, Value>, keys: &[&str]) -> Read {
    if map.keys().all(|key| keys.contains(&key.as_str())) {
        Ok(())
    } else {
        Err(UNKNOWN)
    }
}

fn text<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}

fn inline(url: Option<&Value>) -> Read {
    // A remote URL makes the provider fetch something not in the request.
    match url.and_then(Value::as_str) {
        Some(url) if url.starts_with("data:") => Ok(()),
        _ => Err(UNKNOWN),
    }
}

#[derive(Default)]
struct Walk {
    model: Option<String>,
    features: BTreeSet<Feature>,
}

impl Walk {
    fn add(&mut self, feature: Feature) {
        self.features.insert(feature);
    }

    fn body(&mut self, protocol: Protocol, body: Value) -> Read {
        let Value::Object(mut body) = body else {
            return Err(Problem::Unparsed);
        };
        // An explicit null is the same as an omitted field.
        body.retain(|_, value| !value.is_null());
        self.model = text(&body, "model").map(String::from);
        if let Some(stream) = body.get("stream")
            && stream.as_bool().ok_or(UNKNOWN)?
        {
            self.add(Feature::Stream);
        }
        match protocol {
            Protocol::AnthropicMessages => self.messages(&body),
            Protocol::OpenaiChatCompletions => self.chat(&body),
            Protocol::OpenaiResponses => self.responses(&body),
        }
    }

    // Anthropic Messages.

    fn messages(&mut self, body: &Map<String, Value>) -> Read {
        for (key, value) in body {
            match key.as_str() {
                "model" | "stream" | "max_tokens" | "temperature" | "top_p" | "top_k"
                | "stop_sequences" | "metadata" | "service_tier" => {}
                "system" => self.content(value, Self::text_block)?,
                "messages" => {
                    for message in array(value)? {
                        let message = object(message)?;
                        only(message, &["role", "content"])?;
                        if !matches!(text(message, "role"), Some("user" | "assistant")) {
                            return Err(UNKNOWN);
                        }
                        self.content(message.get("content").ok_or(UNKNOWN)?, Self::block)?;
                    }
                }
                "tools" => {
                    for tool in array(value)? {
                        let tool = object(tool)?;
                        only(
                            tool,
                            &[
                                "type",
                                "name",
                                "description",
                                "input_schema",
                                "cache_control",
                            ],
                        )?;
                        // Any other type has no evidence: it may run at the provider.
                        if tool.get("type").is_some_and(|t| t != "custom") {
                            return Err(UNKNOWN);
                        }
                        self.cached(tool)?;
                    }
                    self.add(Feature::Tools);
                }
                "tool_choice" => {
                    only(
                        object(value)?,
                        &["type", "name", "disable_parallel_tool_use"],
                    )?;
                    self.add(Feature::ToolChoice);
                }
                "thinking" => {
                    let thinking = object(value)?;
                    only(thinking, &["type", "budget_tokens", "display"])?;
                    if text(thinking, "type") != Some("disabled") {
                        self.add(Feature::Reasoning);
                    }
                }
                "output_config" => {
                    let config = object(value)?;
                    only(config, &["format"])?;
                    if let Some(format) = config.get("format") {
                        self.format(format, &["type", "schema"])?;
                    }
                }
                "cache_control" => self.add(Feature::CacheControl),
                _ => return Err(UNKNOWN),
            }
        }
        Ok(())
    }

    /// A string is one text block; otherwise every item goes to `item`.
    fn content(&mut self, value: &Value, item: fn(&mut Self, &Map<String, Value>) -> Read) -> Read {
        if value.is_string() {
            self.add(Feature::Text);
            return Ok(());
        }
        for block in array(value)? {
            item(self, object(block)?)?;
        }
        Ok(())
    }

    fn cached(&mut self, map: &Map<String, Value>) -> Read {
        if let Some(control) = map.get("cache_control").filter(|c| !c.is_null()) {
            only(object(control)?, &["type", "ttl"])?;
            self.add(Feature::CacheControl);
        }
        Ok(())
    }

    fn text_block(&mut self, block: &Map<String, Value>) -> Read {
        only(block, &["type", "text", "cache_control"])?;
        if text(block, "type") != Some("text") {
            return Err(UNKNOWN);
        }
        self.add(Feature::Text);
        self.cached(block)
    }

    /// A block allowed inside a tool result.
    fn result_block(&mut self, block: &Map<String, Value>) -> Read {
        match text(block, "type") {
            Some("text") => return self.text_block(block),
            Some("image") => {
                only(block, &["type", "source", "cache_control"])?;
                self.source(block, &["base64"])?;
                self.add(Feature::Image);
            }
            Some("document") => {
                only(
                    block,
                    &["type", "source", "title", "context", "cache_control"],
                )?;
                self.source(block, &["base64", "text"])?;
                self.add(Feature::Document);
            }
            _ => return Err(UNKNOWN),
        }
        self.cached(block)
    }

    /// A source carried in the request, not a URL or a stored file.
    fn source(&mut self, block: &Map<String, Value>, types: &[&str]) -> Read {
        let source = object(block.get("source").ok_or(UNKNOWN)?)?;
        only(source, &["type", "media_type", "data"])?;
        if text(source, "type").is_some_and(|t| types.contains(&t)) {
            Ok(())
        } else {
            Err(UNKNOWN)
        }
    }

    fn block(&mut self, block: &Map<String, Value>) -> Read {
        match text(block, "type") {
            // Opaque: carried byte for byte, so its fields do not matter.
            Some("thinking" | "redacted_thinking") => self.add(Feature::Signed),
            Some("tool_use") => {
                only(block, &["type", "id", "name", "input", "cache_control"])?;
                self.add(Feature::ToolUse);
                self.cached(block)?;
            }
            Some("tool_result") => {
                only(
                    block,
                    &[
                        "type",
                        "tool_use_id",
                        "content",
                        "is_error",
                        "cache_control",
                    ],
                )?;
                if let Some(content) = block.get("content") {
                    self.content(content, Self::result_block)?;
                }
                self.add(Feature::ToolResult);
                self.cached(block)?;
            }
            _ => return self.result_block(block),
        }
        Ok(())
    }

    // OpenAI, both endpoints.

    /// `{"type": "text" | "json_object" | "json_schema", ..}`
    fn format(&mut self, value: &Value, keys: &[&str]) -> Read {
        let format = object(value)?;
        only(format, keys)?;
        match text(format, "type") {
            Some("text") => {}
            Some("json_object") => self.add(Feature::JsonObject),
            Some("json_schema") => self.add(Feature::JsonSchema),
            _ => return Err(UNKNOWN),
        }
        Ok(())
    }

    /// Function tools only: other types are run by the provider.
    fn functions(&mut self, value: &Value, keys: &[&str]) -> Read {
        for tool in array(value)? {
            let tool = object(tool)?;
            only(tool, keys)?;
            if text(tool, "type") != Some("function") {
                return Err(UNKNOWN);
            }
        }
        self.add(Feature::Tools);
        Ok(())
    }

    fn choice(&mut self, value: &Value) -> Read {
        match value {
            Value::String(s) if matches!(s.as_str(), "auto" | "none" | "required") => {}
            Value::Object(o) if text(o, "type") == Some("function") => {
                only(o, &["type", "name", "function"])?;
            }
            _ => return Err(UNKNOWN),
        }
        self.add(Feature::ToolChoice);
        Ok(())
    }

    // OpenAI Chat Completions.

    fn chat(&mut self, body: &Map<String, Value>) -> Read {
        for (key, value) in body {
            match key.as_str() {
                "model"
                | "stream"
                | "max_tokens"
                | "max_completion_tokens"
                | "temperature"
                | "top_p"
                | "stop"
                | "presence_penalty"
                | "frequency_penalty"
                | "seed"
                | "user"
                | "parallel_tool_calls" => {}
                "stream_options" => only(object(value)?, &["include_usage"])?,
                "n" if value == 1 => {}
                "store" => {
                    if value.as_bool().ok_or(UNKNOWN)? {
                        self.add(Feature::Stored);
                    }
                }
                "reasoning_effort" => self.add(Feature::Reasoning),
                "prompt_cache_key" => self.add(Feature::CacheControl),
                "response_format" => self.format(value, &["type", "json_schema"])?,
                "tools" => self.functions(value, &["type", "function"])?,
                "tool_choice" => self.choice(value)?,
                "messages" => {
                    for message in array(value)? {
                        self.chat_message(object(message)?)?;
                    }
                }
                _ => return Err(UNKNOWN),
            }
        }
        Ok(())
    }

    fn chat_message(&mut self, message: &Map<String, Value>) -> Read {
        only(
            message,
            &["role", "content", "name", "tool_calls", "tool_call_id"],
        )?;
        let result = match text(message, "role") {
            Some("system" | "developer" | "user" | "assistant") => false,
            Some("tool") => true,
            _ => return Err(UNKNOWN),
        };
        if result {
            self.add(Feature::ToolResult);
        }
        if let Some(content) = message.get("content").filter(|c| !c.is_null()) {
            self.content(content, Self::chat_part)?;
        }
        if let Some(calls) = message.get("tool_calls").filter(|c| !c.is_null()) {
            for call in array(calls)? {
                let call = object(call)?;
                only(call, &["id", "type", "function"])?;
                if text(call, "type") != Some("function") {
                    return Err(UNKNOWN);
                }
                self.add(Feature::ToolUse);
            }
        }
        Ok(())
    }

    fn chat_part(&mut self, part: &Map<String, Value>) -> Read {
        match text(part, "type") {
            Some("text") => {
                only(part, &["type", "text"])?;
                self.add(Feature::Text);
            }
            Some("image_url") => {
                only(part, &["type", "image_url"])?;
                let image = object(part.get("image_url").ok_or(UNKNOWN)?)?;
                only(image, &["url", "detail"])?;
                inline(image.get("url"))?;
                self.add(Feature::Image);
            }
            Some("file") => {
                only(part, &["type", "file"])?;
                let file = object(part.get("file").ok_or(UNKNOWN)?)?;
                only(file, &["file_data", "filename"])?;
                self.add(Feature::Document);
            }
            _ => return Err(UNKNOWN),
        }
        Ok(())
    }

    // OpenAI Responses.

    fn responses(&mut self, body: &Map<String, Value>) -> Read {
        // Storage is on unless the request turns it off.
        match body.get("store") {
            Some(store) if !store.as_bool().ok_or(UNKNOWN)? => {}
            _ => self.add(Feature::Stored),
        }
        for (key, value) in body {
            match key.as_str() {
                "model"
                | "stream"
                | "store"
                | "max_output_tokens"
                | "temperature"
                | "top_p"
                | "metadata"
                | "user"
                | "parallel_tool_calls" => {}
                "instructions" => {
                    value.as_str().ok_or(UNKNOWN)?;
                    self.add(Feature::Text);
                }
                "input" => {
                    if value.is_string() {
                        self.add(Feature::Text);
                    } else {
                        for item in array(value)? {
                            self.item(object(item)?)?;
                        }
                    }
                }
                "previous_response_id" => self.add(Feature::Continuation),
                "reasoning" => {
                    only(object(value)?, &["effort", "summary"])?;
                    self.add(Feature::Reasoning);
                }
                "include"
                    if array(value)?
                        .iter()
                        .all(|v| v == "reasoning.encrypted_content") =>
                {
                    self.add(Feature::Reasoning);
                }
                "prompt_cache_key" => self.add(Feature::CacheControl),
                "text" => {
                    let config = object(value)?;
                    only(config, &["format"])?;
                    if let Some(format) = config.get("format") {
                        self.format(format, &["type", "name", "schema", "strict", "description"])?;
                    }
                }
                "tools" => self.functions(
                    value,
                    &["type", "name", "description", "parameters", "strict"],
                )?,
                "tool_choice" => self.choice(value)?,
                _ => return Err(UNKNOWN),
            }
        }
        Ok(())
    }

    fn item(&mut self, item: &Map<String, Value>) -> Read {
        match item.get("type").map(Value::as_str) {
            None | Some(Some("message")) => {
                only(item, &["type", "role", "content", "id", "status"])?;
                if !matches!(
                    text(item, "role"),
                    Some("system" | "developer" | "user" | "assistant")
                ) {
                    return Err(UNKNOWN);
                }
                self.content(item.get("content").ok_or(UNKNOWN)?, Self::part)?;
            }
            Some(Some("function_call")) => {
                only(
                    item,
                    &["type", "call_id", "name", "arguments", "id", "status"],
                )?;
                self.add(Feature::ToolUse);
            }
            Some(Some("function_call_output")) => {
                only(item, &["type", "call_id", "output", "id", "status"])?;
                self.content(item.get("output").ok_or(UNKNOWN)?, Self::part)?;
                self.add(Feature::ToolResult);
            }
            // Opaque: carried byte for byte.
            Some(Some("reasoning")) => self.add(Feature::Signed),
            _ => return Err(UNKNOWN),
        }
        Ok(())
    }

    fn part(&mut self, part: &Map<String, Value>) -> Read {
        match text(part, "type") {
            Some("input_text") => {
                only(part, &["type", "text"])?;
                self.add(Feature::Text);
            }
            Some("output_text") => {
                only(part, &["type", "text", "annotations"])?;
                if let Some(annotations) = part.get("annotations")
                    && !array(annotations)?.is_empty()
                {
                    return Err(UNKNOWN);
                }
                self.add(Feature::Text);
            }
            Some("input_image") => {
                only(part, &["type", "image_url", "detail"])?;
                inline(part.get("image_url"))?;
                self.add(Feature::Image);
            }
            Some("input_file") => {
                only(part, &["type", "file_data", "filename"])?;
                self.add(Feature::Document);
            }
            _ => return Err(UNKNOWN),
        }
        Ok(())
    }
}
