//! Where the tool calls, results, media and signed state of a `/v1/messages`
//! body lie, as byte ranges of the original. Nothing is copied or rebuilt.
//!
//! A body may be changed only inside a [`Kind::Text`] block that is not
//! `protected`. Everything else, listed here or not (tool definitions,
//! parameters, punctuation), must reach the provider byte for byte.

use std::{collections::BTreeMap, ops::Range};

use serde_json::value::RawValue;
use zipthink_core::{
    ActionLog, BlockKind, BlockPath, DeliveryState, ErrorCode, EvidenceRef, Field, NativeActionId,
    NativeEnvelope, Protocol, Reported, Role, RunError, TraceId, Trust,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    ToolUse,
    ToolResult,
    Image,
    /// A document or an uploaded file.
    File,
    /// `thinking` and `redacted_thinking`.
    Signed,
    /// A type or shape this version does not know.
    Opaque,
}

/// One block of the body. It holds positions and an ID, never content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeBlock {
    /// Index in the envelope's `view().blocks`.
    pub block: usize,
    /// Index in a tool result's `content`, for an image or file inside one.
    pub nested: Option<usize>,
    pub path: BlockPath,
    pub role: Option<Role>,
    pub kind: Kind,
    /// The block's raw JSON value in the original bytes.
    pub span: Range<usize>,
    /// The raw JSON of a tool call's `input`.
    pub input: Option<Range<usize>>,
    /// A call's `id` or a result's `tool_use_id`, if usable as metadata.
    pub native_id: Option<NativeActionId>,
    /// What a result says about its call. It is a claim, not a receipt.
    pub reported: Option<Reported>,
    /// Must never be transformed.
    pub protected: bool,
}

/// The blocks of one body, in source order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockIndex {
    pub blocks: Vec<NativeBlock>,
    /// The number of `messages`, which is the turn an answer to them takes.
    pub messages: u32,
}

type Object<'a> = BTreeMap<String, &'a RawValue>;

fn object(json: &[u8]) -> Object<'_> {
    serde_json::from_slice(json).unwrap_or_default()
}

fn string(fields: &Object<'_>, key: &str) -> Option<String> {
    serde_json::from_str(fields.get(key)?.get()).ok()
}

fn kind_of(name: Option<&str>) -> Kind {
    match name {
        Some("text") => Kind::Text,
        Some("tool_use") => Kind::ToolUse,
        Some("tool_result") => Kind::ToolResult,
        Some("image") => Kind::Image,
        Some("document" | "container_upload") => Kind::File,
        Some("thinking" | "redacted_thinking") => Kind::Signed,
        _ => Kind::Opaque,
    }
}

/// Where `value`, borrowed from `bytes`, lies in it.
fn span(bytes: &[u8], value: &RawValue) -> Range<usize> {
    let start = value.get().as_ptr() as usize - bytes.as_ptr() as usize;
    start..start + value.get().len()
}

/// Indexes a request or a whole response. A body of another protocol cannot be
/// converted: it is refused here, before anything is sent.
pub fn index(envelope: &NativeEnvelope, trace: &TraceId) -> Result<BlockIndex, RunError> {
    if envelope.protocol() != Protocol::AnthropicMessages {
        return Err(incompatible(trace, "protocol", "no_conversion"));
    }
    let bytes = envelope.bytes();
    let messages: Vec<&RawValue> = object(bytes)
        .get("messages")
        .and_then(|list| serde_json::from_str(list.get()).ok())
        .unwrap_or_default();
    let mut blocks = Vec::new();
    for (number, block) in envelope.view().blocks.iter().enumerate() {
        let (Some(at), Some(raw)) = (envelope.block_span(number), envelope.block_bytes(number))
        else {
            continue;
        };
        let mut found = NativeBlock {
            block: number,
            nested: None,
            path: block.path,
            role: block.role,
            kind: Kind::Text,
            span: at,
            input: None,
            native_id: None,
            reported: None,
            protected: false,
        };
        // A bare string is a text block with nothing else in it.
        if raw.first() == Some(&b'"') && block.kind == BlockKind::Text {
            blocks.push(found);
            continue;
        }
        let fields = object(raw);
        found.kind = kind_of(string(&fields, "type").as_deref());
        // Unknown fields, such as citations, may refer to the exact text.
        let plain = fields
            .keys()
            .all(|key| ["type", "text", "cache_control"].contains(&key.as_str()));
        found.protected = found.kind != Kind::Text || !plain;
        let id = |key| string(&fields, key).and_then(|id| NativeActionId::new(id).ok());
        let mut media = Vec::new();
        match found.kind {
            Kind::ToolUse => {
                found.native_id = id("id");
                found.input = fields.get("input").map(|input| {
                    let inner = span(raw, input);
                    found.span.start + inner.start..found.span.start + inner.end
                });
            }
            Kind::ToolResult => {
                found.native_id = id("tool_use_id");
                let flag = fields.get("is_error").map(|flag| flag.get());
                found.reported = Some(match flag {
                    None | Some("false" | "null") => Reported::Success,
                    Some("true") => Reported::Error,
                    Some(_) => Reported::Unreadable,
                });
                let content = fields.get("content");
                let parts: Vec<&RawValue> = content
                    .and_then(|c| serde_json::from_str(c.get()).ok())
                    .unwrap_or_default();
                for (nested, part) in parts.into_iter().enumerate() {
                    let kind = string(&object(part.get().as_bytes()), "type");
                    let kind = kind_of(kind.as_deref());
                    if matches!(kind, Kind::Image | Kind::File) {
                        let inner = span(raw, part);
                        media.push(NativeBlock {
                            nested: Some(nested),
                            kind,
                            span: found.span.start + inner.start..found.span.start + inner.end,
                            native_id: None,
                            reported: None,
                            protected: true,
                            ..found.clone()
                        });
                    }
                }
            }
            _ => {}
        }
        blocks.push(found);
        blocks.append(&mut media);
    }
    // A signature can depend on everything before it, so editing earlier
    // content can invalidate it.
    // <https://platform.claude.com/docs/en/build-with-claude/preserved-thinking>
    if let Some(last) = blocks.iter().rposition(|b| b.kind == Kind::Signed) {
        let turn = blocks[last].path.item;
        for (at, block) in blocks.iter_mut().enumerate() {
            let same_turn = block.path.field == Field::Messages && block.path.item == turn;
            if at < last || same_turn || block.path.field == Field::System {
                block.protected = true;
            }
        }
    }
    Ok(BlockIndex {
        blocks,
        messages: u32::try_from(messages.len()).unwrap_or(u32::MAX),
    })
}

fn incompatible(trace: &TraceId, field: &str, reason: &'static str) -> RunError {
    RunError::new(ErrorCode::Unsupported, trace.clone())
        .with_field(field, reason)
        .with_delivery(DeliveryState::NotSent)
}

impl BlockIndex {
    /// Byte ranges that must never be transformed.
    pub fn protected(&self) -> impl Iterator<Item = Range<usize>> {
        let kept = self.blocks.iter().filter(|b| b.protected);
        kept.map(|block| block.span.clone())
    }

    /// Allows a change of `range` only if it lies inside one unprotected text
    /// block.
    pub fn check_transform(&self, range: &Range<usize>, trace: &TraceId) -> Result<(), RunError> {
        let inside = self
            .blocks
            .iter()
            .any(|b| !b.protected && b.span.start <= range.start && range.end <= b.span.end);
        if inside && range.start <= range.end {
            Ok(())
        } else {
            Err(incompatible(trace, "body", "protected_content"))
        }
    }

    /// Adds a request's calls and results to `log`. Calls that a later turn
    /// passed by without a result are left unresolved.
    pub fn transcript(&self, log: &mut ActionLog, trust: Trust) {
        for block in &self.blocks {
            let (Field::Messages, Some(item), None) =
                (block.path.field, block.path.item, block.nested)
            else {
                continue;
            };
            let Ok(turn) = u32::try_from(item) else {
                continue;
            };
            match (block.kind, block.role) {
                (Kind::ToolUse, Some(Role::Assistant)) => match &block.native_id {
                    Some(id) => {
                        log.request(turn, id.clone());
                    }
                    None => log.skip(),
                },
                (Kind::ToolResult, role) => {
                    let place = format!("msg.{item}.{}", block.path.part.unwrap_or(0));
                    let evidence = EvidenceRef::new(place).ok();
                    match (&block.native_id, block.reported, evidence) {
                        // Only a user turn carries results.
                        (Some(id), Some(reported), Some(evidence)) => {
                            let turn = if role == Some(Role::User) { turn } else { 0 };
                            log.result(turn, id, reported, trust, evidence);
                        }
                        _ => log.skip(),
                    }
                }
                _ => {}
            }
        }
        log.close_before(self.messages.saturating_sub(1));
    }

    /// Adds the calls of a whole response, which answers turn `turn`.
    pub fn answer(&self, log: &mut ActionLog, turn: u32) {
        for block in self.blocks.iter().filter(|b| b.kind == Kind::ToolUse) {
            match &block.native_id {
                Some(id) => {
                    log.request(turn, id.clone());
                }
                None => log.skip(),
            }
        }
    }
}
