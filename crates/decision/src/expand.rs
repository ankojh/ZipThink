//! A longer explanation of a [`ValidatedDecision`], written by a smaller model.
//! This module only builds what that model is sent and reads what it answers;
//! the call is the caller's.
//!
//! The model is given the [`RenderPlan`]'s fields that the destination's
//! [`Allowlist`] permits, and nothing else: no prompt, history, source, source
//! handle or file. Its answer is a [`ProvisionalExpansion`]. Citing a field is
//! not proof that a sentence says what the field says, so nothing here can turn
//! one into text to deliver; only [`crate::verify_render`] can.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

use crate::{
    client::Audience,
    profiles::Slot,
    templates::{Form, LATEST_REVISION, RenderPlan, TemplateId, Value, template},
    validate::{ValidatedDecision, names},
};

/// Change it whenever the instruction or the payload changes.
pub const EXPANSION_PROMPT_VERSION: &str = "expand.2";
/// The most output tokens one expansion may ask for.
pub const EXPANSION_MAX_TOKENS: u64 = 1024;
const PROMPT: &str = include_str!("../../../prompts/expand/expand.2.md");

const MAX_REPLY_BYTES: usize = 16 * 1024;
const MAX_SENTENCES: usize = 64;
const MAX_SENTENCE_BYTES: usize = 1024;
const MAX_CITED: usize = 16;
const MAX_TARGET_WORDS: usize = 400;
/// The ID of the status and its confirmation line.
const STATUS: &str = "status";

/// The fields one destination may be sent, by their record names and `status`.
/// What the main model was allowed to see plays no part.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Allowlist(Option<BTreeSet<String>>);

impl Allowlist {
    pub fn all() -> Self {
        Self(None)
    }

    pub fn only<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        Self(Some(names.into_iter().map(str::to_owned).collect()))
    }

    pub fn allows(&self, name: &str) -> bool {
        self.0.as_ref().is_none_or(|names| names.contains(name))
    }
}

/// Why no request is made. It names a contract field, never content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocked {
    /// The destination may not be sent a field the decision cannot go without.
    FieldDenied(&'static str),
    /// The decision has no template, so it has no fields to send.
    Unrenderable,
}

impl fmt::Display for Blocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FieldDenied(field) => write!(f, "the destination may not be sent {field}"),
            Self::Unrenderable => f.write_str("the decision has no template"),
        }
    }
}

impl std::error::Error for Blocked {}

/// Why a reply is not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rejected {
    Refusal,
    /// It stopped at a token limit.
    Truncated,
    /// It asked to use a tool.
    ToolUse,
    /// It is not one finished message.
    Incomplete,
    /// It is not the JSON asked for, within its bounds.
    Malformed,
    /// A sentence names no field.
    Uncited,
    /// A sentence names a field it was not sent.
    UnknownField,
}

#[derive(Serialize)]
struct Payload<'a> {
    audience: &'static str,
    target_words: usize,
    status: StatusLine,
    fields: Vec<Field<'a>>,
}

#[derive(Serialize)]
struct StatusLine {
    id: &'static str,
    wording: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    confirmation: Option<&'static str>,
}

#[derive(Serialize)]
struct Field<'a> {
    id: &'a str,
    section: &'static str,
    /// Says whether a claim is supported and what became of an action.
    label: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<&'a str>,
    /// Stands for a file or a source, which is never sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    placeholder: Option<String>,
    /// Literals of the text that must not change.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    keep: Vec<&'a str>,
}

/// Names and numbers of a text, as written.
fn literals(text: &str) -> Vec<&str> {
    let mut found: Vec<&str> = names(text).collect();
    let numbered = text
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| ".,;:!?()\"'".contains(c)))
        .filter(|word| word.bytes().any(|b| b.is_ascii_digit()));
    found.extend(numbered);
    let mut seen = BTreeSet::new();
    found.retain(|literal| seen.insert(*literal));
    found
}

/// One expansion to ask for. Only [`ExpansionRequest::new`] makes one.
#[derive(Clone)]
pub struct ExpansionRequest {
    user: String,
    ids: BTreeSet<String>,
}

impl fmt::Debug for ExpansionRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ExpansionRequest({} fields)", self.ids.len())
    }
}

impl ExpansionRequest {
    /// The permitted fields of a decision. Nothing is made if the destination
    /// is denied the status, a field its profile requires, or the exceptions of
    /// a claim it would be sent.
    pub fn new(decision: &ValidatedDecision, allowed: &Allowlist) -> Result<Self, Blocked> {
        let id = TemplateId {
            form: Form::Short,
            revision: LATEST_REVISION,
        };
        let plan = template(decision.task(), id)
            .and_then(|template| RenderPlan::new(decision, &template).ok())
            .ok_or(Blocked::Unrenderable)?;
        let rule = decision.obligations().ok_or(Blocked::Unrenderable)?;
        if !allowed.allows(STATUS) {
            return Err(Blocked::FieldDenied(STATUS));
        }
        let mut filled: BTreeMap<Slot, usize> = BTreeMap::new();
        for section in plan.sections() {
            *filled.entry(section.heading().part.slot()).or_default() += section.items().len();
        }
        let denied = |slot: &Slot| filled.contains_key(slot) && !allowed.allows(slot.field());
        if let Some(slot) = rule.require.iter().find(|slot| denied(slot)) {
            return Err(Blocked::FieldDenied(slot.field()));
        }
        // One of these must be there, so one must be left.
        let any = rule.require_any.iter();
        let any: Vec<&Slot> = any.filter(|slot| filled.contains_key(slot)).collect();
        if let Some(slot) = any.first()
            && any.iter().all(|slot| denied(slot))
        {
            return Err(Blocked::FieldDenied(slot.field()));
        }
        // A claim sent without its limit would read as unlimited.
        if filled.contains_key(&Slot::Findings)
            && allowed.allows(Slot::Findings.field())
            && denied(&Slot::Exceptions)
        {
            return Err(Blocked::FieldDenied(Slot::Exceptions.field()));
        }

        let mut ids = BTreeSet::from([STATUS.to_owned()]);
        let mut fields = Vec::new();
        for section in plan.sections() {
            let slot = section.heading().part.slot();
            if !allowed.allows(slot.field()) {
                continue;
            }
            for (at, item) in section.items().iter().enumerate() {
                let (text, placeholder) = match item.value() {
                    Value::Text(text) => (Some(text.as_str()), None),
                    Value::Context { .. } => (None, Some(format!("[context {}]", at + 1))),
                    Value::Artifact(_) => (None, Some(format!("[attachment {}]", at + 1))),
                };
                ids.insert(item.field().to_owned());
                fields.push(Field {
                    id: item.field(),
                    section: slot.field(),
                    label: item.wording(),
                    text,
                    placeholder,
                    keep: text.map(literals).unwrap_or_default(),
                });
            }
        }
        let words: usize = fields
            .iter()
            .filter_map(|field| field.text)
            .map(|text| text.split_whitespace().count())
            .sum();
        let payload = Payload {
            audience: match plan.audience() {
                Audience::Human => "human",
                Audience::Agent => "agent",
            },
            target_words: (words * 2 + 30).min(MAX_TARGET_WORDS),
            status: StatusLine {
                id: STATUS,
                wording: plan.status_wording(),
                confirmation: plan.confirmation_wording(),
            },
            fields,
        };
        let user = serde_json::to_string(&payload).map_err(|_| Blocked::Unrenderable)?;
        Ok(Self { user, ids })
    }

    /// The instruction.
    pub fn system(&self) -> &'static str {
        PROMPT
    }

    /// The one user message: the permitted fields as JSON. It is content.
    pub fn user(&self) -> &str {
        &self.user
    }

    /// The IDs a sentence may cite.
    pub fn field_ids(&self) -> impl Iterator<Item = &str> {
        self.ids.iter().map(String::as_str)
    }

    /// Reads the body of one Messages response to this request. Nothing is
    /// repaired.
    pub fn parse(&self, body: &[u8]) -> Result<ProvisionalExpansion, Rejected> {
        #[derive(Deserialize)]
        struct Message<'a> {
            #[serde(borrow)]
            content: Vec<&'a RawValue>,
            stop_reason: Option<String>,
        }
        #[derive(Deserialize)]
        struct Block {
            #[serde(rename = "type")]
            kind: String,
            text: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Reply {
            sentences: Vec<Sentence>,
        }

        let message: Message<'_> =
            serde_json::from_slice(body).map_err(|_| Rejected::Incomplete)?;
        match message.stop_reason.as_deref() {
            Some("end_turn" | "stop_sequence") => {}
            Some("refusal") => return Err(Rejected::Refusal),
            Some("max_tokens" | "model_context_window_exceeded") => {
                return Err(Rejected::Truncated);
            }
            Some("tool_use") => return Err(Rejected::ToolUse),
            _ => return Err(Rejected::Incomplete),
        }
        let mut text = None;
        for block in &message.content {
            let block: Block =
                serde_json::from_str(block.get()).map_err(|_| Rejected::Malformed)?;
            match block.kind.as_str() {
                "thinking" | "redacted_thinking" => {}
                "text" if text.is_none() => text = Some(block.text.ok_or(Rejected::Malformed)?),
                kind if kind.ends_with("tool_use") => return Err(Rejected::ToolUse),
                _ => return Err(Rejected::Malformed),
            }
        }
        let text = text.ok_or(Rejected::Malformed)?;
        if text.len() > MAX_REPLY_BYTES {
            return Err(Rejected::Malformed);
        }
        let reply: Reply = serde_json::from_str(&text).map_err(|_| Rejected::Malformed)?;
        if !(1..=MAX_SENTENCES).contains(&reply.sentences.len()) {
            return Err(Rejected::Malformed);
        }
        for sentence in &reply.sentences {
            let text = &sentence.text;
            if text.trim().is_empty()
                || text.len() > MAX_SENTENCE_BYTES
                || text.chars().any(char::is_control)
                || sentence.field_ids.len() > MAX_CITED
            {
                return Err(Rejected::Malformed);
            }
            if sentence.field_ids.is_empty() {
                return Err(Rejected::Uncited);
            }
            if !sentence.field_ids.iter().all(|id| self.ids.contains(id)) {
                return Err(Rejected::UnknownField);
            }
        }
        Ok(ProvisionalExpansion {
            sentences: reply.sentences,
        })
    }
}

/// One sentence of an expansion and the fields it says it rests on.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sentence {
    pub(crate) text: String,
    pub(crate) field_ids: Vec<String>,
}

/// **Provisional.** A well-formed reply that nothing has compared with the
/// decision: a sentence may cite a real field and say something else. It has no
/// public way to its text, is not serializable and is never delivered or
/// scored. Only a check in this crate may read it and approve it.
///
/// ```compile_fail
/// fn text(of: &zipthink_decision::ProvisionalExpansion) -> &str {
///     &of.sentences[0].text
/// }
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct ProvisionalExpansion {
    sentences: Vec<Sentence>,
}

impl fmt::Debug for ProvisionalExpansion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ProvisionalExpansion({} sentences)",
            self.sentences.len()
        )
    }
}

impl ProvisionalExpansion {
    /// For the fidelity check.
    pub(crate) fn sentences(&self) -> &[Sentence] {
        &self.sentences
    }

    /// Says which expansion this was, without its text.
    pub fn digest(&self) -> String {
        let mut hash = Sha256::new();
        let part = |hash: &mut Sha256, text: &str| {
            hash.update((text.len() as u64).to_be_bytes());
            hash.update(text.as_bytes());
        };
        for sentence in &self.sentences {
            part(&mut hash, &sentence.text);
            hash.update((sentence.field_ids.len() as u64).to_be_bytes());
            for id in &sentence.field_ids {
                part(&mut hash, id);
            }
        }
        hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }
}
