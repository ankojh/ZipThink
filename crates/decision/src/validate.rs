//! The ordered checks that turn a reply into a [`ValidatedDecision`], and what
//! kind of failure stops one.
//!
//! Code can refute a claim: a number, unit or name its cited lines do not have,
//! or a cited line that says the opposite. It cannot prove prose. A claim is
//! [`Support::Supported`] only if it is a whole sentence of the cited lines
//! with no condition or exception beside it; anything else that is not refuted
//! is [`Support::Uncertain`], which is not verified and not false.
//!
//! The order is: how the call ended; the record's shape; what it states
//! (actions, sources, claims, verification); then the profile's obligations.
//! Unsupported content is found before a shape error is reported, so that it
//! is never sent to repair. No error holds record or evidence text.

use std::{collections::BTreeMap, collections::HashSet, fmt};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use zipthink_core::ContextRef;

use sha2::{Digest, Sha256};

use crate::{
    evidence::{ActionKind, EvidenceText, Grounds, cited, wanted},
    generate::{MissingContext, Outcome},
    profiles::{Profile, Slot, StatusRule},
    types::{
        ActionClaim, Citation, DecisionError, DecisionV1, Finding, MAX_RECORD_BYTES, Reason,
        Status, Task,
    },
};

/// Most cited text one claim is compared with. A claim citing more is
/// uncertain.
const MAX_CITED_BYTES: usize = 64 * 1024;
/// Most names of one claim that are looked up.
const MAX_NAMES: usize = 32;

/// What may be done about a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    /// Only the format is wrong: one repair may be tried.
    Repairable,
    /// The model needs content that was not sent.
    MissingContext,
    /// It states something its sources or receipts do not support.
    Rejected,
    /// Refused, cut short, unfinished or asking for a tool.
    Terminal,
}

/// The stage that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    Terminal,
    Schema,
    Source,
    Subject,
    Numeric,
    Polarity,
    Action,
    Profile,
}

pub struct ValidationFailure {
    pub class: FailureClass,
    pub check: Check,
    /// A field path and a reason, never content.
    pub error: DecisionError,
    /// Set for [`FailureClass::MissingContext`] from the model's request.
    pub missing: Option<MissingContext>,
    /// The rejected reply of a repairable failure.
    invalid: Option<Vec<u8>>,
}

impl ValidationFailure {
    pub(crate) fn invalid_record(&self) -> Option<&[u8]> {
        self.invalid
            .as_deref()
            .filter(|record| record.len() <= MAX_RECORD_BYTES)
    }
}

impl fmt::Debug for ValidationFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}({:?}, {})", self.class, self.check, self.error)
    }
}

/// What the rules establish about one claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    /// The cited lines say it, in these words.
    Supported,
    /// Neither shown nor refuted. Never to be presented as verified.
    Uncertain,
}

/// A record that passed every check. Only [`validate`] makes one.
///
/// ```compile_fail
/// fn read(bytes: &[u8]) -> zipthink_decision::ValidatedDecision {
///     serde_json::from_slice(bytes).unwrap()
/// }
/// ```
pub struct ValidatedDecision {
    profile: &'static Profile,
    record: DecisionV1,
    findings: Vec<Support>,
    exceptions: Vec<Support>,
    revisions: BTreeMap<String, u32>,
    /// What each action did, by its trusted receipt.
    kinds: Vec<ActionKind>,
}

impl fmt::Debug for ValidatedDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidatedDecision")
            .field("task", &self.record.task)
            .field("status", &self.status())
            .field("findings", &self.record.findings.len())
            .finish_non_exhaustive()
    }
}

impl ValidatedDecision {
    pub fn profile(&self) -> &'static Profile {
        self.profile
    }

    pub fn task(&self) -> Task {
        self.record.task
    }

    /// The status a reader may be told. A record that calls itself verified
    /// while a claim is not supported is only uncertain.
    pub fn status(&self) -> Status {
        match self.record.status {
            Status::Verified if !self.fully_supported() => Status::Uncertain,
            status => status,
        }
    }

    /// Whether every finding and exception is [`Support::Supported`].
    pub fn fully_supported(&self) -> bool {
        let mut all = self.findings.iter().chain(&self.exceptions);
        all.all(|support| *support == Support::Supported)
    }

    pub fn findings(&self) -> impl Iterator<Item = (&Finding, Support)> {
        self.record
            .findings
            .iter()
            .zip(self.findings.iter().copied())
    }

    pub fn exceptions(&self) -> impl Iterator<Item = (&Finding, Support)> {
        let support = self.exceptions.iter().copied();
        self.record.exceptions.iter().zip(support)
    }

    /// The kind the trusted executor gave the action at `at`.
    pub(crate) fn action_kind(&self, at: usize) -> Option<ActionKind> {
        self.kinds.get(at).copied()
    }

    /// Advice. No claim check applies to it.
    pub fn recommendations(&self) -> &[String] {
        &self.record.recommendations
    }

    /// Each is backed by a trusted receipt with the same target and state.
    pub fn actions_taken(&self) -> &[ActionClaim] {
        &self.record.actions_taken
    }

    pub fn unknowns(&self) -> &[String] {
        &self.record.unknowns
    }

    pub fn artifacts(&self) -> &[crate::ArtifactLink] {
        &self.record.artifacts
    }

    /// Empty for every decision [`validate`] makes today: a reply that asks for
    /// context is a [`FailureClass::MissingContext`] failure.
    pub fn needs_context(&self) -> &[ContextRef] {
        &self.record.needs_context
    }

    /// The obligations the record was checked against: those of the status it
    /// stated, which [`ValidatedDecision::status`] may have lowered.
    pub(crate) fn obligations(&self) -> Option<&'static StatusRule> {
        self.profile.rule(self.record.status)
    }

    /// Says which decision this is, without its content: the record, what each
    /// claim is supported by and the sources' revisions.
    pub fn digest(&self) -> String {
        let support = self.findings.iter().chain(&self.exceptions);
        let support: Vec<bool> = support.map(|s| *s == Support::Supported).collect();
        let whole = serde_json::to_vec(&(&self.record, support, &self.revisions));
        let hash = Sha256::digest(whole.unwrap_or_default());
        hash.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The revision of each cited source that the claims were checked against.
    pub fn revisions(&self) -> &BTreeMap<String, u32> {
        &self.revisions
    }
}

fn failure(class: FailureClass, check: Check, error: DecisionError) -> ValidationFailure {
    ValidationFailure {
        class,
        check,
        error,
        missing: None,
        invalid: None,
    }
}

fn rejected(check: Check, path: impl Into<String>, reason: Reason) -> ValidationFailure {
    failure(
        FailureClass::Rejected,
        check,
        DecisionError::new(path, reason),
    )
}

fn terminal(reason: Reason) -> ValidationFailure {
    let error = DecisionError::new("", reason);
    failure(FailureClass::Terminal, Check::Terminal, error)
}

/// Checks how one call ended. `grounds` and `evidence` come from the server:
/// the run's sources, trusted receipts and stored artifacts.
pub fn validate(
    outcome: Outcome,
    grounds: &Grounds<'_>,
    evidence: &dyn EvidenceText,
) -> Result<ValidatedDecision, ValidationFailure> {
    let candidate = match outcome {
        Outcome::Candidate(candidate) => candidate,
        Outcome::MissingContext(missing) => {
            let error = DecisionError::new("needs_context", Reason::MissingContext);
            let mut found = failure(FailureClass::MissingContext, Check::Source, error);
            found.missing = Some(missing);
            return Err(found);
        }
        Outcome::Refusal => return Err(terminal(Reason::Refused)),
        Outcome::Limit => return Err(terminal(Reason::Truncated)),
        Outcome::Incomplete => return Err(terminal(Reason::Incomplete)),
        Outcome::NativeAction => return Err(terminal(Reason::NativeAction)),
        Outcome::Malformed(found) => {
            return Err(malformed(found.error, found.text, grounds, evidence));
        }
    };
    let (profile, record) = (candidate.profile, candidate.record);
    // A record that declines is not sent to be written again.
    let repairable = |check, error: DecisionError| {
        if record.status == Status::Refused {
            return terminal(Reason::Refused);
        }
        let mut found = failure(FailureClass::Repairable, check, error);
        found.invalid = Some(candidate.bytes.clone());
        found
    };

    let mut kinds = Vec::new();
    for (at, claim) in record.actions_taken.iter().enumerate() {
        let Some(receipt) = grounds.receipts.backing(claim) else {
            let path = format!("actions_taken[{at}]");
            return Err(rejected(Check::Action, path, Reason::UnprovenAction));
        };
        kinds.push(receipt.kind);
    }
    let source = |error| failure(FailureClass::Rejected, Check::Source, error);
    cited("findings", &record.findings, grounds.sources).map_err(source)?;
    cited("exceptions", &record.exceptions, grounds.sources).map_err(source)?;
    wanted(&record.needs_context, grounds.sources).map_err(source)?;

    let mut revisions = BTreeMap::new();
    let findings = claims(
        "findings",
        &record.findings,
        grounds,
        evidence,
        &mut revisions,
    )?;
    let exceptions = claims(
        "exceptions",
        &record.exceptions,
        grounds,
        evidence,
        &mut revisions,
    )?;
    let acted = record
        .actions_taken
        .iter()
        .any(|a| a.state == zipthink_core::ActionState::Confirmed);
    let advice = [
        ("recommendations", &record.recommendations),
        ("unknowns", &record.unknowns),
    ];
    for (field, texts) in advice {
        if let Some(at) = texts.iter().position(|t| !acted && says_it_acted(t)) {
            let path = format!("{field}[{at}]");
            return Err(rejected(Check::Action, path, Reason::UnprovenAction));
        }
    }
    let verification = profile.rule(record.status).is_some_and(|r| r.verification);
    if verification && !grounds.receipts.verifies(&record.actions_taken) {
        let path = Slot::ActionsTaken.field();
        return Err(rejected(Check::Action, path, Reason::Unverified));
    }

    if let Err(error) = profile.check(&record, grounds) {
        return Err(match error.reason {
            Reason::UnavailableArtifact => failure(FailureClass::Rejected, Check::Source, error),
            _ => repairable(Check::Profile, error),
        });
    }
    Ok(ValidatedDecision {
        profile,
        record,
        findings,
        exceptions,
        revisions,
        kinds,
    })
}

/// A reply that is not the record. What can still be read of it is checked, so
/// that an unsupported statement is not repaired into shape.
fn malformed(
    error: DecisionError,
    text: Option<Vec<u8>>,
    grounds: &Grounds<'_>,
    evidence: &dyn EvidenceText,
) -> ValidationFailure {
    let Some(text) = text else {
        return failure(FailureClass::Terminal, Check::Schema, error);
    };
    if error.reason == Reason::UnresolvedSource {
        return failure(FailureClass::Rejected, Check::Source, error);
    }
    if let Ok(value) = serde_json::from_slice::<Value>(&text) {
        if value["status"] == "refused" {
            return terminal(Reason::Refused);
        }
        let list = |key: &str| value[key].as_array().into_iter().flatten().enumerate();
        for (at, item) in list("actions_taken") {
            let backed = serde_json::from_value::<ActionClaim>(item.clone())
                .ok()
                .map(|claim| grounds.receipts.backing(&claim).is_some());
            let ended = item["state"] == "confirmed" || item["state"] == "failed";
            if backed == Some(false) || (backed.is_none() && ended) {
                let path = format!("actions_taken[{at}]");
                return rejected(Check::Action, path, Reason::UnprovenAction);
            }
        }
        for field in ["findings", "exceptions"] {
            for (at, item) in list(field).take(64) {
                let Ok(finding) = serde_json::from_value::<Finding>(item.clone()) else {
                    continue;
                };
                let path = format!("{field}[{at}]");
                let mut revisions = BTreeMap::new();
                if let Err((check, reason)) = claim(&finding, grounds, evidence, &mut revisions) {
                    return rejected(check, path, reason);
                }
            }
        }
    }
    let mut found = failure(FailureClass::Repairable, Check::Schema, error);
    found.invalid = Some(text);
    found
}

fn claims(
    field: &str,
    findings: &[Finding],
    grounds: &Grounds<'_>,
    evidence: &dyn EvidenceText,
    revisions: &mut BTreeMap<String, u32>,
) -> Result<Vec<Support>, ValidationFailure> {
    findings
        .iter()
        .enumerate()
        .map(|(at, finding)| {
            claim(finding, grounds, evidence, revisions)
                .map_err(|(check, reason)| rejected(check, format!("{field}[{at}]"), reason))
        })
        .collect()
}

/// The cited lines, and the line on each side of every citation.
#[derive(Default)]
struct Cited {
    /// The cited lines alone, which refutation reads.
    text: String,
    /// Per citation, the sentences with their surroundings, and which of them
    /// are cited.
    passages: Vec<Vec<(String, bool)>>,
}

/// `None` if a source cannot be read. `Some(None)` if there is too much.
fn read(
    citations: &[Citation],
    grounds: &Grounds<'_>,
    evidence: &dyn EvidenceText,
    revisions: &mut BTreeMap<String, u32>,
) -> Option<Option<Cited>> {
    let mut found = Cited::default();
    let mut seen = HashSet::new();
    for citation in citations {
        let source = grounds.sources.resolve(citation.alias())?;
        let lines = |first, last| evidence.lines(citation.alias(), source.revision, first, last);
        let text = lines(citation.first(), citation.last())?;
        revisions.insert(citation.alias().into(), source.revision);
        if !seen.insert(citation.as_str()) {
            continue;
        }
        if found.text.len() + text.len() > MAX_CITED_BYTES {
            return Some(None);
        }
        let mut passage = Vec::new();
        if citation.first() > 1 {
            let line = lines(citation.first() - 1, citation.first() - 1)?;
            passage.extend(sentences(&line).map(|s| (s.to_owned(), false)));
        }
        for line in text.split('\n') {
            passage.extend(sentences(line).map(|s| (s.to_owned(), true)));
        }
        if citation.last() < source.lines {
            let line = lines(citation.last() + 1, citation.last() + 1)?;
            passage.extend(sentences(&line).map(|s| (s.to_owned(), false)));
        }
        found.text.push_str(&text);
        found.text.push('\n');
        found.passages.push(passage);
    }
    Some(Some(found))
}

fn claim(
    finding: &Finding,
    grounds: &Grounds<'_>,
    evidence: &dyn EvidenceText,
    revisions: &mut BTreeMap<String, u32>,
) -> Result<Support, (Check, Reason)> {
    let unresolved = (Check::Source, Reason::UnresolvedSource);
    let Some(found) = read(&finding.evidence, grounds, evidence, revisions).ok_or(unresolved)?
    else {
        return Ok(Support::Uncertain);
    };
    if quoted(&finding.claim, &found) {
        return Ok(Support::Supported);
    }
    if says_it_acted(&finding.claim) {
        return Err((Check::Action, Reason::UnprovenAction));
    }
    let mut names = names(&finding.claim).take(MAX_NAMES);
    if !names.all(|name| contains_name(&found.text, name)) {
        return Err((Check::Subject, Reason::Subject));
    }
    numbers(&finding.claim, &found.text).map_err(|reason| (Check::Numeric, reason))?;
    if opposed(&finding.claim, &found) {
        return Err((Check::Polarity, Reason::Polarity));
    }
    Ok(Support::Uncertain)
}

// Sentences. The rules of `zipthink_context::protect` decide what an edit must
// keep and are private to that crate, which this one does not depend on; these
// are the few a quotation needs, and English only.

fn sentences(line: &str) -> impl Iterator<Item = &str> {
    line.split_inclusive(". ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// A sentence's words after any log level, tag or time.
fn words(sentence: &str) -> impl Iterator<Item = &str> {
    let prefix = |word: &str| {
        let level = [
            "TRACE", "DEBUG", "INFO", "NOTICE", "WARN", "WARNING", "ERROR", "FATAL",
        ];
        level.contains(&word.trim_end_matches(':'))
            || (word.starts_with('[') && word.ends_with(']'))
            || (word.starts_with(|c: char| c.is_ascii_digit()) && word.contains([':', '-']))
    };
    sentence.split_whitespace().skip_while(move |w| prefix(w))
}

/// A sentence without a log prefix, its closing mark or a capital start.
fn plain(sentence: &str) -> String {
    let mut words = words(sentence);
    let mut text = String::new();
    if let Some(first) = words.next() {
        let mut chars = first.chars();
        // Only a plain capitalized word; a name keeps its case.
        match chars.next() {
            Some(c) if chars.clone().all(|c| c.is_ascii_lowercase()) => {
                text.push(c.to_ascii_lowercase());
                text.extend(chars);
            }
            _ => text.push_str(first),
        }
    }
    for word in words {
        text.push(' ');
        text.push_str(word);
    }
    let end = text.trim_end_matches(['.', '!', ';', ',']).len();
    text.truncate(end);
    text
}

/// Whether the sentence after this one still belongs to it.
fn leads_on(sentence: &str) -> bool {
    let last = sentence.split_whitespace().next_back().unwrap_or_default();
    let word = last.to_ascii_lowercase();
    sentence.ends_with([':', ',', '-', '(', '?'])
        || [
            "if", "unless", "not", "no", "that", "whether", "when", "and", "or", "but", "only",
            "until", "while", "the", "a", "an", "of", "to",
        ]
        .contains(&word.as_str())
}

/// Whether this sentence limits the one before it.
fn limits(sentence: &str) -> bool {
    let first = words(sentence).next().unwrap_or_default();
    let word = first
        .trim_matches(|c: char| !c.is_ascii_alphabetic())
        .to_ascii_lowercase();
    first.starts_with(|c: char| c.is_ascii_lowercase())
        || [
            "but",
            "however",
            "only",
            "except",
            "unless",
            "although",
            "though",
            "yet",
            "if",
            "otherwise",
            "provided",
        ]
        .contains(&word.as_str())
}

/// Whether the claim is a whole cited sentence that stands on its own.
fn quoted(claim: &str, found: &Cited) -> bool {
    let claim = plain(claim.trim());
    !claim.is_empty()
        && found.passages.iter().any(|passage| {
            passage
                .iter()
                .enumerate()
                .any(|(at, (sentence, is_cited))| {
                    *is_cited
                        && plain(sentence) == claim
                        && (at == 0 || !leads_on(&passage[at - 1].0))
                        && !leads_on(sentence)
                        && passage.get(at + 1).is_none_or(|(next, _)| !limits(next))
                })
        })
}

// Names.

fn trimmed(word: &str) -> &str {
    word.trim_matches(|c: char| ".,;:!?()[]{}\"'`<>".contains(c))
}

/// The words of a claim that can only be a name of something: code, paths and
/// the like.
pub(crate) fn names(claim: &str) -> impl Iterator<Item = &str> {
    claim.split_whitespace().map(trimmed).filter(|word| {
        let bytes = word.as_bytes();
        let starts = bytes.first().is_some_and(u8::is_ascii_alphabetic);
        let dotted = word.len() > 3
            && bytes.windows(3).any(|w| {
                w[1] == b'.' && w[0].is_ascii_alphanumeric() && w[2].is_ascii_alphabetic()
            });
        word.contains('_')
            || word.contains("::")
            || (word.contains('/') && word.len() > 4 && !word.eq_ignore_ascii_case("and/or"))
            || dotted
            || (starts && bytes.iter().any(u8::is_ascii_digit))
            || bytes
                .windows(2)
                .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
    })
}

pub(crate) fn contains_name(text: &str, name: &str) -> bool {
    let inside = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(name).any(|(at, _)| {
        !text[..at].chars().next_back().is_some_and(inside)
            && !text[at + name.len()..].chars().next().is_some_and(inside)
    })
}

// Quantities, compared exactly in integers.

struct Quantity {
    /// The number as written, without separators or idle zeros.
    number: String,
    /// The unit's dimension and the number in its base unit.
    unit: Option<(&'static str, String)>,
}

/// The dimension of a unit and how many base units it is.
fn unit(word: &str) -> Option<(&'static str, u128)> {
    const SECOND: u128 = 1_000_000_000;
    Some(match word {
        "ns" => ("time", 1),
        "us" | "µs" => ("time", 1_000),
        "ms" | "millisecond" | "milliseconds" => ("time", 1_000_000),
        "s" | "sec" | "secs" | "second" | "seconds" => ("time", SECOND),
        "min" | "mins" | "minute" | "minutes" => ("time", 60 * SECOND),
        "h" | "hr" | "hrs" | "hour" | "hours" => ("time", 3_600 * SECOND),
        "day" | "days" => ("time", 86_400 * SECOND),
        "B" | "byte" | "bytes" => ("size", 1),
        "kB" | "KB" => ("size", 1_000),
        "MB" => ("size", 1_000_000),
        "GB" => ("size", 1_000_000_000),
        "KiB" => ("size", 1 << 10),
        "MiB" => ("size", 1 << 20),
        "GiB" => ("size", 1 << 30),
        "%" | "percent" => ("percent", 1),
        _ => return None,
    })
}

/// `digits` with `decimals` places, times `factor`, written one way only.
fn scaled(digits: &str, decimals: usize, factor: u128) -> Option<String> {
    let mut value = digits.parse::<u128>().ok()?.checked_mul(factor)?;
    let mut places = decimals;
    while places > 0 && value % 10 == 0 {
        value /= 10;
        places -= 1;
    }
    Some(format!("{value}e-{places}"))
}

/// Every number of `text` that is not part of a name, in one pass.
fn quantities(text: &str) -> Vec<Quantity> {
    let bytes = text.as_bytes();
    let digit = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_digit);
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if !bytes[at].is_ascii_digit() {
            at += 1;
            continue;
        }
        let before = text[..at].chars().next_back();
        let in_name = before.is_some_and(|c| c.is_alphanumeric() || c == '_');
        let negative = before == Some('-')
            && text[..at - 1]
                .chars()
                .next_back()
                .is_none_or(|c| c.is_whitespace() || c == '(' || c == '=');
        let start = at;
        while digit(at) {
            at += 1;
        }
        let mut digits = text[start..at].to_owned();
        // Thousands separators: up to three digits, then groups of three.
        let grouped = at - start <= 3;
        while grouped
            && bytes.get(at) == Some(&b',')
            && (1..=3).all(|n| digit(at + n))
            && !digit(at + 4)
        {
            digits.push_str(&text[at + 1..at + 4]);
            at += 4;
        }
        let mut decimals = 0;
        if bytes.get(at) == Some(&b'.') && digit(at + 1) {
            at += 1;
            while digit(at) {
                digits.push(char::from(bytes[at]));
                decimals += 1;
                at += 1;
            }
        }
        // A version or a clock time is one literal.
        let mut literal = false;
        while matches!(bytes.get(at), Some(b'.' | b':')) && digit(at + 1) {
            literal = true;
            at += 1;
            while digit(at) {
                at += 1;
            }
        }
        if in_name {
            continue;
        }
        if literal {
            let number = text[start..at].to_owned();
            found.push(Quantity { number, unit: None });
            continue;
        }
        let rest = &text[at..];
        let attached = rest.starts_with(|c: char| c.is_alphabetic() || c == '%');
        let apart = rest.strip_prefix([' ', '-']).unwrap_or(rest);
        let word: String = match rest.starts_with('%') {
            true => "%".into(),
            false => apart.chars().take_while(|c| c.is_alphabetic()).collect(),
        };
        let number = scaled(&digits, decimals, 1).unwrap_or_else(|| digits.clone());
        let sign = if negative { "-" } else { "" };
        let measured = match unit(&word) {
            Some((dimension, factor)) => {
                let base = scaled(&digits, decimals, factor)
                    .unwrap_or_else(|| format!("{digits}/{decimals}{word}"));
                Some((dimension, format!("{sign}{base}")))
            }
            // An unknown suffix is its own unit.
            None if attached => Some(("other", format!("{sign}{number}{word}"))),
            None => None,
        };
        found.push(Quantity {
            number: format!("{sign}{number}"),
            unit: measured,
        });
    }
    found
}

/// Refutes a claim whose numbers the cited text does not have.
pub(crate) fn numbers(claim: &str, evidence: &str) -> Result<(), Reason> {
    let wanted = quantities(claim);
    if wanted.is_empty() {
        return Ok(());
    }
    let found = quantities(evidence);
    let numbers: HashSet<&str> = found.iter().map(|q| q.number.as_str()).collect();
    let bare: HashSet<&str> = found
        .iter()
        .filter(|q| q.unit.is_none())
        .map(|q| q.number.as_str())
        .collect();
    let units: HashSet<&(&str, String)> = found.iter().filter_map(|q| q.unit.as_ref()).collect();
    for quantity in &wanted {
        let number = quantity.number.as_str();
        match &quantity.unit {
            Some(unit) if units.contains(unit) || bare.contains(number) => {}
            Some(_) if numbers.contains(number) => return Err(Reason::Unit),
            None if numbers.contains(number) => {}
            _ => return Err(Reason::Number),
        }
    }
    Ok(())
}

// Polarity.

/// The content words of a sentence, and whether it is negated an odd number of
/// times. Opposites count as a word and a negation.
fn stance(sentence: &str) -> (Vec<String>, bool) {
    let mut negated = false;
    let mut words = Vec::new();
    for word in plain(sentence).split_whitespace() {
        let mut word = trimmed(word).to_ascii_lowercase().replace('’', "'");
        if let Some(stem) = word.strip_suffix("n't") {
            negated = !negated;
            word = match stem {
                "ca" => "can".into(),
                "wo" => "will".into(),
                stem => stem.into(),
            };
        }
        let (word, negates) = match word.as_str() {
            "" | "a" | "an" | "the" | "is" | "are" | "was" | "were" | "be" | "been" | "has"
            | "have" | "had" | "do" | "does" | "did" => continue,
            "not" | "no" | "never" => {
                negated = !negated;
                continue;
            }
            "cannot" => ("can", true),
            "disabled" => ("enabled", true),
            "unset" => ("set", true),
            "unavailable" => ("available", true),
            "unsupported" => ("supported", true),
            "invalid" => ("valid", true),
            "pass" | "passes" | "passed" | "succeed" | "succeeds" | "succeeded" => ("pass", false),
            "fail" | "fails" | "failed" => ("pass", true),
            word => (word, false),
        };
        negated ^= negates;
        words.push(word.to_owned());
    }
    (words, negated)
}

/// Whether a cited sentence has the claim's words with the other polarity, and
/// none has them with the same.
fn opposed(claim: &str, found: &Cited) -> bool {
    let (words, negated) = stance(claim);
    if words.len() < 2 {
        return false;
    }
    let mut same = found
        .passages
        .iter()
        .flatten()
        .filter(|(_, is_cited)| *is_cited)
        .map(|(sentence, _)| stance(sentence))
        .filter(|(other, _)| *other == words)
        .peekable();
    same.peek().is_some() && same.all(|(_, other)| other != negated)
}

/// Whether prose says in the first person that something was done. Only a
/// trusted receipt can say so.
fn says_it_acted(text: &str) -> bool {
    let lower = text.to_ascii_lowercase().replace('’', "'");
    let mut words = lower
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
        .peekable();
    while let Some(word) = words.next() {
        if !matches!(word, "i" | "we" | "i've" | "we've") {
            continue;
        }
        let mut perfect = word.ends_with("'ve");
        while let Some(skipped) =
            words.next_if(|w| matches!(*w, "have" | "already" | "also" | "then"))
        {
            perfect |= skipped == "have";
        }
        // "We run" is a habit; "we have run" is an act.
        if perfect && words.peek().is_some_and(|w| matches!(*w, "run" | "rerun")) {
            return true;
        }
        let done = [
            "fixed",
            "ran",
            "reran",
            "updated",
            "changed",
            "applied",
            "deployed",
            "committed",
            "pushed",
            "merged",
            "restarted",
            "installed",
            "removed",
            "added",
            "deleted",
            "verified",
            "tested",
        ];
        if words.peek().is_some_and(|w| done.contains(w)) {
            return true;
        }
    }
    false
}
