//! The matched baselines and what is held still between them.
//!
//! Every cell starts from one original request, built from the case and the
//! job's frozen [`Controls`]. `direct` sends it byte for byte. A variant of
//! [`Group::Compression`] may change only what the model is told, and one of
//! [`Group::ModelChange`] only which model is told it. The two are never pooled.

pub mod brief;
pub mod cleanup;
pub mod combined;
pub mod compact;
pub mod expand;
pub mod extract;
pub mod handoff;
pub mod input;

use std::{collections::BTreeSet, sync::Arc};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zipthink_context::{ByteCount, Changes, Context, Grant, Profile, VerifiedEnvelope, verify};
use zipthink_core::{ErrorCode, NativeEnvelope, Protocol, RunError, RunId, TraceId};
use zipthink_decision::{Binding, Place};

use crate::{
    cases::{ProviderInput, ProviderPart, Speaker},
    checks::input::InputCheck,
    jobs::{CellState, JobCell, JobMode, Stratum, Variant, Variants},
};

/// The variant every other one is paired with.
pub const BASELINE: &str = "direct";
/// Change the version whenever the instruction changes.
pub const BREVITY_VERSION: &str = "brevity.1";
pub const BREVITY_INSTRUCTION: &str = "Answer as briefly as you can. Keep every required fact, \
                                       step, value and output format.";
pub const MAX_OUTPUT_TOKENS: u64 = 4096;
/// The model named in an offline request of an installation that names none.
/// No price row and no connection has it.
pub(crate) const NO_MODEL: &str = "unconfigured-model";
/// How deep a difference is located. Deeper keys can be case content.
const DEPTH: usize = 4;
const MAX_DIFFERENCES: usize = 64;

/// Which comparison a variant belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Compression,
    ModelChange,
}

impl Group {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compression => "compression",
            Self::ModelChange => "model_change",
        }
    }

    /// Whether a request may differ from the original at these places.
    pub fn allows(self, differences: &[String]) -> bool {
        let allowed: &[&str] = match self {
            Self::Compression => &["input", "instructions"],
            Self::ModelChange => &["model"],
        };
        differences.iter().all(|difference| {
            let top = difference.split('/').nth(1).unwrap_or_default();
            allowed.contains(&top)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Low, Self::Medium, Self::High, Self::Xhigh, Self::Max]
            .into_iter()
            .find(|effort| effort.as_str() == text)
    }
}

/// The models the installation authorizes for comparisons. Neither is ever
/// chosen by default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Models {
    pub main: Option<String>,
    pub cheap: Option<String>,
}

/// What one job holds still, stored when it is created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Controls {
    pub model: String,
    pub cheap_model: Option<String>,
    pub effort: Option<Effort>,
    pub max_output_tokens: u64,
    /// Set for a job with an arm that calls a helper.
    pub helper: Option<HelperSpec>,
    /// The renderer model of a paid job with an arm that asks one.
    pub renderer: Option<String>,
}

/// Which helper an arm's brief comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperSpec {
    /// The model asked for. `None` in an offline job, whose helper is scripted.
    pub model: Option<String>,
    /// The version of the instruction, the encoder and its checks.
    pub encoder: String,
}

/// The controlled properties of one trial. Arms with one digest were given the
/// same original request at the same prices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrialSpec {
    pub digest: String,
    pub case_digest: String,
    pub cache_intent: Stratum,
    /// The model this arm asked for.
    pub model: String,
    pub effort: Option<Effort>,
    /// Tool names declared to the model, which may not use them.
    pub tools: Vec<String>,
    pub max_output_tokens: u64,
    pub price_revision: Option<String>,
    /// Only for an arm that calls a helper.
    pub helper: Option<HelperSpec>,
}

/// The tool names a case's history calls, in order.
pub(crate) fn tool_names(input: &ProviderInput) -> Vec<String> {
    let names: BTreeSet<&str> = input
        .messages
        .iter()
        .flat_map(|message| &message.parts)
        .filter_map(|part| match part {
            ProviderPart::ToolCall { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    names.into_iter().map(str::to_owned).collect()
}

/// The heading in front of an attached file. The protocol has no text file
/// block, so a file is a user item of its own: this part, then its text.
const ATTACHED: &str = "Attached file";
/// The first of the two parts of a tool result that is an error. The protocol
/// has no field that says so.
const TOOL_ERROR: &str = "The tool reported an error:";

/// What takes a place of its own in [`original_request`].
pub(crate) enum Slot {
    Text,
    Attachment,
    Call,
    Result { is_error: bool },
}

/// Where [`original_request`] puts each part of a case.
#[derive(Default)]
pub(crate) struct Places {
    instructions: u32,
    items: u32,
    /// Parts of the message that text still goes to.
    open: u32,
}

impl Places {
    /// Another message of the case begins.
    pub(crate) fn turn(&mut self) {
        self.open = 0;
    }

    pub(crate) fn next(&mut self, speaker: Speaker, slot: &Slot) -> Place {
        if speaker == Speaker::System {
            self.instructions += 1;
            return Place {
                item: None,
                block: self.instructions,
            };
        }
        let block = match slot {
            Slot::Text => {
                self.items += u32::from(self.open == 0);
                self.open += 1;
                self.open
            }
            other => {
                self.items += 1;
                self.open = 0;
                match other {
                    Slot::Attachment | Slot::Result { is_error: true } => 2,
                    _ => 1,
                }
            }
        };
        Place {
            item: Some(self.items),
            block,
        }
    }
}

/// The user text of a request made here that is an attached file. Nothing else
/// sends a user item that begins with that heading.
fn attachments(body: &[u8]) -> BTreeSet<(usize, Option<usize>)> {
    let body: Value = serde_json::from_slice(body).unwrap_or_default();
    let items = body["input"].as_array().into_iter().flatten().enumerate();
    items
        .filter(|(_, item)| {
            let heading = item["content"][0]["text"].as_str().unwrap_or_default();
            item["role"] == "user"
                && heading.starts_with(ATTACHED)
                && item["content"][1]["text"].is_string()
        })
        .map(|(at, _)| (at, Some(1)))
        .collect()
}

/// A finished answer of one text, as a scripted model or helper gives it.
pub(crate) fn scripted_answer(text: &str) -> Value {
    json!({"object": "response", "status": "completed", "output": [{"type": "message",
        "role": "assistant", "content": [{"type": "output_text", "text": text}]}]})
}

/// The request of a case with nothing changed: one non-streaming Responses body.
/// Tools in the history are declared and switched off, so that nothing runs.
pub fn original_request(input: &ProviderInput, controls: &Controls) -> Vec<u8> {
    let text = |text: &str| json!({"type": "input_text", "text": text});
    let (mut instructions, mut items) = (Vec::new(), Vec::<Value>::new());
    for message in &input.messages {
        if message.role == Speaker::System {
            instructions.extend(message.parts.iter().map(|part| match part {
                ProviderPart::Text { text, .. } | ProviderPart::Attachment { text, .. } => {
                    text.as_str()
                }
                ProviderPart::ToolCall { arguments, .. } => arguments.as_str(),
                ProviderPart::ToolResult { content, .. } => content.as_str(),
            }));
            continue;
        }
        let (role, kind) = match message.role {
            Speaker::Assistant => ("assistant", "output_text"),
            _ => ("user", "input_text"),
        };
        // Whether text still goes to the last item.
        let mut open = false;
        for part in &message.parts {
            let item = match part {
                ProviderPart::Text { text, .. } => {
                    let part = json!({"type": kind, "text": text});
                    let last = items.last_mut().filter(|_| open);
                    if let Some(content) = last.and_then(|i| i["content"].as_array_mut()) {
                        content.push(part);
                        continue;
                    }
                    open = true;
                    items.push(json!({"role": role, "content": [part]}));
                    continue;
                }
                // An item of its own, so that it is data and not the request.
                ProviderPart::Attachment {
                    name, text: body, ..
                } => json!({"role": "user", "content":
                    [text(&format!("{ATTACHED} {}:", json!(name))), text(body)]}),
                ProviderPart::ToolCall {
                    call_id,
                    name,
                    arguments,
                } => json!({"type": "function_call", "call_id": call_id.as_str(),
                    "name": name, "arguments": arguments}),
                ProviderPart::ToolResult {
                    call_id,
                    is_error,
                    content,
                } => {
                    let output = match is_error {
                        true => json!([text(TOOL_ERROR), text(content)]),
                        false => json!(content),
                    };
                    json!({"type": "function_call_output", "call_id": call_id.as_str(),
                        "output": output})
                }
            };
            open = false;
            items.push(item);
        }
    }
    let mut body = json!({
        "model": controls.model,
        "max_output_tokens": controls.max_output_tokens,
        "stream": false,
        "store": false,
        "service_tier": "default",
        "input": items,
    });
    if !instructions.is_empty() {
        body["instructions"] = json!(instructions.join("\n\n"));
    }
    let tools: Vec<Value> = tool_names(input)
        .into_iter()
        .map(|name| json!({"type": "function", "name": name, "parameters": {"type": "object"}}))
        .collect();
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
        body["tool_choice"] = json!("none");
    }
    if let Some(effort) = controls.effort {
        body["reasoning"] = json!({"effort": effort.as_str()});
    }
    body.to_string().into_bytes()
}

/// Where `sent` differs from `original`: `+`, `-` or `~` and a JSON pointer,
/// with no value. Empty only if the bytes are the same.
pub fn differences(original: &[u8], sent: &[u8]) -> Vec<String> {
    if original == sent {
        return Vec::new();
    }
    let mut found = Vec::new();
    let read = |bytes| serde_json::from_slice::<Value>(bytes);
    if let (Ok(a), Ok(b)) = (read(original), read(sent)) {
        compare(&a, &b, "", 0, &mut found);
    }
    // Other bytes for the same values, or bytes that are not JSON.
    if found.is_empty() {
        found.push("~".into());
    }
    found
}

fn compare(a: &Value, b: &Value, path: &str, depth: usize, found: &mut Vec<String>) {
    if a == b || found.len() >= MAX_DIFFERENCES {
        return;
    }
    let children: Vec<(String, Option<&Value>, Option<&Value>)> = match (a, b) {
        (Value::Object(a), Value::Object(b)) if depth < DEPTH => {
            let keys: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
            keys.into_iter()
                .map(|key| {
                    let escaped = key.replace('~', "~0").replace('/', "~1");
                    (escaped, a.get(key), b.get(key))
                })
                .collect()
        }
        (Value::Array(a), Value::Array(b)) if depth < DEPTH => (0..a.len().max(b.len()))
            .map(|i| (i.to_string(), a.get(i), b.get(i)))
            .collect(),
        _ => {
            found.push(format!("~{path}"));
            return;
        }
    };
    for (key, a, b) in children {
        let path = format!("{path}/{key}");
        match (a, b) {
            (Some(a), Some(b)) => compare(a, b, &path, depth + 1, found),
            (None, _) => found.push(format!("+{path}")),
            (_, None) => found.push(format!("-{path}")),
        }
    }
}

/// The cache state a provider's usage reported.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheSeen {
    Cold,
    Warm,
    /// No usage signal. Never counted as warm or cold.
    #[default]
    Unknown,
}

impl CacheSeen {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cold => "cold",
            Self::Warm => "warm",
            Self::Unknown => "unknown",
        }
    }

    /// Whether it is known and is not the intended state.
    pub fn contradicts(self, intended: Stratum) -> bool {
        matches!(
            (self, intended),
            (Self::Cold, Stratum::Warm) | (Self::Warm, Stratum::Cold)
        )
    }
}

/// What one cell sent and what came back. It holds no content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trial {
    pub ordinal: u32,
    pub group: Group,
    pub spec: TrialSpec,
    /// The request's differences from the original.
    pub differences: Vec<String>,
    /// The model the response named.
    pub observed_model: Option<String>,
    /// What an input strategy did, by stage. `None` for every other arm, and
    /// if its helper call gave nothing to use: the cell's reason says why.
    pub input: Option<input::InputStages>,
    /// The model the helper's reply named, apart from the main call's.
    pub helper_snapshot: Option<String>,
    pub observed_cache: CacheSeen,
    /// Why the answer ended, such as `finished` or `truncated`.
    pub stop: Option<String>,
    /// The size of the request that was sent.
    pub request_bytes: Option<u64>,
    /// What a compact arm asked for. `None` for every other arm, and if the
    /// request stayed native: the cell's reason says why.
    pub contract: Option<Binding>,
    pub transfer: Option<handoff::Summary>,
    /// How a `template` or `expand` arm made its final text. `None` for every
    /// other arm, and if no decision validated.
    pub rendering: Option<expand::Rendering>,
}

/// Whether a cell may be compared with its baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Comparable,
    /// Another model answered by design. Never pooled with compression.
    ModelChange,
    /// The cell or its baseline did not complete, or left no record.
    Partial,
    ControlsDiffer,
    /// The two answers came from different model snapshots, or a paid pair did
    /// not say which.
    SnapshotDiffers,
    /// One ran cold and the other warm.
    CacheDiffers,
    /// The job has no baseline for this arm.
    NoBaseline,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Comparable => "comparable",
            Self::ModelChange => "model_change",
            Self::Partial => "partial",
            Self::ControlsDiffer => "controls_differ",
            Self::SnapshotDiffers => "snapshot_differs",
            Self::CacheDiffers => "cache_differs",
            Self::NoBaseline => "no_baseline",
        }
    }
}

/// One cell set against the baseline of its case, repeat and stratum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pairing {
    pub ordinal: u32,
    pub verdict: Verdict,
    /// The pair's observed cache state: unknown if either side is.
    pub cache: CacheSeen,
}

/// One pairing for every cell that is not the baseline. Records are only read:
/// a withdrawn pairing deletes nothing.
pub fn pairings(cells: &[JobCell], trials: &[Trial]) -> Vec<Pairing> {
    let trial = |ordinal| trials.iter().find(|t| t.ordinal == ordinal);
    cells
        .iter()
        .filter_map(|cell| {
            let transfer = handoff::transfer(&cell.variant_id);
            let baseline = transfer.map_or(BASELINE, handoff::Transfer::baseline);
            if cell.variant_id == baseline {
                return None;
            }
            let direct = cells.iter().find(|d| {
                d.variant_id == baseline
                    && d.case_id == cell.case_id
                    && d.repeat == cell.repeat
                    && d.cache_stratum == cell.cache_stratum
            });
            let mut cache = CacheSeen::Unknown;
            let verdict = match direct {
                None if !cells.iter().any(|c| c.variant_id == baseline) => Verdict::NoBaseline,
                Some(direct)
                    if (cell.state == CellState::Completed || compact::wrong_answer(cell))
                        && direct.state == CellState::Completed =>
                {
                    match (trial(cell.ordinal), trial(direct.ordinal)) {
                        (Some(a), Some(b)) => {
                            let (x, y) = (a.observed_cache, b.observed_cache);
                            if x == y {
                                cache = x;
                            }
                            if a.spec.digest != b.spec.digest {
                                Verdict::ControlsDiffer
                            } else if a.group == Group::ModelChange {
                                Verdict::ModelChange
                            } else if a.observed_model != b.observed_model
                                || (transfer.is_some() && !matches!(
                                    (&a.transfer, &b.transfer),
                                    (Some(x), Some(y)) if x.receiver_revision == y.receiver_revision
                                ))
                                || (a.observed_model.is_none() && a.spec.price_revision.is_some())
                            {
                                Verdict::SnapshotDiffers
                            } else if x != y && x != CacheSeen::Unknown && y != CacheSeen::Unknown {
                                Verdict::CacheDiffers
                            } else {
                                Verdict::Comparable
                            }
                        }
                        _ => Verdict::Partial,
                    }
                }
                _ => Verdict::Partial,
            };
            Some(Pairing {
                ordinal: cell.ordinal,
                verdict,
                cache,
            })
        })
        .collect()
}

/// The original request, unchanged.
struct Direct;

impl Variant for Direct {
    fn id(&self) -> &str {
        BASELINE
    }

    fn modes(&self) -> &[JobMode] {
        &[JobMode::Offline, JobMode::Paid]
    }
}

/// The original request and one instruction after its last message.
struct Brevity;

impl Variant for Brevity {
    fn id(&self) -> &str {
        "brevity"
    }

    fn modes(&self) -> &[JobMode] {
        &[JobMode::Offline, JobMode::Paid]
    }

    fn prepare(&self, original: &[u8], _: &Controls) -> Result<Vec<u8>, RunError> {
        let mut body: Value = serde_json::from_slice(original).map_err(|_| invalid())?;
        let instruction = json!({"type": "input_text", "text": BREVITY_INSTRUCTION});
        let items = body["input"].as_array_mut().ok_or_else(invalid)?;
        // At the end, so that the cached prefix stays the same.
        match items.last_mut() {
            Some(last) if last["role"] == "user" => last["content"]
                .as_array_mut()
                .ok_or_else(invalid)?
                .push(instruction),
            _ => items.push(json!({"role": "user", "content": [instruction]})),
        }
        Ok(body.to_string().into_bytes())
    }
}

/// The original request, asked of the installation's cheap model.
struct Cheap;

impl Variant for Cheap {
    fn id(&self) -> &str {
        "cheap"
    }

    fn modes(&self) -> &[JobMode] {
        &[JobMode::Offline, JobMode::Paid]
    }

    fn group(&self) -> Group {
        Group::ModelChange
    }

    fn prepare(&self, original: &[u8], controls: &Controls) -> Result<Vec<u8>, RunError> {
        let mut body: Value = serde_json::from_slice(original).map_err(|_| invalid())?;
        body["model"] = json!(controls.cheap_model.as_ref().ok_or_else(invalid)?);
        Ok(body.to_string().into_bytes())
    }
}

fn invalid() -> RunError {
    crate::jobs::variant_error(ErrorCode::Unsupported)
}

/// The body an arm may send for its proposed edits, and why anything of the
/// original was kept instead. No proposed body reaches a send any other way.
fn verified(context: &Context, changes: &Changes) -> (VerifiedEnvelope, Option<&'static str>) {
    let found = verify(context, &changes.edits, &changes.source_map, &ByteCount);
    let note = InputCheck::of(&found.report).note;
    (found.final_envelope, note)
}

/// The index an arm edits by, under the default grant and with the files that
/// [`original_request`] attached. `None` if the request
/// cannot be indexed.
fn index(original: &[u8]) -> Option<Context> {
    index_under(original, &Grant::default())
}

fn index_under(original: &[u8], grant: &Grant) -> Option<Context> {
    // Nothing is stored or traced here, so the IDs only fill the index.
    let run = RunId::new("run_00000000000000000000000000000000").ok()?;
    let trace = TraceId::new("trc_00000000000000000000000000000000").ok()?;
    let native = NativeEnvelope::parse(Protocol::OpenaiResponses, original).ok()?;
    let grant = Grant {
        attachments: attachments(original),
        ..grant.clone()
    };
    Context::index(&native, &run, &trace, &grant).ok()
}

pub(crate) fn register(variants: &mut Variants) {
    variants.register(Arc::new(Direct));
    variants.register(Arc::new(Brevity));
    variants.register(Arc::new(compact::Compact));
    variants.register(Arc::new(expand::Render { expand: false }));
    variants.register(Arc::new(expand::Render { expand: true }));
    variants.register(Arc::new(handoff::Handoff));
    for arm in handoff::ARMS {
        variants.register(Arc::new(arm));
    }
    variants.register(Arc::new(Cheap));
    variants.register(Arc::new(cleanup::Cleanup));
    variants.register(Arc::new(extract::Extract));
    variants.register(Arc::new(brief::Brief(Profile::Labeled)));
    variants.register(Arc::new(brief::Brief(Profile::Keywords)));
    variants.register(Arc::new(input::Local));
    variants.register(Arc::new(input::Assisted));
    variants.register(Arc::new(combined::Combined));
    variants.register(Arc::new(combined::Adaptive));
}
