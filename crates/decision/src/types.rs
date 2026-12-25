//! `DecisionV1`, `contracts/v1/decision.schema.json`, and the check of its
//! shape. There is no field for hidden reasoning, and `Debug` shows no content.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zipthink_core::{ActionState, ContextRef, NativeActionId};

use crate::artifacts::{self, ArtifactLink};

/// The largest record that is read.
pub const MAX_RECORD_BYTES: usize = 64 * 1024;
const MAX_TEXT: usize = 2048;
const MAX_TARGET: usize = 512;
const MAX_ALIAS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Task {
    /// The diagnosis profile.
    ExplainCiFailure,
    /// An answer from documents.
    CitedAnswer,
    Review,
    /// Short prose.
    ShortAnswer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Answered,
    /// A cause is supported by evidence. Nothing says it was corrected.
    Diagnosed,
    /// A correction was made and then checked, both on trusted receipts.
    Verified,
    /// The evidence disagrees with itself.
    Conflict,
    Uncertain,
    /// Context that is needed is missing.
    Incomplete,
    /// The user has to answer something first.
    ClarificationNeeded,
    Refused,
}

/// `alias:line` or `alias:first-last`, 1-based and inclusive, kept as written.
/// The alias names a source of one run and grants no access to it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Citation {
    text: String,
    alias_len: usize,
    first: u32,
    last: u32,
}

/// Whether `text` can name a source.
pub(crate) fn is_alias(text: &str) -> bool {
    (1..=MAX_ALIAS).contains(&text.len())
        && text.starts_with(|c: char| c.is_ascii_alphabetic())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn line(text: &str) -> Option<u32> {
    let digits = (1..=9).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
    (digits && !text.starts_with('0'))
        .then(|| text.parse().ok())
        .flatten()
}

impl Citation {
    pub fn new(text: &str) -> Option<Self> {
        let (alias, lines) = text.split_once(':')?;
        let (first, last) = lines.split_once('-').unwrap_or((lines, lines));
        let (first, last) = (line(first)?, line(last)?);
        (is_alias(alias) && first <= last).then(|| Self {
            text: text.into(),
            alias_len: alias.len(),
            first,
            last,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn alias(&self) -> &str {
        &self.text[..self.alias_len]
    }

    pub fn first(&self) -> u32 {
        self.first
    }

    pub fn last(&self) -> u32 {
        self.last
    }
}

impl TryFrom<String> for Citation {
    type Error = &'static str;
    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::new(&text).ok_or("invalid citation")
    }
}

impl From<Citation> for String {
    fn from(citation: Citation) -> String {
        citation.text
    }
}

impl fmt::Debug for Citation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Citation({}-{})", self.first, self.last)
    }
}

/// A factual statement and where it comes from. Also the shape of an exception,
/// which limits a finding.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub claim: String,
    /// Never empty in a parsed record.
    pub evidence: Vec<Citation>,
}

impl fmt::Debug for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Finding(<{} citations>)", self.evidence.len())
    }
}

/// What the model says about an action. It is a claim: only a trusted receipt
/// with the same ID, target and state backs it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionClaim {
    /// The call ID.
    pub action: NativeActionId,
    pub target: String,
    pub state: ActionState,
}

impl fmt::Debug for ActionClaim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ActionClaim({:?})", self.state)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionV1 {
    pub version: String,
    pub task: Task,
    pub status: Status,
    pub findings: Vec<Finding>,
    pub exceptions: Vec<Finding>,
    /// Advice. Never evidence that anything was done.
    pub recommendations: Vec<String>,
    pub actions_taken: Vec<ActionClaim>,
    pub unknowns: Vec<String>,
    /// `ref` is a source alias of the run.
    pub needs_context: Vec<ContextRef>,
    pub artifacts: Vec<ArtifactLink>,
}

impl fmt::Debug for DecisionV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecisionV1")
            .field("task", &self.task)
            .field("status", &self.status)
            .field("findings", &self.findings.len())
            .field("artifacts", &self.artifacts.len())
            .finish_non_exhaustive()
    }
}

/// Why a record is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Reason {
    TooLarge,
    /// Not JSON, or a key appears twice.
    Malformed,
    UnsupportedVersion,
    /// An object has a field the contract does not. Its name is not repeated.
    UnknownField,
    Missing,
    WrongType,
    UnknownValue,
    /// Blank, too long or not of the required form.
    Invalid,
    TooMany,
    EmptyEvidence,
    /// The task's profile does not allow this status.
    StatusNotAllowed,
    /// The status may not follow the previous one.
    Transition,
    /// A field this status needs is empty.
    Required,
    /// A field this status may not fill is filled.
    Forbidden,
    /// No source of this run has this alias, revision or these lines.
    UnresolvedSource,
    /// No trusted receipt has this ID, target and state.
    UnprovenAction,
    /// No trusted change followed by a trusted successful check.
    Unverified,
    /// Absent, foreign or not as stored.
    UnavailableArtifact,
    /// An artifact's bytes are repeated in the commentary.
    ArtifactInProse,
    /// The cited lines do not have this number.
    Number,
    /// The cited lines have the number with another unit.
    Unit,
    /// A cited line says the opposite.
    Polarity,
    /// A name the claim is about is not in the cited lines.
    Subject,
    /// The model declined.
    Refused,
    /// The output or context limit cut the answer.
    Truncated,
    /// The response or the model did not finish.
    Incomplete,
    /// The model asked for a tool.
    NativeAction,
    /// The model asked for content that was not sent.
    MissingContext,
}

/// A field path made of contract names and indexes, and a reason. Never content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DecisionError {
    pub path: String,
    pub reason: Reason,
}

impl DecisionError {
    pub(crate) fn new(path: impl Into<String>, reason: Reason) -> Self {
        Self {
            path: path.into(),
            reason,
        }
    }
}

impl fmt::Display for DecisionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = if self.path.is_empty() {
            "record"
        } else {
            &self.path
        };
        write!(f, "{path}: {:?}", self.reason)
    }
}

impl std::error::Error for DecisionError {}

type Checked<T = ()> = Result<T, DecisionError>;

fn refuse<T>(path: &str, reason: Reason) -> Checked<T> {
    Err(DecisionError::new(path, reason))
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.into()
    } else {
        format!("{path}.{key}")
    }
}

/// An object with every key of `required` and no key outside both lists.
fn object<'a>(
    value: &'a Value,
    path: &str,
    required: &[&str],
    optional: &[&str],
) -> Checked<&'a Map<String, Value>> {
    let Some(map) = value.as_object() else {
        return refuse(path, Reason::WrongType);
    };
    let known = |key: &str| required.contains(&key) || optional.contains(&key);
    if !map.keys().all(|key| known(key)) {
        return refuse(path, Reason::UnknownField);
    }
    match required.iter().find(|key| !map.contains_key(**key)) {
        Some(key) => refuse(&join(path, key), Reason::Missing),
        None => Ok(map),
    }
}

/// Every item of the array at `key`, with its path.
fn items(
    map: &Map<String, Value>,
    path: &str,
    key: &str,
    max: usize,
    mut item: impl FnMut(&Value, &str) -> Checked,
) -> Checked {
    let path = join(path, key);
    let Some(list) = map[key].as_array() else {
        return refuse(&path, Reason::WrongType);
    };
    if list.len() > max {
        return refuse(&path, Reason::TooMany);
    }
    for (at, value) in list.iter().enumerate() {
        item(value, &format!("{path}[{at}]"))?;
    }
    Ok(())
}

fn string<'a>(value: &'a Value, path: &str) -> Checked<&'a str> {
    match value.as_str() {
        Some(text) => Ok(text),
        None => refuse(path, Reason::WrongType),
    }
}

fn valid(passes: bool, path: &str) -> Checked {
    if passes {
        Ok(())
    } else {
        refuse(path, Reason::Invalid)
    }
}

fn prose(value: &Value, path: &str, max: usize) -> Checked {
    let text = string(value, path)?;
    valid(!text.trim().is_empty() && text.chars().count() <= max, path)
}

fn one_of<T: for<'de> Deserialize<'de>>(value: &Value, path: &str) -> Checked {
    string(value, path)?;
    match T::deserialize(value) {
        Ok(_) => Ok(()),
        Err(_) => refuse(path, Reason::UnknownValue),
    }
}

fn finding(value: &Value, path: &str) -> Checked {
    let map = object(value, path, &["claim", "evidence"], &[])?;
    prose(&map["claim"], &join(path, "claim"), MAX_TEXT)?;
    if map["evidence"].as_array().is_some_and(Vec::is_empty) {
        return refuse(&join(path, "evidence"), Reason::EmptyEvidence);
    }
    items(map, path, "evidence", 16, |value, path| {
        valid(Citation::new(string(value, path)?).is_some(), path)
    })
}

fn action(value: &Value, path: &str) -> Checked {
    let map = object(value, path, &["action", "target", "state"], &[])?;
    let at = join(path, "action");
    valid(
        NativeActionId::new(string(&map["action"], &at)?).is_ok(),
        &at,
    )?;
    prose(&map["target"], &join(path, "target"), MAX_TARGET)?;
    one_of::<ActionState>(&map["state"], &join(path, "state"))
}

fn context_ref(value: &Value, path: &str) -> Checked {
    let map = object(value, path, &["ref", "revision"], &["start", "end"])?;
    let at = join(path, "ref");
    valid(is_alias(string(&map["ref"], &at)?), &at)?;
    let revision = map["revision"].as_u64();
    valid(
        revision.is_some_and(|r| u32::try_from(r).is_ok()),
        &join(path, "revision"),
    )?;
    let number = |key| map.get(key).map(Value::as_u64);
    match (number("start"), number("end")) {
        (None, None) => Ok(()),
        (Some(Some(start)), Some(Some(end))) => valid(start < end, &join(path, "end")),
        _ => refuse(&join(path, "start"), Reason::Invalid),
    }
}

fn artifact(value: &Value, path: &str) -> Checked {
    let keys = ["ref", "media_type", "length", "sha256"];
    let map = object(value, path, &keys, &[])?;
    let text = |key| string(&map[key], &join(path, key));
    valid(artifacts::is_handle(text("ref")?), &join(path, "ref"))?;
    let media = text("media_type")?;
    valid(artifacts::is_media_type(media), &join(path, "media_type"))?;
    valid(map["length"].as_u64().is_some(), &join(path, "length"))?;
    valid(artifacts::is_digest(text("sha256")?), &join(path, "sha256"))
}

fn shape(value: &Value) -> Checked {
    if !value.is_object() {
        return refuse("", Reason::WrongType);
    }
    // Before anything else: another major version may have other fields.
    let version = match value.get("version") {
        Some(version) => string(version, "version")?,
        None => return refuse("version", Reason::Missing),
    };
    let minor = |m: &str| (1..=4).contains(&m.len()) && m.bytes().all(|b| b.is_ascii_digit());
    if version != "1" && !version.strip_prefix("1.").is_some_and(minor) {
        return refuse("version", Reason::UnsupportedVersion);
    }
    let fields = [
        "version",
        "task",
        "status",
        "findings",
        "exceptions",
        "recommendations",
        "actions_taken",
        "unknowns",
        "needs_context",
        "artifacts",
    ];
    let map = object(value, "", &fields, &[])?;
    one_of::<Task>(&map["task"], "task")?;
    one_of::<Status>(&map["status"], "status")?;
    items(map, "", "findings", 64, finding)?;
    items(map, "", "exceptions", 32, finding)?;
    let sentence = |value: &Value, path: &str| prose(value, path, MAX_TEXT);
    items(map, "", "recommendations", 32, sentence)?;
    items(map, "", "actions_taken", 32, action)?;
    items(map, "", "unknowns", 32, sentence)?;
    items(map, "", "needs_context", 16, context_ref)?;
    items(map, "", "artifacts", 16, artifact)
}

impl DecisionV1 {
    /// Reads a record: size, version, fields, types and bounds. It says nothing
    /// yet about the task's obligations; that is [`crate::Profile::check`].
    pub fn parse(bytes: &[u8]) -> Result<Self, DecisionError> {
        if bytes.len() > MAX_RECORD_BYTES {
            return refuse("", Reason::TooLarge);
        }
        let malformed = |_| DecisionError::new("", Reason::Malformed);
        shape(&serde_json::from_slice(bytes).map_err(malformed)?)?;
        // Read again from the bytes: a repeated key is an error only here.
        serde_json::from_slice(bytes).map_err(malformed)
    }
}
