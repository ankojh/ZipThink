//! Stands in for tools during a replay. It returns recorded results and records
//! what was asked for. It has no way to run, read or write anything.
//!
//! [`ToolReplay`] is one trial's cursor over a case's recorded steps. Every
//! recorded step is mandatory and matches once, in order. The first request that
//! does not match ends the trial: a diverged replay stays diverged.

use std::{collections::BTreeMap, fmt, fmt::Write as _};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, Visitor},
};
use serde_json::value::RawValue;
use zipthink_core::{Fingerprint, NativeActionId};

/// Nesting beyond this is compared byte for byte.
const MAX_DEPTH: usize = 64;

/// One recorded tool step of a case.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedTool {
    pub turn: u32,
    pub call_id: NativeActionId,
    pub name: String,
    pub arguments: String,
    pub is_error: bool,
    pub result: String,
}

impl fmt::Debug for RecordedTool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordedTool")
            .field("turn", &self.turn)
            .field("call_id", &self.call_id)
            .field("is_error", &self.is_error)
            .finish_non_exhaustive()
    }
}

/// What a matched call gets back.
#[derive(Clone, PartialEq, Eq)]
pub struct RecordedResult {
    /// Zero-based position in the recording.
    pub index: usize,
    /// The ID of the call being answered.
    pub call_id: NativeActionId,
    /// The ID the call had when it was recorded.
    pub recorded_call_id: NativeActionId,
    pub is_error: bool,
    pub content: String,
}

impl fmt::Debug for RecordedResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordedResult")
            .field("index", &self.index)
            .field("call_id", &self.call_id)
            .field("is_error", &self.is_error)
            .finish_non_exhaustive()
    }
}

/// A requested action, recorded instead of performed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MatchedCall {
    pub index: usize,
    pub turn: u32,
    pub call_id: NativeActionId,
    pub is_error: bool,
    /// `sha256:` of the requested name and arguments.
    pub digest: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DivergenceKind {
    /// No recorded step has this name.
    UnknownTool,
    /// Another turn or another step was expected.
    OutOfOrder,
    ArgumentsChanged,
    /// A call ID used twice, or a finished step asked for again.
    RepeatedCall,
    /// More calls than were recorded.
    ExtraCall,
    UnconsumedStep,
    /// A model request that the scripted provider did not expect.
    UnexpectedRequest,
    /// A scripted model response that was never asked for.
    UnconsumedResponse,
}

/// `replay_diverged`. It names no argument, result, call ID or model text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplayDiverged {
    pub case_id: String,
    pub kind: DivergenceKind,
    /// The first unmatched tool step, or for the two provider kinds the first
    /// unmatched scripted response.
    pub index: usize,
    /// The tool the recording expected there.
    pub expected_tool: Option<String>,
    pub expected_digest: Option<String>,
    /// Digest of what was asked for instead.
    pub offered_digest: Option<String>,
}

impl ReplayDiverged {
    pub const CODE: &'static str = "replay_diverged";
}

impl fmt::Display for ReplayDiverged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: case {} index {} {:?}",
            Self::CODE,
            self.case_id,
            self.index,
            self.kind
        )?;
        if let Some(tool) = &self.expected_tool {
            write!(f, " expected {tool}")?;
        }
        if let Some(digest) = &self.offered_digest {
            write!(f, " got {digest}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ReplayDiverged {}

/// One trial's position in a case's recording.
pub struct ToolReplay {
    case_id: String,
    steps: Vec<RecordedTool>,
    /// Current call ID to the recorded slot it took.
    slots: BTreeMap<NativeActionId, usize>,
    matched: Vec<MatchedCall>,
    diverged: Option<ReplayDiverged>,
}

impl ToolReplay {
    pub fn new(case_id: &str, steps: Vec<RecordedTool>) -> Self {
        Self {
            case_id: case_id.to_owned(),
            steps,
            slots: BTreeMap::new(),
            matched: Vec::new(),
            diverged: None,
        }
    }

    /// Answers the next recorded step, if this request is that step.
    pub fn step(
        &mut self,
        turn: u32,
        call_id: &NativeActionId,
        name: &str,
        arguments: &str,
    ) -> Result<RecordedResult, ReplayDiverged> {
        if let Some(diverged) = &self.diverged {
            return Err(diverged.clone());
        }
        let index = self.matched.len();
        let offered = digest(name, arguments);
        let same = |step: &RecordedTool| step.name == name && equal(&step.arguments, arguments);
        let kind = match self.steps.get(index) {
            _ if self.slots.contains_key(call_id) => DivergenceKind::RepeatedCall,
            Some(step) if step.turn == turn && same(step) => {
                let result = RecordedResult {
                    index,
                    call_id: call_id.clone(),
                    recorded_call_id: step.call_id.clone(),
                    is_error: step.is_error,
                    content: step.result.clone(),
                };
                self.slots.insert(call_id.clone(), index);
                self.matched.push(MatchedCall {
                    index,
                    turn,
                    call_id: call_id.clone(),
                    is_error: step.is_error,
                    digest: offered,
                });
                return Ok(result);
            }
            _ if !self.steps.iter().any(|step| step.name == name) => DivergenceKind::UnknownTool,
            None if self.steps.iter().any(same) => DivergenceKind::RepeatedCall,
            None => DivergenceKind::ExtraCall,
            Some(step)
                if step.name == name && step.turn == turn && !self.steps.iter().any(same) =>
            {
                DivergenceKind::ArgumentsChanged
            }
            Some(_) => DivergenceKind::OutOfOrder,
        };
        Err(self.record(kind, index, Some(offered)))
    }

    fn record(
        &mut self,
        kind: DivergenceKind,
        index: usize,
        offered_digest: Option<String>,
    ) -> ReplayDiverged {
        let tool_axis = !matches!(
            kind,
            DivergenceKind::UnexpectedRequest | DivergenceKind::UnconsumedResponse
        );
        let expected = tool_axis.then(|| self.steps.get(index)).flatten();
        let diverged = ReplayDiverged {
            case_id: self.case_id.clone(),
            kind,
            index,
            expected_tool: expected.map(|step| step.name.clone()),
            expected_digest: expected.map(|step| digest(&step.name, &step.arguments)),
            offered_digest,
        };
        self.diverged.get_or_insert(diverged).clone()
    }

    /// Marks the trial diverged for a reason seen outside the tools. The first
    /// divergence is the one kept and returned.
    pub fn diverge(&mut self, kind: DivergenceKind, index: usize) -> ReplayDiverged {
        self.record(kind, index, None)
    }

    pub fn diverged(&self) -> Option<&ReplayDiverged> {
        self.diverged.as_ref()
    }

    /// The calls answered so far, in order.
    pub fn matched(&self) -> &[MatchedCall] {
        &self.matched
    }

    /// Fails on an earlier divergence or a step that was never asked for.
    pub fn finish(&mut self) -> Result<(), ReplayDiverged> {
        if let Some(diverged) = &self.diverged {
            return Err(diverged.clone());
        }
        let index = self.matched.len();
        if index < self.steps.len() {
            return Err(self.record(DivergenceKind::UnconsumedStep, index, None));
        }
        Ok(())
    }
}

fn digest(name: &str, arguments: &str) -> String {
    let parts: [&[u8]; 3] = [
        b"zipthink.toolcall.1",
        name.as_bytes(),
        arguments.as_bytes(),
    ];
    let mut text = String::from("sha256:");
    for byte in Fingerprint::of(&parts).as_bytes() {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// JSON with nothing normalized away that could hide a difference.
#[derive(PartialEq)]
enum Node {
    Object(BTreeMap<String, Node>),
    Array(Vec<Node>),
    /// Decoded, so a patch or shell string is compared exactly.
    String(String),
    /// A number, boolean or null as it was spelled.
    Literal(String),
}

/// The same bytes, or the same typed JSON: only spacing, key order and string
/// escapes may differ. Text that is not JSON, repeats a key or nests too deeply
/// is equal to its own bytes only.
fn equal(recorded: &str, offered: &str) -> bool {
    recorded == offered
        || node(recorded, 0).is_some_and(|recorded| node(offered, 0) == Some(recorded))
}

fn node(text: &str, depth: usize) -> Option<Node> {
    if depth > MAX_DEPTH {
        return None;
    }
    let raw: &RawValue = serde_json::from_str(text).ok()?;
    let text = raw.get();
    Some(match text.as_bytes().first()? {
        b'{' => {
            let Entries(entries) = serde_json::from_str(text).ok()?;
            let mut object = BTreeMap::new();
            for (key, value) in entries {
                if object.insert(key, node(value.get(), depth + 1)?).is_some() {
                    return None;
                }
            }
            Node::Object(object)
        }
        b'[' => {
            let items: Vec<Box<RawValue>> = serde_json::from_str(text).ok()?;
            let items = items.iter().map(|item| node(item.get(), depth + 1));
            Node::Array(items.collect::<Option<_>>()?)
        }
        b'"' => Node::String(serde_json::from_str(text).ok()?),
        _ => Node::Literal(text.to_owned()),
    })
}

/// Every member of an object, repeated keys included.
struct Entries(Vec<(String, Box<RawValue>)>);

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct All;
        impl<'de> Visitor<'de> for All {
            type Value = Entries;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Entries, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Entries(entries))
            }
        }
        deserializer.deserialize_map(All)
    }
}
