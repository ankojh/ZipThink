//! Where the tool calls, results, media and signed state of a `/v1/responses`
//! body lie, as byte ranges of the original. Nothing is copied or rebuilt.
//!
//! A body may be changed only inside a [`Kind::Text`] block that is not
//! `protected`, or inside the quotes of an `editable` [`NativeText`] (the text
//! of a tool result). Everything else, listed here
//! or not (tool definitions, parameters, punctuation), must reach the provider
//! byte for byte.

use std::{collections::BTreeMap, ops::Range};

use serde::de::{Deserializer as _, Error as _, MapAccess, Visitor};
use serde_json::value::RawValue;
use zipthink_core::{
    BlockKind, BlockPath, DeliveryState, ErrorCode, Field, NativeActionId, NativeEnvelope,
    Protocol, Reported, Role, RunError, TraceId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    ToolUse,
    ToolResult,
    Image,
    File,
    /// `reasoning` and `compaction`, which hold encrypted state.
    Signed,
    /// A type or shape this version does not know.
    Opaque,
}

/// One block of the body. It holds positions and an ID, never content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeBlock {
    /// Index in the envelope's `view().blocks`.
    pub block: usize,
    /// Index in a tool result's `output`, for an image or file inside one.
    pub nested: Option<usize>,
    pub path: BlockPath,
    pub role: Option<Role>,
    pub kind: Kind,
    /// The block's raw JSON value in the original bytes.
    pub span: Range<usize>,
    /// The raw JSON of a call's `arguments`, or of a custom call's `input`.
    pub input: Option<Range<usize>>,
    /// The `call_id` of a call or a result, if usable as metadata.
    pub native_id: Option<NativeActionId>,
    /// Set for a result. The protocol has no error flag, so an output is taken
    /// as success. It is a claim, not a receipt.
    pub reported: Option<Reported>,
    /// Must never be transformed.
    pub protected: bool,
}

/// One JSON string of the body whose value is text a model reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeText {
    /// Index in [`BlockIndex::blocks`] of the block that holds it.
    pub block: usize,
    /// Index in a tool result's `output` array.
    pub part: Option<usize>,
    /// The raw JSON string in the original bytes, with its quotes.
    pub span: Range<usize>,
    /// Whether the protocol allows its value to change.
    pub editable: bool,
}

/// The blocks of one body, in source order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockIndex {
    pub blocks: Vec<NativeBlock>,
    /// The readable strings, in source order.
    pub texts: Vec<NativeText>,
    /// The number of `input` items, which is the turn an answer to them takes.
    pub items: u32,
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
        Some("input_text" | "output_text") => Kind::Text,
        Some("function_call" | "custom_tool_call") => Kind::ToolUse,
        Some("function_call_output" | "custom_tool_call_output") => Kind::ToolResult,
        Some("input_image") => Kind::Image,
        Some("input_file") => Kind::File,
        Some("reasoning" | "compaction") => Kind::Signed,
        _ => Kind::Opaque,
    }
}

/// The fields of an object, or `None` if it is not one or repeats a key: what
/// the envelope did not inspect must not be read two ways.
fn strict(json: &str) -> Option<Object<'_>> {
    struct Unique<'a>(std::marker::PhantomData<&'a ()>);
    impl<'de: 'a, 'a> Visitor<'de> for Unique<'a> {
        type Value = Object<'a>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut fields = BTreeMap::new();
            while let Some((key, value)) = map.next_entry::<String, &'de RawValue>()? {
                if fields.insert(key, value).is_some() {
                    return Err(M::Error::custom("duplicate key"));
                }
            }
            Ok(fields)
        }
    }
    let mut reader = serde_json::Deserializer::from_str(json);
    reader
        .deserialize_map(Unique(std::marker::PhantomData))
        .ok()
}

fn only(fields: &Object<'_>, keys: &[&str]) -> bool {
    fields.keys().all(|key| keys.contains(&key.as_str()))
}

fn is_string(value: &RawValue) -> bool {
    value.get().starts_with('"')
}

/// Whether a text part has nothing beside its text. Annotations and unknown
/// fields may refer to the exact text.
fn is_plain(part: &Object<'_>) -> bool {
    let empty = part
        .get("annotations")
        .is_none_or(|list| matches!(list.get(), "[]" | "null"));
    empty && only(part, &["type", "text", "annotations"])
}

/// The strings of a tool result, and whether all of it is a known shape. An
/// `id` may name what the provider holds, so a result with one is not clear.
fn result_texts(raw: &[u8]) -> (Vec<(Option<usize>, &RawValue)>, bool) {
    let Some(fields) = std::str::from_utf8(raw).ok().and_then(strict) else {
        return (Vec::new(), false);
    };
    let mut clear = only(&fields, &["type", "call_id", "output", "status"]);
    let Some(&output) = fields.get("output") else {
        return (Vec::new(), clear);
    };
    if is_string(output) {
        return (vec![(None, output)], clear);
    }
    let parts: Vec<&RawValue> = serde_json::from_str(output.get()).unwrap_or_default();
    let mut texts = Vec::new();
    for (number, part) in parts.into_iter().enumerate() {
        let Some(part) = strict(part.get()) else {
            clear = false;
            continue;
        };
        match kind_of(string(&part, "type").as_deref()) {
            Kind::Text if is_plain(&part) => {
                match part.get("text").filter(|text| is_string(text)) {
                    Some(&text) => texts.push((Some(number), text)),
                    None => clear = false,
                }
            }
            Kind::Image | Kind::File => {}
            _ => clear = false,
        }
    }
    (texts, clear)
}

/// Where `value`, borrowed from `bytes`, lies in it.
fn span(bytes: &[u8], value: &RawValue) -> Range<usize> {
    let start = value.get().as_ptr() as usize - bytes.as_ptr() as usize;
    start..start + value.get().len()
}

/// The role of a block. An item that is not a message names none.
fn role_of(path: BlockPath, role: Option<Role>, kind: Kind) -> Option<Role> {
    match kind {
        Kind::ToolUse | Kind::Signed => Some(Role::Assistant),
        Kind::ToolResult => Some(Role::Tool),
        // A bare `input` string is the user's.
        _ if path.field == Field::Input && path.item.is_none() => Some(Role::User),
        _ => role,
    }
}

/// Indexes a request. A body of another protocol cannot be converted: it is
/// refused here, before anything is sent.
pub fn index(envelope: &NativeEnvelope, trace: &TraceId) -> Result<BlockIndex, RunError> {
    if envelope.protocol() != Protocol::OpenaiResponses {
        return Err(incompatible(trace, "protocol", "no_conversion"));
    }
    let bytes = envelope.bytes();
    let items: Vec<&RawValue> = object(bytes)
        .get("input")
        .and_then(|list| serde_json::from_str(list.get()).ok())
        .unwrap_or_default();
    // An item with an ID may be matched to what the provider holds.
    let named: Vec<bool> = items
        .iter()
        .map(|item| object(item.get().as_bytes()).contains_key("id"))
        .collect();
    let is_named = |path: BlockPath| {
        let item = path.item.filter(|_| path.field == Field::Input);
        item.is_some_and(|item| named.get(item) == Some(&true))
    };
    let mut blocks = Vec::new();
    let mut texts = Vec::new();
    for (number, block) in envelope.view().blocks.iter().enumerate() {
        let (Some(at), Some(raw)) = (envelope.block_span(number), envelope.block_bytes(number))
        else {
            continue;
        };
        let mut found = NativeBlock {
            block: number,
            nested: None,
            path: block.path,
            role: role_of(block.path, block.role, Kind::Text),
            kind: Kind::Text,
            span: at,
            input: None,
            native_id: None,
            reported: None,
            protected: is_named(block.path),
        };
        // A bare string is a text block with nothing else in it.
        if raw.first() == Some(&b'"') && block.kind == BlockKind::Text {
            texts.push(NativeText {
                block: blocks.len(),
                part: None,
                span: found.span.clone(),
                editable: !found.protected,
            });
            blocks.push(found);
            continue;
        }
        let fields = object(raw);
        found.kind = kind_of(string(&fields, "type").as_deref());
        found.role = role_of(block.path, block.role, found.kind);
        let plain = !found.protected && is_plain(&fields);
        found.protected = found.kind != Kind::Text || !plain;
        let id = || string(&fields, "call_id").and_then(|id| NativeActionId::new(id).ok());
        let mut media = Vec::new();
        match found.kind {
            Kind::ToolUse => {
                found.native_id = id();
                let input = fields.get("arguments").or_else(|| fields.get("input"));
                found.input = input.map(|input| {
                    let inner = span(raw, input);
                    found.span.start + inner.start..found.span.start + inner.end
                });
            }
            Kind::ToolResult => {
                found.native_id = id();
                found.reported = Some(Reported::Success);
                let output = fields.get("output");
                let parts: Vec<&RawValue> = output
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
        let (strings, clear) = match found.kind {
            Kind::Text => {
                let text = fields.get("text").filter(|text| is_string(text));
                (text.map(|&t| (None, t)).into_iter().collect(), plain)
            }
            Kind::ToolResult => result_texts(raw),
            _ => (Vec::new(), false),
        };
        for (part, value) in strings {
            let inner = span(raw, value);
            texts.push(NativeText {
                block: blocks.len(),
                part,
                span: found.span.start + inner.start..found.span.start + inner.end,
                editable: clear,
            });
        }
        blocks.push(found);
        blocks.append(&mut media);
    }
    // Encrypted reasoning was made from everything before it and belongs with
    // the rest of its turn, so none of that is edited.
    // <https://developers.openai.com/api/docs/guides/reasoning>
    if let Some(last) = blocks.iter().rposition(|b| b.kind == Kind::Signed) {
        let rest = blocks[last..].iter();
        let turn = rest.take_while(|b| b.role == Some(Role::Assistant)).count();
        let kept = |at: usize, block: &NativeBlock| {
            at < last + turn || block.path.field == Field::Instructions
        };
        for text in &mut texts {
            text.editable &= !kept(text.block, &blocks[text.block]);
        }
        for (at, block) in blocks.iter_mut().enumerate() {
            block.protected |= kept(at, block);
        }
    }
    Ok(BlockIndex {
        blocks,
        texts,
        items: u32::try_from(items.len().max(1)).unwrap_or(u32::MAX),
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
        let mut kept = Vec::new();
        for (number, block) in self.blocks.iter().enumerate() {
            if !block.protected {
                continue;
            }
            let first = self.texts.partition_point(|t| t.block < number);
            let mut at = block.span.start;
            let own = self.texts[first..].iter();
            for text in own.take_while(|t| t.block == number) {
                if text.editable {
                    kept.push(at..text.span.start + 1);
                    at = text.span.end - 1;
                }
            }
            kept.push(at..block.span.end);
        }
        kept.into_iter()
    }

    /// Allows a change of `range` only if it lies inside one unprotected text
    /// block or inside the quotes of one editable string.
    pub fn check_transform(&self, range: &Range<usize>, trace: &TraceId) -> Result<(), RunError> {
        let inside = self
            .blocks
            .iter()
            .any(|b| !b.protected && b.span.start <= range.start && range.end <= b.span.end)
            || self
                .texts
                .iter()
                .any(|t| t.editable && t.span.start < range.start && range.end < t.span.end);
        if inside && range.start <= range.end {
            Ok(())
        } else {
            Err(incompatible(trace, "body", "protected_content"))
        }
    }
}
