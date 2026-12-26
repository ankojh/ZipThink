//! Asks the selected main model for a compact record and reads how the call
//! ended.
//!
//! [`prepare`] adds one instruction to the native `system` field, and a reply
//! format only where a capability row supports it. Every other byte stays as
//! the client wrote it, and a client that cannot take a record keeps all of
//! them. The instruction holds contract text, the profile's obligations and
//! source aliases: never anything the user wrote. [`generate`] looks at the
//! transport, then the stop reason, and only then at the content.

use std::{collections::BTreeMap, fmt};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use zipthink_core::{
    ContextRef, NativeEnvelope, Protocol,
    capability::{NativeFeatures, Registry, Target, Transform},
};

use crate::{
    client::{Audience, ClientContract, NativeReason, Negotiation, negotiate},
    evidence::SourceAliases,
    profiles::{Profile, Slot, StatusRule},
    types::{Citation, DecisionError, DecisionV1, Reason, Task},
    validate::ValidationFailure,
};

/// Change the version, and the file, whenever the instruction changes.
pub const PROMPT_VERSION: &str = "decision.1";
const TEMPLATE: &str = include_str!("../../../prompts/decision/decision.1.md");
/// Change the version, and the file, whenever the repair instruction changes.
pub const REPAIR_VERSION: &str = "repair.1";
const REPAIR_TEMPLATE: &str = include_str!("../../../prompts/decision/repair.1.md");
/// The major version of `contracts/v1/decision.schema.json`.
pub const SCHEMA_VERSION: &str = "1";
const SCHEMA: &str = include_str!("../../../contracts/v1/decision.schema.json");

/// Where a source sits in the request: a block of `system`, or of a message.
/// Both numbers are 1-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub message: Option<u32>,
    pub block: u32,
}

/// A label the server issued for one source of the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceLabel {
    pub alias: String,
    pub revision: u32,
    pub place: Place,
}

/// The server-side facts that decide whether the provider may be asked to hold
/// the reply to the schema.
#[derive(Debug, Clone, Copy)]
pub struct Structured<'a> {
    pub registry: &'a Registry,
    pub target: Target<'a>,
}

/// One request, and what is known about its client.
#[derive(Debug, Clone, Copy)]
pub struct RequestContext<'a> {
    pub native: &'a NativeEnvelope,
    pub client: &'a ClientContract,
    pub task: Task,
    pub sources: &'a [SourceLabel],
    /// `None` uses the text contract.
    pub structured: Option<Structured<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextFormat {
    /// The reply is asked to be JSON and is parsed strictly; nothing at the
    /// provider holds it to that.
    TextContract,
    /// A capability row supports the schema as the reply format.
    NativeSchema,
}

/// What was asked, for the record of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub prompt_version: String,
    pub schema_version: String,
    pub task: Task,
    pub profile_version: u32,
    pub format: TextFormat,
}

pub enum Prepared {
    /// Send `body` to the model the request already names.
    Compact {
        body: Vec<u8>,
        profile: &'static Profile,
        audience: Audience,
        binding: Binding,
    },
    /// Send the original bytes.
    Native(NativeReason),
}

impl fmt::Debug for Prepared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compact { binding, .. } => f.debug_tuple("Compact").field(binding).finish(),
            Self::Native(reason) => f.debug_tuple("Native").field(reason).finish(),
        }
    }
}

/// Selects the profile the client accepts and adds its instruction, or says why
/// the request stays native.
pub fn prepare(context: &RequestContext<'_>) -> Prepared {
    build(context).unwrap_or_else(Prepared::Native)
}

fn build(context: &RequestContext<'_>) -> Result<Prepared, NativeReason> {
    use NativeReason::{CachedPrefix, UnsupportedRequest};
    let native = context.native;
    // Unique keys, so that the places edited are the ones the provider reads.
    if native.protocol() != Protocol::AnthropicMessages || NativeFeatures::of(native).is_unparsed()
    {
        return Err(UnsupportedRequest);
    }
    let bytes = native.bytes();
    let body: Value = serde_json::from_slice(bytes).map_err(|_| UnsupportedRequest)?;

    // Effort sits in `output_config` and says nothing about the reply's form.
    let mut shown = body.clone();
    if let Some(config) = shown["output_config"].as_object_mut() {
        config.remove("effort");
        if config.is_empty() {
            shown["output_config"] = Value::Null;
        }
    }
    let features = features(&shown);
    let client = context.client.clone().with_request(&features);
    let (profile, audience) = match negotiate(context.task, &client) {
        Negotiation::Decision { profile, audience } => (profile, audience),
        Negotiation::NativeOnly(reason) => return Err(reason),
    };

    // A stop sequence could cut the object, and a prefilled answer is already
    // another format.
    let messages = body["messages"].as_array().ok_or(UnsupportedRequest)?;
    if !body["stop_sequences"].is_null()
        || messages.last().is_none_or(|m| m["role"] != "user")
        || !context.sources.iter().all(is_label)
    {
        return Err(UnsupportedRequest);
    }
    // A breakpoint in `tools` or `system` stays ahead of what is appended. One
    // in the messages, or the automatic one, would cover another prefix.
    if !body["cache_control"].is_null() || messages.iter().any(cached) {
        return Err(CachedPrefix);
    }

    let instruction = instruction(profile, context.sources);
    let mut sent = with_system(bytes, &instruction).ok_or(UnsupportedRequest)?;
    let mut format = TextFormat::TextContract;
    if let Some(structured) = context.structured {
        let schema: Value = serde_json::from_str(SCHEMA).map_err(|_| UnsupportedRequest)?;
        let asked = json!({"type": "json_schema", "schema": schema});
        shown["output_config"] = json!({ "format": asked });
        let resolution = structured
            .registry
            .resolve(&structured.target, &envelope(&shown));
        if resolution.allowed_ops.contains(&Transform::OutputRender) {
            sent = with_format(&sent, &asked.to_string()).ok_or(UnsupportedRequest)?;
            format = TextFormat::NativeSchema;
        }
    }
    Ok(Prepared::Compact {
        body: sent,
        profile,
        audience,
        binding: Binding {
            prompt_version: PROMPT_VERSION.into(),
            schema_version: SCHEMA_VERSION.into(),
            task: profile.task,
            profile_version: profile.version,
            format,
        },
    })
}

fn envelope(body: &Value) -> NativeEnvelope {
    let mut body = body.clone();
    if let Some(fields) = body.as_object_mut() {
        fields.retain(|_, value| !value.is_null());
    }
    NativeEnvelope::opaque(Protocol::AnthropicMessages, body.to_string().into_bytes())
}

fn features(body: &Value) -> NativeFeatures {
    NativeFeatures::of(&envelope(body))
}

fn is_label(source: &SourceLabel) -> bool {
    Citation::new(&format!("{}:1", source.alias)).is_some()
}

fn cached(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(cached),
        Value::Object(fields) => {
            fields.get("cache_control").is_some_and(|c| !c.is_null()) || fields.values().any(cached)
        }
        _ => false,
    }
}

/// The template with the profile's obligations and the run's source aliases.
fn instruction(profile: &Profile, sources: &[SourceLabel]) -> String {
    let task = serde_json::to_value(profile.task).unwrap_or_default();
    let mut text = TEMPLATE.replace("{task}", task.as_str().unwrap_or_default());
    text.push_str("\nUse one of these statuses:\n");
    for rule in profile.statuses {
        text.push_str(&obligations(rule));
    }
    if profile.advice_needs_unknown {
        text.push_str("Advice that no check has verified needs an entry in \"unknowns\".\n");
    }
    text.push_str(
        "\nCite a source as <alias>:<line> or <alias>:<first>-<last>. Lines are counted from 1 \
         in that block's own text, or for a document in its data.\n",
    );
    for source in sources {
        let place = match source.place.message {
            Some(message) => format!("message {message}"),
            None => "system".into(),
        };
        text.push_str(&format!(
            "- {} (revision {}): {place}, content block {}\n",
            source.alias, source.revision, source.place.block
        ));
    }
    text
}

fn obligations(rule: &StatusRule) -> String {
    let names = |slots: &[Slot], between: &str| {
        let names: Vec<&str> = slots.iter().map(|s| s.field()).collect();
        names.join(between)
    };
    let status = serde_json::to_value(rule.status).unwrap_or_default();
    let mut line = format!("- {}:", status.as_str().unwrap_or_default());
    let mut add = |part: String| {
        line.push(' ');
        line.push_str(&part);
        line.push(';');
    };
    add(match rule.complete {
        true => "the task is answered".into(),
        false => "the task is not fully answered".into(),
    });
    if !rule.require.is_empty() {
        add(format!("fill {}", names(rule.require, " and ")));
    }
    if !rule.require_any.is_empty() {
        add(format!("fill {}", names(rule.require_any, " or ")));
    }
    if !rule.forbid.is_empty() {
        add(format!("leave {} empty", names(rule.forbid, ", ")));
    }
    if rule.min_citations > 0 {
        let least = rule.min_citations;
        add(format!("cite at least {least} different places"));
    }
    if rule.verification {
        add("only after a confirmed change and a later successful check".into());
    }
    line.pop();
    line.push('\n');
    line
}

/// The request to ask the same model once more, after `sent` was answered by a
/// record with a format failure. Every byte of `sent` stays. The rejected reply
/// follows the last message's content as a document, which is data, and the
/// instruction holds only the field path and reason. `None` unless the failure
/// is repairable and there is a record to show.
pub fn repair_request(failure: &ValidationFailure, sent: &[u8]) -> Option<Vec<u8>> {
    let record = std::str::from_utf8(failure.invalid_record()?).ok()?;
    let path = match failure.error.path.as_str() {
        "" => "the record",
        path => path,
    };
    let reason = serde_json::to_value(failure.error.reason).ok()?;
    let instruction = REPAIR_TEMPLATE
        .replace("{path}", path)
        .replace("{reason}", reason.as_str()?);
    let document = json!({"type": "document", "title": "rejected_reply", "source":
        {"type": "text", "media_type": "text/plain", "data": record}});
    with_document(&with_system(sent, &instruction)?, &document.to_string())
}

/// `body` with `block` last in the content of its last message, a user's.
fn with_document(body: &[u8], block: &str) -> Option<Vec<u8>> {
    let messages: Vec<&RawValue> =
        serde_json::from_str(fields(body)?.get("messages")?.get()).ok()?;
    let message = fields(messages.last()?.get().as_bytes())?;
    if message.get("role")?.get() != r#""user""# {
        return None;
    }
    let content = message.get("content")?.get();
    let start = offset(body, content);
    let end = start + content.len();
    match content.as_bytes().first()? {
        b'"' => {
            let first = format!(r#"{{"type":"text","text":{content}}}"#);
            Some(splice(
                body,
                start..end,
                format!("[{first},{block}]").as_bytes(),
            ))
        }
        b'[' => Some(splice(
            body,
            end - 1..end - 1,
            format!(",{block}").as_bytes(),
        )),
        _ => None,
    }
}

/// Where `part`, borrowed from `whole`, starts in it.
fn offset(whole: &[u8], part: &str) -> usize {
    part.as_ptr() as usize - whole.as_ptr() as usize
}

fn fields(object: &[u8]) -> Option<BTreeMap<String, &RawValue>> {
    serde_json::from_slice(object).ok()
}

fn splice(bytes: &[u8], at: std::ops::Range<usize>, with: &[u8]) -> Vec<u8> {
    [&bytes[..at.start], with, &bytes[at.end..]].concat()
}

/// Adds `member` first in the object that starts at `open`, which has others.
fn insert(bytes: &[u8], open: usize, member: &str) -> Vec<u8> {
    splice(bytes, open + 1..open + 1, format!("{member},").as_bytes())
}

/// `body` with `instruction` last in `system`; what was there keeps its bytes.
fn with_system(body: &[u8], instruction: &str) -> Option<Vec<u8>> {
    let text = serde_json::to_string(instruction).ok()?;
    let block = format!(r#"{{"type":"text","text":{text}}}"#);
    let Some(system) = fields(body)?.get("system").map(|v| v.get()) else {
        let open = body.iter().position(|&b| b == b'{')?;
        return Some(insert(body, open, &format!(r#""system":{text}"#)));
    };
    let start = offset(body, system);
    let end = start + system.len();
    Some(match system.as_bytes().first()? {
        b'"' => {
            let first = format!(r#"{{"type":"text","text":{system}}}"#);
            splice(body, start..end, format!("[{first},{block}]").as_bytes())
        }
        b'[' => {
            let empty = system[1..system.len() - 1].trim().is_empty();
            let comma = if empty { "" } else { "," };
            splice(body, end - 1..end - 1, format!("{comma}{block}").as_bytes())
        }
        b'n' => splice(body, start..end, text.as_bytes()),
        _ => return None,
    })
}

/// `body` with `format` in `output_config`, next to any effort.
fn with_format(body: &[u8], format: &str) -> Option<Vec<u8>> {
    let member = format!(r#""format":{format}"#);
    let Some(config) = fields(body)?.get("output_config").map(|v| v.get()) else {
        let open = body.iter().position(|&b| b == b'{')?;
        let config = format!(r#""output_config":{{{member}}}"#);
        return Some(insert(body, open, &config));
    };
    // An object holding at least the effort; anything else is not touched.
    let others = fields(config.as_bytes())?;
    (!others.is_empty()).then(|| insert(body, offset(body, config), &member))
}

/// The provider's stop reason, read before any content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopClass {
    EndTurn,
    Refusal,
    /// The output limit or the context window.
    Limit,
    ToolUse,
    Paused,
    /// None, or one this version does not know.
    Unknown,
}

/// A record that parsed. Nothing has checked it against its task, sources or
/// receipts, so only the validator of this crate reads it.
pub struct Candidate {
    pub(crate) profile: &'static Profile,
    pub(crate) record: DecisionV1,
    /// As the model wrote it.
    pub(crate) bytes: Vec<u8>,
}

impl fmt::Debug for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Candidate(<private>)")
    }
}

/// A normal end whose content is not the record.
pub struct Malformed {
    /// A field path and a reason, never content.
    pub error: DecisionError,
    /// The one text block, if there was one, for the validator's repair.
    pub(crate) text: Option<Vec<u8>>,
}

impl fmt::Debug for Malformed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Malformed({})", self.error)
    }
}

/// The model says it needs content that was not sent.
#[derive(Debug)]
pub struct MissingContext {
    /// Each names a handle this run issued.
    pub requests: Vec<ContextRef>,
    /// Aliases or revisions the run never offered, which are dropped.
    pub unknown: usize,
}

#[derive(Debug)]
pub enum Outcome {
    Candidate(Box<Candidate>),
    MissingContext(MissingContext),
    Refusal,
    Limit,
    /// The response did not arrive whole, or the model did not finish.
    Incomplete,
    /// The model asked for a tool. It is neither run nor read.
    NativeAction,
    Malformed(Malformed),
}

/// How one call ended, with the usage the provider reported for it.
#[derive(Debug)]
pub struct Generated {
    /// `None` if the response did not arrive whole or is not a message.
    pub stop: Option<StopClass>,
    pub outcome: Outcome,
    /// The `usage` object as written.
    pub usage: Option<Vec<u8>>,
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(rename = "type")]
    kind: Option<String>,
    stop_reason: Option<String>,
    #[serde(borrow)]
    content: Vec<&'a RawValue>,
    #[serde(borrow)]
    usage: Option<&'a RawValue>,
}

/// A block's type. No other field of a block is read before it is known to be
/// the answer, so thinking is never read.
#[derive(Deserialize)]
struct Kind {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Text {
    text: String,
}

/// Classifies one Messages response. `complete` says that the transport
/// delivered all of `body`.
pub fn generate(
    profile: &'static Profile,
    body: &[u8],
    complete: bool,
    sources: &dyn SourceAliases,
) -> Generated {
    let message = serde_json::from_slice::<Message>(body).ok();
    let message = message.filter(|m| m.kind.as_deref().is_none_or(|k| k == "message"));
    let usage = message
        .as_ref()
        .and_then(|m| m.usage)
        .map(|u| u.get().into());
    if !complete {
        return Generated {
            stop: None,
            outcome: Outcome::Incomplete,
            usage,
        };
    }
    let Some(message) = message else {
        return Generated {
            stop: None,
            outcome: malformed("", Reason::Malformed, None),
            usage,
        };
    };
    let stop = match message.stop_reason.as_deref() {
        Some("end_turn" | "stop_sequence") => StopClass::EndTurn,
        Some("refusal") => StopClass::Refusal,
        Some("max_tokens" | "model_context_window_exceeded") => StopClass::Limit,
        Some("tool_use") => StopClass::ToolUse,
        Some("pause_turn") => StopClass::Paused,
        _ => StopClass::Unknown,
    };
    let outcome = match stop {
        StopClass::Refusal => Outcome::Refusal,
        StopClass::Limit => Outcome::Limit,
        StopClass::ToolUse => Outcome::NativeAction,
        StopClass::Paused | StopClass::Unknown => Outcome::Incomplete,
        StopClass::EndTurn => content(profile, &message.content, sources),
    };
    Generated {
        stop: Some(stop),
        outcome,
        usage,
    }
}

fn malformed(path: &str, reason: Reason, text: Option<Vec<u8>>) -> Outcome {
    Outcome::Malformed(Malformed {
        error: DecisionError::new(path, reason),
        text,
    })
}

fn content(
    profile: &'static Profile,
    blocks: &[&RawValue],
    sources: &dyn SourceAliases,
) -> Outcome {
    let mut texts = Vec::new();
    let mut other = false;
    for block in blocks {
        let kind = serde_json::from_str::<Kind>(block.get()).map(|k| k.kind);
        match kind.as_deref() {
            Ok("thinking" | "redacted_thinking") => {}
            Ok("text") => texts.push(block),
            Ok(kind) if kind.ends_with("tool_use") => return Outcome::NativeAction,
            _ => other = true,
        }
    }
    let text = match texts[..] {
        [block] if !other => serde_json::from_str::<Text>(block.get()).ok(),
        _ => None,
    };
    let Some(Text { text }) = text else {
        return malformed("", Reason::Malformed, None);
    };
    let bytes = text.into_bytes();
    let record = match DecisionV1::parse(&bytes) {
        Ok(record) => record,
        Err(error) => {
            let text = Some(bytes);
            return Outcome::Malformed(Malformed { error, text });
        }
    };
    if record.task != profile.task {
        return malformed("task", Reason::UnknownValue, Some(bytes));
    }
    if record.needs_context.is_empty() {
        return Outcome::Candidate(Box::new(Candidate {
            profile,
            record,
            bytes,
        }));
    }
    let requests: Vec<ContextRef> = record
        .needs_context
        .iter()
        .filter_map(|wanted| {
            let source = sources.resolve(&wanted.handle)?;
            (source.revision == wanted.revision).then(|| ContextRef {
                handle: source.handle.as_str().to_owned(),
                ..wanted.clone()
            })
        })
        .collect();
    if requests.is_empty() {
        return malformed("needs_context", Reason::UnresolvedSource, Some(bytes));
    }
    Outcome::MissingContext(MissingContext {
        unknown: record.needs_context.len() - requests.len(),
        requests,
    })
}
