//! The blocks of one body, the two coordinate systems of their text and the
//! intervals a later step may edit.
//!
//! [`RawSpan`] counts bytes of the native JSON, escapes included. [`TextSpan`]
//! counts UTF-8 bytes of one block's decoded text. Never use one for the other;
//! [`Text::raw_span`] is the only way across.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    ops::Range,
    sync::Arc,
};

use serde_json::{Value, value::RawValue};
use zipthink_core::{
    Field, NativeEnvelope, Protocol, Role, RunError, RunId, TraceId, Trust, policy::Alias,
};
use zipthink_providers::anthropic::blocks::{self, BlockIndex, Kind, NativeText};

use crate::protect::{Protected, Reason, protect};

/// A half-open byte range of the native body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RawSpan {
    pub start: usize,
    pub end: usize,
}

impl RawSpan {
    pub fn range(self) -> Range<usize> {
        self.start..self.end
    }
}

impl From<Range<usize>> for RawSpan {
    fn from(range: Range<usize>) -> Self {
        Self {
            start: range.start,
            end: range.end,
        }
    }
}

/// A half-open UTF-8 byte range of one block's decoded text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextSpan {
    pub start: usize,
    pub end: usize,
}

impl TextSpan {
    pub fn range(self) -> Range<usize> {
        self.start..self.end
    }
}

/// Line numbers of decoded text, 1-based and inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineRange {
    pub first: usize,
    pub last: usize,
}

#[derive(Debug, Clone, Copy)]
struct Escape {
    text: usize,
    text_len: usize,
    raw: usize,
    raw_len: usize,
}

/// The decoded value of one JSON string and its way back to the raw bytes.
/// CR and LF are kept as they are. `Debug` shows no content.
#[derive(Clone)]
pub struct Text {
    decoded: String,
    /// Between the quotes.
    raw: RawSpan,
    escapes: Vec<Escape>,
    line_starts: Vec<usize>,
}

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Text(<{} bytes redacted>)", self.decoded.len())
    }
}

impl Text {
    /// `span` is a raw JSON string with its quotes. `None` if this decoder and
    /// the JSON parser could disagree about it.
    fn decode(body: &[u8], span: Range<usize>) -> Option<Self> {
        let json = std::str::from_utf8(body.get(span.clone())?).ok()?;
        let inner = json.strip_prefix('"')?.strip_suffix('"')?;
        let raw = RawSpan::from(span.start + 1..span.end - 1);
        let mut decoded = String::with_capacity(inner.len());
        let mut escapes = Vec::new();
        let mut at = 0;
        while at < inner.len() {
            let Some(next) = inner[at..].find('\\') else {
                decoded.push_str(&inner[at..]);
                break;
            };
            decoded.push_str(&inner[at..at + next]);
            at += next;
            let (value, raw_len) = escape(&inner[at..])?;
            escapes.push(Escape {
                text: decoded.len(),
                text_len: value.len_utf8(),
                raw: raw.start + at,
                raw_len,
            });
            decoded.push(value);
            at += raw_len;
        }
        if serde_json::from_str::<String>(json).ok()? != decoded {
            return None;
        }
        let breaks = decoded.match_indices('\n').map(|(at, _)| at + 1);
        let line_starts = std::iter::once(0)
            .chain(breaks.filter(|&start| start < decoded.len()))
            .collect();
        Some(Self {
            decoded,
            raw,
            escapes,
            line_starts,
        })
    }

    /// The decoded text. Never log it.
    pub fn content(&self) -> &str {
        &self.decoded
    }

    /// Where each line starts in the decoded text.
    pub fn line_starts(&self) -> &[usize] {
        &self.line_starts
    }

    /// The lines `span` touches.
    pub fn lines(&self, span: TextSpan) -> LineRange {
        let line = |at| self.line_starts.partition_point(|&start| start <= at);
        LineRange {
            first: line(span.start),
            last: line(span.end.saturating_sub(1).max(span.start)),
        }
    }

    /// The raw bytes of a decoded interval. An escape stands for one character,
    /// so bounds on character boundaries never split one.
    pub fn raw_span(&self, span: TextSpan) -> Option<RawSpan> {
        let at = |offset: usize| {
            if !self.decoded.is_char_boundary(offset) {
                return None;
            }
            let before = self.escapes.partition_point(|e| e.text <= offset);
            Some(match before.checked_sub(1).map(|i| self.escapes[i]) {
                None => self.raw.start + offset,
                Some(e) if e.text == offset => e.raw,
                Some(e) => e.raw + e.raw_len + (offset - e.text - e.text_len),
            })
        };
        (span.start <= span.end).then_some(())?;
        Some(RawSpan {
            start: at(span.start)?,
            end: at(span.end)?,
        })
    }
}

/// The character of the escape at the start of `raw` and its raw length.
fn escape(raw: &str) -> Option<(char, usize)> {
    let hex = |at: usize| u32::from_str_radix(raw.get(at..at + 4)?, 16).ok();
    let simple = match raw.as_bytes().get(1)? {
        b'"' => '"',
        b'\\' => '\\',
        b'/' => '/',
        b'b' => '\u{8}',
        b'f' => '\u{c}',
        b'n' => '\n',
        b'r' => '\r',
        b't' => '\t',
        b'u' => {
            let first = hex(2)?;
            if !(0xD800..0xDC00).contains(&first) {
                return Some((char::from_u32(first)?, 6));
            }
            let second = hex(8).filter(|low| (0xDC00..0xE000).contains(low))?;
            if raw.get(6..8)? != "\\u" {
                return None;
            }
            let value = 0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00);
            return Some((char::from_u32(value)?, 12));
        }
        _ => return None,
    };
    Some((simple, 2))
}

/// What a block is to the conversation. It is decided by where the block
/// stands, never by what it says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Source {
    /// System and developer text.
    Instructions,
    /// Text of the request the model is answering now.
    CurrentRequest,
    /// Text of an earlier user turn.
    UserHistory,
    Assistant,
    ToolCall,
    ToolOutput,
    /// A document, also when a user message wraps it.
    Attachment,
    Signed,
    Media,
    /// Anything this version does not know.
    Opaque,
}

/// Which user text the caller lets change. Protected spans still hold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UserEdits {
    #[default]
    None,
    /// Turns before the current request.
    Earlier,
    /// Also the current request.
    All,
}

/// What the caller's policy lets change. It never comes from a request body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditPolicy {
    pub user: UserEdits,
    pub assistant: bool,
    pub tool_output: bool,
    pub attachments: bool,
}

impl Default for EditPolicy {
    /// Tool output and attachments only; all conversation text stays exact.
    fn default() -> Self {
        Self {
            user: UserEdits::None,
            assistant: false,
            tool_output: true,
            attachments: true,
        }
    }
}

/// What the server decided about this request before looking at its content.
#[derive(Debug, Clone, Default)]
pub struct Grant {
    /// Where the content may be sent.
    pub destinations: BTreeSet<Alias>,
    /// The trust of tool output. Everything else is always untrusted.
    pub tool_trust: Trust,
    pub edits: EditPolicy,
}

/// The position of a block in the native body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativePath {
    pub field: Field,
    /// Index in `messages` or in the `system` array.
    pub item: Option<usize>,
    /// Index in a message's `content` array.
    pub part: Option<usize>,
    /// Index in a tool result's `content` array.
    pub nested: Option<usize>,
}

impl fmt::Display for NativePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.field {
            Field::System => "system",
            Field::Messages => "messages",
            _ => "content",
        })?;
        for (name, index) in [("", self.item), ("p", self.part), ("n", self.nested)] {
            if let Some(index) = index {
                write!(f, ".{name}{index}")?;
            }
        }
        Ok(())
    }
}

/// A run and a location: equal text in two places has two IDs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockId(String);

impl BlockId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where something stands relative to the prompt cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchors {
    /// The number of cache breakpoints before it, in the provider's order
    /// (tools, system, messages). Do not join content of different segments.
    pub segment: u32,
    /// A breakpoint follows or ends it, so changing it breaks a cached prefix.
    pub cached: bool,
}

#[derive(Debug, Clone)]
pub struct Block {
    pub id: BlockId,
    pub native_path: NativePath,
    /// Position in the provider's order.
    pub order: usize,
    pub role: Option<Role>,
    pub source: Source,
    pub trust: Trust,
    pub destinations: Arc<BTreeSet<Alias>>,
    /// The block's raw JSON value.
    pub byte_range: RawSpan,
    /// Lines of the decoded text.
    pub lines: Option<LineRange>,
    /// The decoded text, if the block has readable text.
    pub text: Option<Text>,
    /// Why the whole block is exact.
    pub exact: Option<Reason>,
    /// Ordered, disjoint spans of the text that must not change.
    pub protected: Vec<Protected>,
    pub anchors: Anchors,
}

impl Block {
    /// The first protected span an edit of `span` would change.
    pub(crate) fn touched(&self, span: TextSpan) -> Option<&Protected> {
        let next = self.protected.partition_point(|p| p.span.end <= span.start);
        // An insertion at an edge changes nothing inside.
        self.protected.get(next).filter(|p| p.span.start < span.end)
    }

    /// The complement of the protected spans.
    fn free(&self) -> Vec<TextSpan> {
        let (Some(text), None) = (&self.text, self.exact) else {
            return Vec::new();
        };
        let end = text.content().len();
        let mut free = Vec::new();
        let mut at = 0;
        for kept in &self.protected {
            free.push(TextSpan {
                start: at,
                end: kept.span.start,
            });
            at = kept.span.end;
        }
        free.push(TextSpan { start: at, end });
        free.retain(|span| span.start < span.end);
        free
    }
}

/// A piece of the body. The intervals of a body cover each byte exactly once.
#[derive(Debug, Clone)]
pub struct Interval {
    /// The block holding it; `None` for the JSON around blocks.
    pub block: Option<BlockId>,
    pub raw: RawSpan,
    /// Set exactly when the interval is eligible for editing.
    pub text: Option<TextSpan>,
    /// Lines of the decoded text, when eligible.
    pub lines: Option<LineRange>,
    pub role: Option<Role>,
    pub source: Option<Source>,
    pub trust: Trust,
    pub destinations: Arc<BTreeSet<Alias>>,
    pub anchors: Anchors,
}

impl Interval {
    pub fn eligible(&self) -> bool {
        self.text.is_some()
    }
}

/// One indexed request. The body stays as it was. `Debug` shows no content.
#[derive(Debug, Clone)]
pub struct Context {
    body: NativeEnvelope,
    index: BlockIndex,
    trace: TraceId,
    blocks: Vec<Block>,
    destinations: Arc<BTreeSet<Alias>>,
    cached: bool,
}

impl Context {
    /// Indexes and classifies a `/v1/messages` request. An error means the
    /// caller sends the body unchanged. An envelope that was not parsed has no
    /// blocks, so nothing in it is eligible.
    pub fn index(
        body: &NativeEnvelope,
        run: &RunId,
        trace: &TraceId,
        grant: &Grant,
    ) -> Result<Self, RunError> {
        let index = blocks::index(body, trace)?;
        let current = current_request(&index);
        let mut cache = Cache::read(body.bytes());
        let destinations = Arc::new(grant.destinations.clone());
        let mut found: Vec<Block> = Vec::new();
        for (number, native) in index.blocks.iter().enumerate() {
            // Media inside a tool result is visited with its result.
            if native.nested.is_some() {
                continue;
            }
            let first = index.texts.partition_point(|t| t.block < number);
            let end = index.texts.partition_point(|t| t.block <= number);
            let texts: &[NativeText] = &index.texts[first..end];
            let raw = &body.bytes()[native.span.clone()];
            let parts = parts(native.kind, raw);
            // (nested index, raw value, kind, string)
            let mut pieces = Vec::new();
            if native.kind == Kind::ToolResult && !texts.is_empty() {
                if parts.is_empty() {
                    pieces.push((None, texts[0].span.clone(), Kind::Text, texts.first()));
                }
                for (nested, (span, kind)) in parts.iter().enumerate() {
                    let span = native.span.start + span.start..native.span.start + span.end;
                    let text = texts.iter().find(|t| t.part == Some(nested));
                    pieces.push((Some(nested), span, *kind, text));
                }
            } else {
                let text = texts.first();
                pieces.push((None, native.span.clone(), native.kind, text));
            }
            for (nested, span, kind, text) in pieces {
                let path = NativePath {
                    field: native.path.field,
                    item: native.path.item,
                    part: native.path.part,
                    nested,
                };
                let source = source(native.kind, kind, native.role, path, current);
                let decoded = text.and_then(|t| Text::decode(body.bytes(), t.span.clone()));
                let exact = match (source, text, &decoded) {
                    (Source::Instructions, ..) => Some(Reason::Instructions),
                    (Source::ToolCall, ..) => Some(Reason::ToolCall),
                    (Source::Signed, ..) => Some(Reason::Signed),
                    (Source::Media, ..) => Some(Reason::Media),
                    (Source::Opaque, ..) | (_, None, _) => Some(Reason::Opaque),
                    (_, Some(t), _) if !t.editable => Some(Reason::NativeProtected),
                    (_, _, None) => Some(Reason::Undecodable),
                    (Source::CurrentRequest, ..) if grant.edits.user != UserEdits::All => {
                        Some(Reason::CurrentRequest)
                    }
                    (Source::UserHistory, ..) if grant.edits.user == UserEdits::None => {
                        Some(Reason::UserText)
                    }
                    (Source::Assistant, ..) if !grant.edits.assistant => Some(Reason::Policy),
                    (Source::ToolOutput, ..) if !grant.edits.tool_output => Some(Reason::Policy),
                    (Source::Attachment, ..) if !grant.edits.attachments => Some(Reason::Policy),
                    _ => None,
                };
                let all = decoded.as_ref().map(|t| TextSpan {
                    start: 0,
                    end: t.content().len(),
                });
                let protected = match (&decoded, exact) {
                    (Some(_), Some(reason)) => all
                        .map(|span| Protected {
                            span,
                            reasons: BTreeSet::from([reason]),
                        })
                        .into_iter()
                        .collect(),
                    (Some(text), None) => protect(text.content()),
                    (None, _) => Vec::new(),
                };
                let lines = decoded.as_ref().zip(all).map(|(t, span)| t.lines(span));
                found.push(Block {
                    id: BlockId(format!("{run}/{path}")),
                    native_path: path,
                    order: found.len(),
                    role: native.role,
                    source,
                    trust: match source {
                        Source::ToolOutput => grant.tool_trust,
                        _ => Trust::Untrusted,
                    },
                    destinations: destinations.clone(),
                    byte_range: span.clone().into(),
                    lines,
                    text: decoded,
                    exact,
                    protected,
                    anchors: cache.next(&body.bytes()[span]),
                });
            }
            if native.kind == Kind::ToolResult && !texts.is_empty() {
                cache.pass(raw);
            }
        }
        let cached = cache.finish(&mut found);
        Ok(Self {
            body: body.clone(),
            index,
            trace: trace.clone(),
            blocks: found,
            destinations,
            cached,
        })
    }

    /// The blocks in the provider's order.
    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    pub fn block(&self, id: &BlockId) -> Option<&Block> {
        self.blocks.iter().find(|b| &b.id == id)
    }

    pub fn protocol(&self) -> Protocol {
        self.envelope().protocol()
    }

    pub(crate) fn envelope(&self) -> &NativeEnvelope {
        &self.body
    }

    /// The native bytes. Never log them.
    pub fn bytes(&self) -> &[u8] {
        self.body.bytes()
    }

    /// Where an edit of `span` of a block's decoded text goes in the raw bytes,
    /// or why it may not be made. The replacement must be escaped JSON.
    pub fn check_edit(&self, id: &BlockId, span: TextSpan) -> Result<RawSpan, Reason> {
        let block = self.block(id).ok_or(Reason::Opaque)?;
        if let Some(reason) = block.exact {
            return Err(reason);
        }
        let text = block.text.as_ref().ok_or(Reason::Opaque)?;
        if let Some(kept) = block.touched(span) {
            return Err(*kept.reasons.first().unwrap_or(&Reason::Opaque));
        }
        let raw = text.raw_span(span).ok_or(Reason::Undecodable)?;
        self.index
            .check_transform(&raw.range(), &self.trace)
            .map_err(|_| Reason::NativeProtected)?;
        Ok(raw)
    }

    /// The eligible intervals, in byte order.
    pub fn eligible(&self) -> Vec<Interval> {
        let mut found = Vec::new();
        for block in &self.blocks {
            for span in block.free() {
                // A free span is inside an editable string, so this is what
                // `check_edit` answers, without its searches.
                let Some(text) = &block.text else {
                    continue;
                };
                let Some(raw) = text.raw_span(span) else {
                    continue;
                };
                debug_assert_eq!(self.check_edit(&block.id, span), Ok(raw));
                let lines = Some(text.lines(span));
                found.push(self.interval(Some(block), raw, Some(span), lines));
            }
        }
        found.sort_by_key(|i| i.raw);
        found
    }

    /// The whole body in byte order: eligible intervals and the exact bytes
    /// between them.
    pub fn intervals(&self) -> Vec<Interval> {
        let mut held: Vec<&Block> = self.blocks.iter().collect();
        held.sort_by_key(|b| b.byte_range);
        let mut eligible = self.eligible().into_iter().peekable();
        let edges: BTreeSet<usize> = held
            .iter()
            .flat_map(|b| [b.byte_range.start, b.byte_range.end])
            .chain([self.bytes().len()])
            .collect();
        let mut found = Vec::new();
        let mut at = 0;
        let exact = |from: usize, to: usize, found: &mut Vec<Interval>| {
            let mut at = from;
            for &edge in edges
                .range(from + 1..)
                .take_while(|&&e| e < to)
                .chain([&to])
            {
                let next = held.partition_point(|b| b.byte_range.start <= at);
                let block = next
                    .checked_sub(1)
                    .map(|i| held[i])
                    .filter(|b| at < b.byte_range.end);
                found.push(self.interval(block, (at..edge).into(), None, None));
                at = edge;
            }
        };
        for interval in eligible.by_ref() {
            if at < interval.raw.start {
                exact(at, interval.raw.start, &mut found);
            }
            at = interval.raw.end;
            found.push(interval);
        }
        if at < self.bytes().len() {
            exact(at, self.bytes().len(), &mut found);
        }
        found
    }

    fn interval(
        &self,
        block: Option<&Block>,
        raw: RawSpan,
        text: Option<TextSpan>,
        lines: Option<LineRange>,
    ) -> Interval {
        Interval {
            block: block.map(|b| b.id.clone()),
            raw,
            text,
            lines,
            role: block.and_then(|b| b.role),
            source: block.map(|b| b.source),
            trust: block.map_or(Trust::Untrusted, |b| b.trust),
            destinations: self.destinations.clone(),
            anchors: block.map_or(
                Anchors {
                    segment: 0,
                    cached: self.cached,
                },
                |b| b.anchors,
            ),
        }
    }
}

/// The first message of the request being answered: the last user turn that
/// says something besides tool results, with the user turns just before it.
fn current_request(index: &BlockIndex) -> Option<usize> {
    let mut roles = BTreeMap::new();
    let mut last = None;
    for block in &index.blocks {
        if let (Field::Messages, Some(item)) = (block.path.field, block.path.item) {
            roles.insert(item, block.role);
            // Media inside a tool result is not something the user said.
            let said = block.kind != Kind::ToolResult && block.nested.is_none();
            if block.role == Some(Role::User) && said {
                last = last.max(Some(item));
            }
        }
    }
    let mut first = last?;
    while first > 0 && roles.get(&(first - 1)) == Some(&Some(Role::User)) {
        first -= 1;
    }
    Some(first)
}

fn source(
    outer: Kind,
    kind: Kind,
    role: Option<Role>,
    path: NativePath,
    current: Option<usize>,
) -> Source {
    let instructions =
        path.field == Field::System || matches!(role, Some(Role::System | Role::Developer));
    match (outer, kind) {
        _ if instructions => Source::Instructions,
        (Kind::ToolUse, _) => Source::ToolCall,
        (Kind::Signed, _) => Source::Signed,
        (_, Kind::File) => Source::Attachment,
        (_, Kind::Image) => Source::Media,
        (Kind::ToolResult, Kind::Text | Kind::ToolResult) if role == Some(Role::User) => {
            Source::ToolOutput
        }
        (Kind::Text, _) => match role {
            Some(Role::User) if path.item >= current => Source::CurrentRequest,
            Some(Role::User) => Source::UserHistory,
            Some(Role::Assistant) => Source::Assistant,
            _ => Source::Opaque,
        },
        _ => Source::Opaque,
    }
}

/// The parts of a tool result's array content, relative to its raw value.
fn parts(kind: Kind, raw: &[u8]) -> Vec<(Range<usize>, Kind)> {
    if kind != Kind::ToolResult {
        return Vec::new();
    }
    let fields: BTreeMap<String, &RawValue> = serde_json::from_slice(raw).unwrap_or_default();
    let parts: Vec<&RawValue> = fields
        .get("content")
        .and_then(|c| serde_json::from_str(c.get()).ok())
        .unwrap_or_default();
    parts
        .into_iter()
        .map(|part| {
            let start = part.get().as_ptr() as usize - raw.as_ptr() as usize;
            let value: Value = serde_json::from_str(part.get()).unwrap_or_default();
            let kind = match value.get("type").and_then(Value::as_str) {
                Some("text") => Kind::Text,
                Some("image") => Kind::Image,
                Some("document") => Kind::File,
                _ => Kind::Opaque,
            };
            (start..start + part.get().len(), kind)
        })
        .collect()
}

fn marked(value: &Value) -> bool {
    value.get("cache_control").is_some_and(|c| !c.is_null())
}

fn breakpoints(value: &Value) -> u32 {
    let own = u32::from(marked(value));
    own + match value {
        Value::Array(items) => items.iter().map(breakpoints).sum(),
        Value::Object(fields) => fields.values().map(breakpoints).sum(),
        _ => 0,
    }
}

/// Counts cache breakpoints as blocks are visited in the provider's order.
struct Cache {
    before: u32,
    /// Breakpoints this walk knows the place of.
    known: u32,
    /// All of them, wherever they are.
    total: u32,
    /// A top-level `cache_control` caches up to the last block.
    automatic: bool,
}

impl Cache {
    fn read(body: &[u8]) -> Self {
        let value: Value = serde_json::from_slice(body).unwrap_or_default();
        let tools = value.get("tools").and_then(Value::as_array);
        let tools = tools.map_or(0, |t| t.iter().filter(|t| marked(t)).count());
        let tools = u32::try_from(tools).unwrap_or(u32::MAX);
        let automatic = marked(&value);
        Self {
            before: tools,
            known: tools + u32::from(automatic),
            total: breakpoints(&value),
            automatic,
        }
    }

    fn next(&mut self, block: &[u8]) -> Anchors {
        let anchors = Anchors {
            segment: self.before,
            cached: false,
        };
        self.pass(block);
        anchors
    }

    /// The breakpoint of this object itself, if it has one.
    fn pass(&mut self, object: &[u8]) {
        if serde_json::from_slice::<Value>(object).is_ok_and(|v| marked(&v)) {
            self.before += 1;
            self.known += 1;
        }
    }

    /// Marks what a breakpoint covers. One in a place this walk does not know
    /// covers everything and keeps every block apart.
    fn finish(self, blocks: &mut [Block]) -> bool {
        let unknown = self.total > self.known;
        for (order, block) in blocks.iter_mut().enumerate() {
            if unknown {
                block.anchors = Anchors {
                    segment: u32::try_from(order).unwrap_or(u32::MAX),
                    cached: true,
                };
            } else {
                block.anchors.cached = self.automatic || block.anchors.segment < self.before;
            }
        }
        self.total > 0
    }
}
