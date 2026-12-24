//! A side parser for a streamed `/v1/messages` answer. It reads a copy of the
//! bytes and never writes any.
//! <https://platform.claude.com/docs/en/build-with-claude/streaming>

use serde_json::{Map, Value};
use zipthink_core::NativeActionId;

use super::messages::Stop;

/// Longest line, and most data in one event, that are read.
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_EVENT_BYTES: usize = 8 * 1024 * 1024;
/// Most tool calls of one answer that are followed.
const MAX_CALLS: usize = 1024;

/// A tool call seen in a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamCall {
    index: u64,
    /// `None` if the ID cannot be kept as metadata.
    pub id: Option<NativeActionId>,
    /// Its block ended. Until then the call is provisional.
    pub complete: bool,
}

/// One server-sent event, without its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Its usage is a partial count.
    MessageStart {
        usage: Option<Vec<u8>>,
    },
    /// `useful` is set when the event carries part of the answer.
    BlockStart {
        index: u64,
        useful: bool,
    },
    BlockDelta {
        index: u64,
        useful: bool,
    },
    BlockStop {
        index: u64,
    },
    /// Its usage is cumulative: it replaces earlier counts.
    MessageDelta {
        usage: Option<Vec<u8>>,
    },
    /// The terminal event of a successful stream.
    MessageStop,
    Ping,
    /// The provider's in-stream error. Nothing after it is read.
    Error,
    Unknown,
}

impl Event {
    /// Whether this is content, as opposed to framing or a keep-alive.
    pub fn is_useful(&self) -> bool {
        matches!(
            self,
            Self::BlockStart { useful: true, .. } | Self::BlockDelta { useful: true, .. }
        )
    }
}

/// Reads a stream a chunk at a time. After a framing limit or a malformed
/// event it reports nothing more and the stream is never complete.
pub struct Observer {
    line: Vec<u8>,
    /// The last line ended in CR, so a LF right after it belongs to it.
    skip_lf: bool,
    name: Vec<u8>,
    data: Vec<u8>,
    has_data: bool,
    stopped: bool,
    errored: bool,
    failed: bool,
    stop: Stop,
    calls: Vec<StreamCall>,
    assembly: Option<Assembly>,
}

impl Observer {
    /// With `assemble`, the answer is also put together as one message object
    /// of at most that many bytes.
    pub fn new(assemble: Option<usize>) -> Self {
        Self {
            line: Vec::new(),
            skip_lf: false,
            name: Vec::new(),
            data: Vec::new(),
            has_data: false,
            stopped: false,
            errored: false,
            failed: false,
            stop: Stop::Unknown,
            calls: Vec::new(),
            assembly: assemble.map(Assembly::new),
        }
    }

    /// The events that `bytes` complete. It may split anything, anywhere.
    pub fn observe_chunk(&mut self, bytes: &[u8]) -> Vec<Event> {
        let mut events = Vec::new();
        let mut rest = bytes;
        while !rest.is_empty() && !(self.stopped || self.errored || self.failed) {
            if std::mem::take(&mut self.skip_lf) && rest[0] == b'\n' {
                rest = &rest[1..];
                continue;
            }
            let end = rest.iter().position(|&b| b == b'\n' || b == b'\r');
            let part = &rest[..end.unwrap_or(rest.len())];
            if self.line.len() + part.len() > MAX_LINE_BYTES {
                self.fail();
                break;
            }
            self.line.extend_from_slice(part);
            let Some(end) = end else { break };
            self.skip_lf = rest[end] == b'\r';
            rest = &rest[end + 1..];
            self.end_line(&mut events);
        }
        events
    }

    /// The terminal event arrived, with no error and nothing unreadable.
    pub fn is_complete(&self) -> bool {
        self.stopped && !self.failed
    }

    pub fn has_error(&self) -> bool {
        self.errored
    }

    /// Some of the stream could not be read, so its counts are unknown.
    pub fn has_failed(&self) -> bool {
        self.failed
    }

    pub fn stop(&self) -> Stop {
        self.stop
    }

    /// The tool calls seen so far, also in a stream that then failed.
    pub fn tool_calls(&self) -> &[StreamCall] {
        &self.calls
    }

    /// The whole answer as a message object, if it was asked for, the stream
    /// is complete, every block ended and it fits.
    pub fn into_message(self) -> Option<Vec<u8>> {
        let complete = self.is_complete();
        self.assembly.filter(|_| complete)?.finish()
    }

    fn fail(&mut self) {
        self.failed = true;
        (self.line, self.data, self.assembly) = (Vec::new(), Vec::new(), None);
    }

    fn end_line(&mut self, events: &mut Vec<Event>) {
        let line = std::mem::take(&mut self.line);
        if line.is_empty() {
            if std::mem::take(&mut self.has_data) {
                match self.dispatch() {
                    Some(event) => events.push(event),
                    None => self.fail(),
                }
            }
            self.name.clear();
            self.data.clear();
            return;
        }
        let colon = line.iter().position(|&b| b == b':');
        let (field, value) = match colon {
            Some(at) => (&line[..at], &line[at + 1..]),
            None => (&line[..], &[][..]),
        };
        let value = value.strip_prefix(b" ").unwrap_or(value);
        match field {
            b"event" => self.name = value.to_vec(),
            b"data" => {
                if self.data.len() + value.len() >= MAX_EVENT_BYTES {
                    return self.fail();
                }
                if self.has_data {
                    self.data.push(b'\n');
                }
                self.has_data = true;
                self.data.extend_from_slice(value);
            }
            // A comment, or a field that changes nothing here.
            _ => {}
        }
    }

    /// `None` if a known event cannot be read.
    fn dispatch(&mut self) -> Option<Event> {
        const KNOWN: [&[u8]; 8] = [
            b"message_start",
            b"content_block_start",
            b"content_block_delta",
            b"content_block_stop",
            b"message_delta",
            b"message_stop",
            b"ping",
            b"error",
        ];
        // An unknown event is opaque: its data need not be anything.
        if !self.name.is_empty() && !KNOWN.contains(&self.name.as_slice()) {
            return Some(Event::Unknown);
        }
        let parsed = serde_json::from_slice::<Map<String, Value>>(&self.data);
        let kind = match (self.name.as_slice(), &parsed) {
            (b"", Ok(data)) => data
                .get("type")
                .and_then(Value::as_str)?
                .as_bytes()
                .to_vec(),
            (name, _) => name.to_vec(),
        };
        match kind.as_slice() {
            b"ping" => return Some(Event::Ping),
            b"error" => {
                self.errored = true;
                return Some(Event::Error);
            }
            b"message_stop" => {
                self.stopped = true;
                return Some(Event::MessageStop);
            }
            kind if !KNOWN.contains(&kind) => return Some(Event::Unknown),
            _ => {}
        }
        let mut data = parsed.ok()?;
        let usage = |from: &Map<String, Value>| {
            let usage = from.get("usage").filter(|u| u.is_object())?;
            serde_json::to_vec(usage).ok()
        };
        let index = data.get("index").and_then(Value::as_u64);
        let event = match kind.as_slice() {
            b"message_start" => {
                let message = data.get("message")?.as_object()?;
                let usage = usage(message);
                if let Some(assembly) = &mut self.assembly {
                    assembly.start(message.clone(), self.data.len());
                }
                Event::MessageStart { usage }
            }
            b"content_block_start" => {
                let index = index?;
                let Value::Object(block) = data.remove("content_block")? else {
                    return None;
                };
                let useful = match block.get("type").and_then(Value::as_str)? {
                    "text" => has_text(&block, "text"),
                    "thinking" => has_text(&block, "thinking"),
                    _ => true,
                };
                if block.get("type").and_then(Value::as_str) == Some("tool_use")
                    && self.calls.len() < MAX_CALLS
                {
                    let id = block.get("id").and_then(Value::as_str);
                    self.calls.push(StreamCall {
                        index,
                        id: id.and_then(|id| NativeActionId::new(id).ok()),
                        complete: false,
                    });
                }
                if let Some(assembly) = &mut self.assembly {
                    assembly.block(index, block, self.data.len());
                }
                Event::BlockStart { index, useful }
            }
            b"content_block_delta" => {
                let index = index?;
                let delta = data.get("delta")?.as_object()?;
                let useful = ["text", "thinking", "partial_json"]
                    .iter()
                    .any(|key| has_text(delta, key))
                    || delta.contains_key("citation");
                if let Some(assembly) = &mut self.assembly {
                    assembly.delta(index, delta);
                }
                Event::BlockDelta { index, useful }
            }
            b"content_block_stop" => {
                let index = index?;
                if let Some(call) = self.calls.iter_mut().rfind(|call| call.index == index) {
                    call.complete = true;
                }
                if let Some(assembly) = &mut self.assembly {
                    assembly.end(index);
                }
                Event::BlockStop { index }
            }
            _ => {
                let delta = data.get("delta").and_then(Value::as_object);
                if let Some(reason) = delta.and_then(|d| d.get("stop_reason")?.as_str()) {
                    self.stop = Stop::of(Some(reason));
                }
                let usage = usage(&data);
                if let Some(assembly) = &mut self.assembly {
                    assembly.update(&data);
                }
                Event::MessageDelta { usage }
            }
        };
        Some(event)
    }
}

fn has_text(fields: &Map<String, Value>, key: &str) -> bool {
    let text = fields.get(key).and_then(Value::as_str);
    text.is_some_and(|text| !text.is_empty())
}

struct Block {
    fields: Map<String, Value>,
    /// Tool input so far. It is not JSON until the block ends.
    input: String,
    open: bool,
}

/// A message put together from its events. Anything it cannot follow, or past
/// its limit, discards it.
struct Assembly {
    message: Map<String, Value>,
    blocks: Vec<Block>,
    size: usize,
    limit: usize,
    lost: bool,
}

impl Assembly {
    fn new(limit: usize) -> Self {
        Self {
            message: Map::new(),
            blocks: Vec::new(),
            size: 0,
            limit,
            lost: false,
        }
    }

    fn grow(&mut self, bytes: usize) -> bool {
        self.size = self.size.saturating_add(bytes);
        if self.size > self.limit {
            self.discard();
        }
        !self.lost
    }

    fn discard(&mut self) {
        self.lost = true;
        (self.message, self.blocks) = (Map::new(), Vec::new());
    }

    fn start(&mut self, message: Map<String, Value>, bytes: usize) {
        if self.grow(bytes) {
            self.message = message;
        }
    }

    fn block(&mut self, index: u64, fields: Map<String, Value>, bytes: usize) {
        if index != self.blocks.len() as u64 {
            return self.discard();
        }
        if self.grow(bytes) {
            let input = String::new();
            self.blocks.push(Block {
                fields,
                input,
                open: true,
            });
        }
    }

    fn open(&mut self, index: u64) -> Option<&mut Block> {
        let block = self.blocks.get_mut(usize::try_from(index).ok()?)?;
        block.open.then_some(block)
    }

    fn delta(&mut self, index: u64, delta: &Map<String, Value>) {
        let key = match delta.get("type").and_then(Value::as_str) {
            Some("text_delta") => "text",
            Some("thinking_delta") => "thinking",
            Some("signature_delta") => "signature",
            Some("input_json_delta") => "partial_json",
            Some("citations_delta") => "citation",
            _ => return self.discard(),
        };
        let Some(value) = delta.get(key) else {
            return self.discard();
        };
        let length = value
            .as_str()
            .map_or_else(|| value.to_string().len(), str::len);
        if !self.grow(length) {
            return;
        }
        let Some(block) = self.open(index) else {
            return self.discard();
        };
        let followed = match (key, value.as_str()) {
            ("citation", _) => {
                let list = block.fields.entry("citations").or_insert(Value::Null);
                if list.is_null() {
                    *list = Value::Array(Vec::new());
                }
                list.as_array_mut()
                    .map(|list| list.push(value.clone()))
                    .is_some()
            }
            ("partial_json", Some(text)) => {
                block.input.push_str(text);
                true
            }
            (_, Some(text)) => {
                let field = block.fields.entry(key).or_insert_with(|| "".into());
                if let Value::String(field) = field {
                    field.push_str(text);
                    true
                } else {
                    false
                }
            }
            _ => false,
        };
        if !followed {
            self.discard();
        }
    }

    fn end(&mut self, index: u64) {
        let Some(block) = self.open(index) else {
            return self.discard();
        };
        block.open = false;
        let input = std::mem::take(&mut block.input);
        if !input.is_empty() {
            match serde_json::from_str(&input) {
                Ok(input) => {
                    block.fields.insert("input".into(), input);
                }
                Err(_) => self.discard(),
            }
        }
    }

    fn update(&mut self, data: &Map<String, Value>) {
        if self.lost {
            return;
        }
        if let Some(delta) = data.get("delta").and_then(Value::as_object) {
            self.message.extend(delta.clone());
        }
        if let Some(later) = data.get("usage").and_then(Value::as_object) {
            let usage = self.message.entry("usage").or_insert(Value::Null);
            match usage {
                Value::Object(usage) => usage.extend(later.clone()),
                _ => *usage = later.clone().into(),
            }
        }
    }

    fn finish(mut self) -> Option<Vec<u8>> {
        if self.lost || self.message.is_empty() || self.blocks.iter().any(|b| b.open) {
            return None;
        }
        let content = self.blocks.into_iter().map(|b| Value::Object(b.fields));
        self.message.insert("content".into(), content.collect());
        let bytes = serde_json::to_vec(&self.message).ok()?;
        (bytes.len() <= self.limit).then_some(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: &[u8] = include_bytes!("../../../../fixtures/anthropic/sse/message.sse");

    fn read(chunks: &[&[u8]]) -> (Vec<Event>, Option<Value>) {
        let mut observer = Observer::new(Some(64 * 1024));
        let events = chunks
            .iter()
            .flat_map(|chunk| observer.observe_chunk(chunk))
            .collect();
        assert!(observer.is_complete() && observer.stop() == Stop::Finished);
        let message = observer.into_message();
        (events, message.map(|m| serde_json::from_slice(&m).unwrap()))
    }

    #[test]
    fn test_b05_1() {
        let whole = read(&[STREAM]);
        for at in 0..=STREAM.len() {
            assert_eq!(
                read(&[&STREAM[..at], &STREAM[at..]]),
                whole,
                "split at {at}"
            );
        }
        let bytes: Vec<&[u8]> = STREAM.chunks(1).collect();
        assert_eq!(read(&bytes), whole);

        let (events, message) = whole;
        let last = events.iter().rev().find_map(|event| match event {
            Event::MessageDelta { usage } => usage.as_deref(),
            _ => None,
        });
        let last: Value = serde_json::from_slice(last.unwrap()).unwrap();
        assert_eq!(last["output_tokens"], 7);
        assert!(events.contains(&Event::Unknown));
        // Neither the start of the message nor a ping is content.
        let first = events.iter().position(Event::is_useful).unwrap();
        assert!(events[..first].contains(&Event::Ping));
        assert!(matches!(events[first], Event::BlockDelta { index: 0, .. }));

        let message = message.unwrap();
        assert_eq!(message["content"][0]["text"], "Voil\u{e0} \u{20ac}5");
        assert_eq!(message["content"][1]["input"]["city"], "Z\u{fc}rich");
        assert_eq!(message["stop_reason"], "tool_use");
    }
}
