//! Native wire bytes kept side by side with a typed view of their content blocks.

use std::{collections::BTreeMap, fmt, ops::Range, sync::Arc};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{Error as _, MapAccess, Visitor},
};
use serde_json::value::RawValue;

use crate::id::UpstreamRequestId;

/// Native protocol of a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Protocol {
    /// `/v1/messages`
    AnthropicMessages,
    /// `/v1/chat/completions`
    OpenaiChatCompletions,
    /// `/v1/responses`
    OpenaiResponses,
}

/// Top-level body field that holds content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Field {
    System,
    Instructions,
    Messages,
    Input,
    /// Content of an Anthropic response.
    Content,
}

impl Field {
    const ALL: [(Field, &'static str); 5] = [
        (Field::System, "system"),
        (Field::Instructions, "instructions"),
        (Field::Messages, "messages"),
        (Field::Input, "input"),
        (Field::Content, "content"),
    ];
}

/// Source role of a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    System,
    /// OpenAI `developer` role.
    Developer,
    User,
    Assistant,
    Tool,
    /// A role this version does not know.
    Other,
}

/// Content type of a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BlockKind {
    Text,
    Image,
    Document,
    ToolUse,
    ToolResult,
    /// Signed or encrypted reasoning that must be carried unchanged.
    Thinking,
    /// A type this version does not know. Never treat it as text.
    Other,
}

/// Structural position of a block. It holds no body text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockPath {
    pub field: Field,
    /// Index in a top-level array.
    pub item: Option<usize>,
    /// Index in that item's `content` array.
    pub part: Option<usize>,
}

/// One located content block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    pub path: BlockPath,
    pub role: Option<Role>,
    pub kind: BlockKind,
}

/// Typed view of a body. Equal JSON with different spacing gives equal views.
///
/// It lists content blocks only. Tool definitions, tool calls beside `content`
/// and other request features are not listed, so this view alone cannot show
/// that a body is safe to transform.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ParsedView {
    /// The requested or reporting model, as written in the body.
    pub model: Option<String>,
    /// The body's `stream` flag.
    pub stream: bool,
    /// Blocks in source order within each field.
    pub blocks: Vec<Block>,
}

impl fmt::Debug for ParsedView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParsedView")
            .field("model", &self.model.as_ref().map(|_| "<redacted>"))
            .field("stream", &self.stream)
            .field("blocks", &self.blocks)
            .finish()
    }
}

/// Status line facts of a provider response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    pub status: u16,
    pub request_id: Option<UpstreamRequestId>,
}

/// Content-free description of an envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvelopeMeta {
    pub protocol: Protocol,
    pub byte_len: usize,
    pub block_count: usize,
}

/// The body is not a JSON object with unambiguous keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MalformedBody;

impl fmt::Display for MalformedBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("malformed native body")
    }
}

impl std::error::Error for MalformedBody {}

/// Immutable native bytes plus a view of them. Cloning is cheap.
///
/// Deliberately not `Serialize`; use [`NativeEnvelope::meta`]. `Debug` is redacted.
#[derive(Clone)]
pub struct NativeEnvelope {
    protocol: Protocol,
    bytes: Arc<[u8]>,
    view: ParsedView,
    /// Byte range of each entry in `view.blocks`.
    spans: Vec<Range<usize>>,
    upstream: Option<Upstream>,
}

impl NativeEnvelope {
    /// Keeps `bytes` exactly and locates its content blocks.
    ///
    /// Duplicate keys in any inspected object are rejected, so the view cannot
    /// disagree with what the provider reads.
    pub fn parse(protocol: Protocol, bytes: impl Into<Arc<[u8]>>) -> Result<Self, MalformedBody> {
        let mut envelope = Self::opaque(protocol, bytes);
        let mut scan = Scan {
            base: envelope.bytes.as_ptr() as usize,
            view: ParsedView::default(),
            spans: Vec::new(),
        };
        scan.body(&envelope.bytes).map_err(|_| MalformedBody)?;
        (envelope.view, envelope.spans) = (scan.view, scan.spans);
        Ok(envelope)
    }

    /// Carries bytes that are not inspected, such as a non-JSON error body.
    pub fn opaque(protocol: Protocol, bytes: impl Into<Arc<[u8]>>) -> Self {
        Self {
            protocol,
            bytes: bytes.into(),
            view: ParsedView::default(),
            spans: Vec::new(),
            upstream: None,
        }
    }

    /// Attaches the provider's status and request ID to a response.
    pub fn with_upstream(mut self, upstream: Upstream) -> Self {
        self.upstream = Some(upstream);
        self
    }

    pub fn protocol(&self) -> Protocol {
        self.protocol
    }

    /// The exact native bytes. Never log them.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn view(&self) -> &ParsedView {
        &self.view
    }

    /// The raw JSON value of `view().blocks[index]`. Never log it.
    pub fn block_bytes(&self, index: usize) -> Option<&[u8]> {
        self.spans.get(index).map(|span| &self.bytes[span.clone()])
    }

    /// Where `block_bytes(index)` lies in `bytes()`.
    pub fn block_span(&self, index: usize) -> Option<Range<usize>> {
        self.spans.get(index).cloned()
    }

    pub fn upstream(&self) -> Option<&Upstream> {
        self.upstream.as_ref()
    }

    pub fn meta(&self) -> EnvelopeMeta {
        EnvelopeMeta {
            protocol: self.protocol,
            byte_len: self.bytes.len(),
            block_count: self.view.blocks.len(),
        }
    }
}

impl fmt::Debug for NativeEnvelope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeEnvelope")
            .field("protocol", &self.protocol)
            .field("bytes", &format_args!("<{} redacted>", self.bytes.len()))
            .field("block_count", &self.view.blocks.len())
            .field("upstream", &self.upstream)
            .finish()
    }
}

/// A JSON object whose values borrow from the input. Duplicate keys are errors.
struct Object<'a>(BTreeMap<String, &'a RawValue>);

impl<'de: 'a, 'a> Deserialize<'de> for Object<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = Object<'a>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut fields = BTreeMap::new();
                while let Some((key, value)) = map.next_entry::<String, &'de RawValue>()? {
                    if fields.insert(key, value).is_some() {
                        return Err(M::Error::custom("duplicate key"));
                    }
                }
                Ok(Object(fields))
            }
        }
        deserializer.deserialize_map(V(std::marker::PhantomData))
    }
}

impl Object<'_> {
    fn string(&self, key: &str) -> Option<String> {
        serde_json::from_str(self.0.get(key)?.get()).ok()
    }

    fn role(&self) -> Option<Role> {
        self.0.get("role")?;
        Some(match self.string("role").as_deref() {
            Some("system") => Role::System,
            Some("developer") => Role::Developer,
            Some("user") => Role::User,
            Some("assistant") => Role::Assistant,
            Some("tool") => Role::Tool,
            _ => Role::Other,
        })
    }

    fn is_message(&self, path: BlockPath) -> bool {
        matches!(path.field, Field::Messages | Field::Input)
            && path.part.is_none()
            && (!self.0.contains_key("type") || self.string("type").as_deref() == Some("message"))
    }

    fn kind(&self) -> BlockKind {
        match self.string("type").as_deref() {
            Some("text" | "input_text" | "output_text") => BlockKind::Text,
            Some("image" | "image_url" | "input_image") => BlockKind::Image,
            Some("document" | "file" | "input_file") => BlockKind::Document,
            Some("tool_use" | "function_call") => BlockKind::ToolUse,
            Some("tool_result" | "function_call_output") => BlockKind::ToolResult,
            Some("thinking" | "redacted_thinking" | "reasoning") => BlockKind::Thinking,
            _ => BlockKind::Other,
        }
    }
}

struct Scan {
    base: usize,
    view: ParsedView,
    spans: Vec<Range<usize>>,
}

impl Scan {
    fn body(&mut self, bytes: &[u8]) -> serde_json::Result<()> {
        let body: Object = serde_json::from_slice(bytes)?;
        self.view.model = body.string("model");
        if let Some(stream) = body.0.get("stream") {
            let stream: Option<bool> = serde_json::from_str(stream.get())?;
            self.view.stream = stream.unwrap_or(false);
        }
        for (field, name) in Field::ALL {
            let Some(value) = body.0.get(name) else {
                continue;
            };
            let path = BlockPath {
                field,
                item: None,
                part: None,
            };
            let role = match field {
                Field::System | Field::Instructions => Some(Role::System),
                Field::Content => body.role(),
                Field::Messages | Field::Input => None,
            };
            self.content(value, path, role)?;
        }
        Ok(())
    }

    /// A string is one text block; an array holds messages or blocks.
    fn content(
        &mut self,
        value: &RawValue,
        path: BlockPath,
        role: Option<Role>,
    ) -> serde_json::Result<()> {
        match value.get().as_bytes().first() {
            Some(b'"') => self.push(value, path, role, BlockKind::Text),
            Some(b'[') => {
                let items: Vec<&RawValue> = serde_json::from_str(value.get())?;
                for (index, item) in items.into_iter().enumerate() {
                    let mut path = path;
                    match path.item {
                        None => path.item = Some(index),
                        Some(_) => path.part = Some(index),
                    }
                    if !item.get().starts_with('{') {
                        self.push(item, path, role, BlockKind::Other);
                        continue;
                    }
                    let object: Object = serde_json::from_str(item.get())?;
                    let role = object.role().or(role);
                    match object.0.get("content") {
                        // Only a message is unwrapped. A block with its own
                        // `content`, such as a tool result, stays one block.
                        Some(content) if object.is_message(path) => {
                            self.content(content, path, role)?;
                        }
                        _ => self.push(item, path, role, object.kind()),
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn push(&mut self, value: &RawValue, path: BlockPath, role: Option<Role>, kind: BlockKind) {
        // `value` borrows from the scanned buffer, so its address gives its offset.
        let start = value.get().as_ptr() as usize - self.base;
        self.spans.push(start..start + value.get().len());
        self.view.blocks.push(Block { path, role, kind });
    }
}
