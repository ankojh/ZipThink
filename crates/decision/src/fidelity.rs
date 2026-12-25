//! The last step before text may reach a client: is a renderer's expansion
//! accounted for by the decision it explains?
//!
//! **This is not a proof.** Prose cannot be proven, so the rule is narrow and
//! everything else falls back to the template. A sentence passes only if it is
//! the words of one field it cites, unchanged and together, the label that
//! field needs, and a few joining words. Many honest paraphrases fail that.
//! Every field, the status and its confirmation must be said by a passing
//! sentence, and one failed sentence drops the whole expansion.
//!
//! What was done comes from the validated record and the kind its trusted
//! receipts gave each action, never from the expansion. The template is
//! rendered again from the decision and checked too. Only [`verify_render`]
//! makes a [`Delivered`]. Reports hold codes, field IDs and counts, never
//! content. There is no I/O and no model call: a semantic [`Review`] is made by
//! the caller and can only make the result stricter.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::{self, Write},
};

use serde::{Deserialize, Serialize};
use zipthink_core::{ActionState, Usage};

use crate::{
    artifacts::{ArtifactLink, ArtifactScope, Artifacts},
    evidence::ActionKind,
    expand::{ProvisionalExpansion, Sentence},
    profiles::Slot,
    templates::{Template, confirmation, escape_html, escape_text, render_with, status_line},
    types::Citation,
    validate::{Support, ValidatedDecision, contains_name, names, numbers},
};

/// Why something is not accounted for. These are the safe check IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    /// A sentence names a field the decision does not have.
    UnknownField,
    /// A sentence states more than one field.
    Combined,
    /// No passing sentence says the field, the status or its confirmation.
    Missing,
    /// The field's words are not there, unchanged and together.
    Altered,
    /// A number the cited field does not have.
    Number,
    /// A number of the field with another unit.
    Unit,
    /// A name, path, URL or quoted text the field does not have.
    Literal,
    /// A source reference that is not the field's.
    Citation,
    /// A negation added or removed.
    Polarity,
    /// It says something was done or passed that no confirmed action says.
    Completion,
    /// The label that says a claim is unverified, proposed, open and so on is
    /// gone.
    Label,
    /// Words that no field accounts for.
    ExtraAssertion,
    /// Sentences about one field disagree.
    Contradiction,
    /// The semantic review did not say it is supported.
    Review,
    /// The bytes of a linked artifact are not there as recorded.
    Artifact,
    /// The template does not show every mandatory slot exactly once.
    Template,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    VerifiedCandidate,
    CheckedTemplate,
    NoSafeOutput,
}

/// How a claim was looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// There was no expansion to compare.
    NotCompared,
    ExactWords,
    ExactWordsAndReview,
}

/// One semantic judgement of the expansion by an approved judge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Vote {
    Supported,
    Unsupported,
    Unknown,
}

/// The review the caller made, with what it used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    pub vote: Vote,
    pub usage: Usage,
    pub elapsed_ms: u64,
}

/// What became of one claim of the decision: `status` or one record field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FidelityReport {
    pub field: String,
    /// The expansion's sentences that cite it, counted from 0.
    pub sentences: Vec<usize>,
    /// Obligations no sentence kept: [`Check::Missing`], [`Check::Label`].
    pub missing: BTreeSet<Check>,
    /// Words of its sentences that nothing accounts for.
    pub extra_assertions: usize,
    /// Where its sentences differ from it.
    pub mismatches: BTreeSet<Check>,
    pub method: Method,
    /// [`Disposition::VerifiedCandidate`] if this claim passed; the whole
    /// expansion is used only if all did.
    pub disposition: Disposition,
}

/// Text that may be delivered. Only [`verify_render`] makes one.
#[derive(Clone, PartialEq, Eq)]
pub struct Delivered {
    text: String,
    html: String,
    artifact_refs: Vec<ArtifactLink>,
}

impl Delivered {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The same content as safe HTML.
    pub fn html(&self) -> &str {
        &self.html
    }

    /// As in the record. Reading one needs the run's scope.
    pub fn artifact_refs(&self) -> &[ArtifactLink] {
        &self.artifact_refs
    }
}

impl fmt::Debug for Delivered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Delivered(<{} bytes redacted>)", self.text.len())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    VerifiedCandidate(Delivered),
    CheckedTemplate(Delivered),
    NoSafeOutput,
}

impl Output {
    pub fn disposition(&self) -> Disposition {
        match self {
            Self::VerifiedCandidate(_) => Disposition::VerifiedCandidate,
            Self::CheckedTemplate(_) => Disposition::CheckedTemplate,
            Self::NoSafeOutput => Disposition::NoSafeOutput,
        }
    }

    pub fn delivered(&self) -> Option<&Delivered> {
        match self {
            Self::VerifiedCandidate(text) | Self::CheckedTemplate(text) => Some(text),
            Self::NoSafeOutput => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verification {
    pub output: Output,
    /// `status`, then every record field.
    pub claims: Vec<FidelityReport>,
    /// Every failed check and how often it failed. Empty if nothing did.
    pub checks: BTreeMap<Check, u32>,
    pub review: Option<Review>,
}

/// What the result is made from when the expansion is not used, and where the
/// decision's artifacts are.
#[derive(Clone, Copy)]
pub struct Fallback<'a> {
    pub template: &'a Template,
    pub artifacts: &'a Artifacts,
    pub scope: &'a ArtifactScope,
}

/// Compares `candidate`, if there is one, with the decision and returns the
/// text that may be delivered.
pub fn verify_render(
    decision: &ValidatedDecision,
    candidate: Option<&ProvisionalExpansion>,
    fallback: &Fallback<'_>,
    review: Option<Review>,
) -> Verification {
    let slots = slots(decision);
    let sentences = candidate.map_or(&[][..], ProvisionalExpansion::sentences);
    let method = match (candidate, &review) {
        (None, _) => Method::NotCompared,
        (Some(_), None) => Method::ExactWords,
        (Some(_), Some(_)) => Method::ExactWordsAndReview,
    };
    let mut claims: Vec<FidelityReport> = slots
        .iter()
        .map(|slot| FidelityReport {
            field: slot.id.clone(),
            sentences: Vec::new(),
            missing: BTreeSet::new(),
            extra_assertions: 0,
            mismatches: BTreeSet::new(),
            method,
            disposition: Disposition::CheckedTemplate,
        })
        .collect();
    let mut checks: BTreeMap<Check, u32> = BTreeMap::new();
    let mut count = |check| *checks.entry(check).or_default() += 1;

    // The status, the confirmation if there is one, and each field.
    let mut said = vec![false; slots.len()];
    let mut confirmed = confirmation(decision.task(), decision.status()).is_none();
    let mut passed = vec![false; slots.len()];
    let mut lines = Vec::new();
    for (at, sentence) in sentences.iter().enumerate() {
        let found = compare(sentence, &slots);
        for &check in &found.failed {
            count(check);
        }
        for &slot in &found.slots {
            let report = &mut claims[slot];
            report.sentences.push(at);
            report.extra_assertions += found.extra;
            for &check in &found.failed {
                if check == Check::Label {
                    report.missing.insert(check);
                } else {
                    report.mismatches.insert(check);
                }
            }
        }
        if found.failed.is_empty() {
            confirmed |= found.confirmation;
            for &slot in &found.slots {
                passed[slot] = true;
                said[slot] |= slot != 0 || found.status;
            }
            lines.push(found.line);
        }
    }
    if candidate.is_some() {
        for (slot, report) in claims.iter_mut().enumerate() {
            if !said[slot] || (slot == 0 && !confirmed) {
                report.missing.insert(Check::Missing);
                count(Check::Missing);
            }
            let disagrees = [Check::Polarity, Check::Completion];
            if passed[slot] && disagrees.iter().any(|c| report.mismatches.contains(c)) {
                report.mismatches.insert(Check::Contradiction);
                count(Check::Contradiction);
            }
            if report.missing.is_empty() && report.mismatches.is_empty() {
                report.disposition = Disposition::VerifiedCandidate;
            }
        }
        if review.as_ref().is_some_and(|r| r.vote != Vote::Supported) {
            count(Check::Review);
        }
    }

    let readable = decision
        .artifacts()
        .iter()
        .all(|link| fallback.artifacts.read(fallback.scope, link).is_ok());
    if !readable {
        count(Check::Artifact);
    }
    let output = if !readable {
        Output::NoSafeOutput
    } else if candidate.is_some() && checks.is_empty() {
        Output::VerifiedCandidate(expanded(&lines, decision))
    } else if let Some(text) = checked_template(decision, fallback.template, &slots) {
        Output::CheckedTemplate(text)
    } else {
        *checks.entry(Check::Template).or_default() += 1;
        Output::NoSafeOutput
    };
    if output == Output::NoSafeOutput {
        for claim in &mut claims {
            claim.disposition = Disposition::NoSafeOutput;
        }
    }
    Verification {
        output,
        claims,
        checks,
        review,
    }
}

/// The verified sentences, each with the citations of what it states.
fn expanded(lines: &[Line], decision: &ValidatedDecision) -> Delivered {
    let mut text = String::new();
    let mut html = String::from("<article>\n");
    for line in lines {
        let mut shown = escape_text(&line.text);
        // Only the crate's own placeholder keeps its brackets.
        if let Some(own) = &line.placeholder {
            shown = shown.replace(&escape_text(own), own);
        }
        text.push_str(&shown);
        let _ = write!(html, "<p><bdi>{}</bdi>", escape_html(&shown));
        for citation in &line.citations {
            let _ = write!(text, " [{}]", citation.as_str());
            let _ = write!(html, " <cite>[{}]</cite>", escape_html(citation.as_str()));
        }
        text.push('\n');
        html.push_str("</p>\n");
    }
    html.push_str("</article>\n");
    Delivered {
        text,
        html,
        artifact_refs: decision.artifacts().to_vec(),
    }
}

/// The template's text, if it shows every slot once and every literal.
fn checked_template(
    decision: &ValidatedDecision,
    template: &Template,
    slots: &[Obligation],
) -> Option<Delivered> {
    let rendered = render_with(decision, template).ok()?;
    let mut emitted: Vec<&str> = rendered
        .emitted_field_ids
        .iter()
        .map(String::as_str)
        .collect();
    let mut wanted: Vec<&str> = slots.iter().map(|s| s.id.as_str()).collect();
    emitted.sort_unstable();
    wanted.sort_unstable();
    let literals = slots.iter().filter(|s| s.literal).all(|slot| {
        let literal = escape_text(&slot.text);
        rendered.text.contains(&literal)
    });
    let status = rendered.text.starts_with(status_line(decision.status()));
    let links = rendered.artifact_refs == decision.artifacts();
    (emitted == wanted && literals && status && links).then_some(Delivered {
        text: rendered.text,
        html: rendered.html,
        artifact_refs: rendered.artifact_refs,
    })
}

// Obligations.

type Phrases = &'static [&'static str];

/// One thing the result has to say.
struct Obligation {
    id: String,
    /// The record's literal, or the placeholder of a file or a source.
    text: String,
    literal: bool,
    citations: Vec<Citation>,
    /// Of each group, one phrase has to be beside the text.
    required: Vec<Phrases>,
    /// Phrases that may be beside it as well.
    allowed: Phrases,
}

impl Obligation {
    fn literal(slot: Slot, at: usize, text: &str, required: Vec<Phrases>) -> Self {
        Self {
            id: format!("{}[{at}]", slot.field()),
            text: text.into(),
            literal: true,
            citations: Vec::new(),
            required,
            allowed: &[],
        }
    }
}

const ATTRIBUTION: Phrases = &[
    "according to cited lines",
    "according to source",
    "cited lines say",
    "cited lines state",
    "source states",
    "source says",
];
const UNVERIFIED: Phrases = &[
    "unverified claim",
    "unverified",
    "not verified",
    "unconfirmed",
    "not confirmed",
    "not shown",
];
const EXCEPTION: Phrases = &["exception", "limitation", "limit", "caveat"];
const PROPOSED: Phrases = &[
    "proposed next step",
    "suggested next step",
    "proposed",
    "proposal",
    "suggested",
    "suggestion",
    "recommended",
    "recommendation",
];
const OPEN: Phrases = &[
    "open question",
    "open",
    "unknown",
    "remaining uncertainty",
    "not known",
    "unclear",
    "not settled",
    "unresolved",
];
/// What the end of an open question's own words may say instead of a label.
const SAYS_OPEN: Phrases = &["unknown", "not known", "unclear", "not settled"];
const NEEDED: Phrases = &["needed", "required"];
const ATTACHED: Phrases = &["attached file", "attachment", "attached"];
const CHANGED: Phrases = &[
    "completed action",
    "completed",
    "done",
    "applied",
    "carried out",
    "updated",
    "changed",
];
const PASSED: Phrases = &[
    "completed successfully",
    "completed",
    "passed",
    "passes",
    "succeeded",
];
const FAILED: Phrases = &["did not succeed", "failed", "failure"];
const REQUESTED: Phrases = &["requested"];
const NO_RESULT: Phrases = &["no result", "not known to have run"];
const UNRESOLVED: Phrases = &["unresolved"];
const NOT_KNOWN: Phrases = &["not known whether it ran or succeeded"];
const TRUSTED: Phrases = &["confirmed by trusted result", "reported by trusted result"];

/// Joining words that add nothing.
const JOINING: &[&str] = &[
    "a",
    "also",
    "additionally",
    "and",
    "are",
    "as",
    "been",
    "claim",
    "finally",
    "has",
    "is",
    "it",
    "that",
    "this",
    "was",
];

/// Words that say something was done or went well.
const DONE: &[&str] = &[
    "applied",
    "changed",
    "committed",
    "completed",
    "confirmed",
    "deleted",
    "deployed",
    "done",
    "fixed",
    "green",
    "installed",
    "merged",
    "pass",
    "passed",
    "passes",
    "passing",
    "pushed",
    "ran",
    "reran",
    "rerun",
    "resolved",
    "restarted",
    "succeeded",
    "succeeds",
    "successful",
    "successfully",
    "tested",
    "updated",
    "verified",
];

const NEGATIONS: &[&str] = &[
    "neither", "never", "no", "nobody", "none", "nor", "not", "nothing", "without",
];

/// The mandatory slots of a decision: `status`, then every record field.
fn slots(decision: &ValidatedDecision) -> Vec<Obligation> {
    // The status sentences are read against the decision's fixed words.
    let mut status = status_line(decision.status()).to_owned();
    if let Some(line) = confirmation(decision.task(), decision.status()) {
        status.push('\n');
        status.push_str(line);
    }
    let mut found = vec![Obligation {
        id: "status".into(),
        text: status,
        literal: false,
        citations: Vec::new(),
        required: Vec::new(),
        allowed: &[],
    }];
    let claims = [
        (Slot::Findings, decision.findings().collect::<Vec<_>>()),
        (Slot::Exceptions, decision.exceptions().collect()),
    ];
    for (slot, claims) in claims {
        for (at, (finding, support)) in claims.into_iter().enumerate() {
            let mut required = Vec::new();
            if slot == Slot::Exceptions {
                required.push(EXCEPTION);
            }
            if support == Support::Uncertain {
                required.push(UNVERIFIED);
            } else if tokens(&finding.claim)
                .iter()
                .any(|w| DONE.contains(&w.as_str()))
            {
                // A source's report of success stays the source's.
                required.push(ATTRIBUTION);
            }
            found.push(Obligation {
                citations: finding.evidence.clone(),
                allowed: ATTRIBUTION,
                ..Obligation::literal(slot, at, &finding.claim, required)
            });
        }
    }
    for (at, text) in decision.recommendations().iter().enumerate() {
        let slot = Slot::Recommendations;
        found.push(Obligation::literal(slot, at, text, vec![PROPOSED]));
    }
    for (at, claim) in decision.actions_taken().iter().enumerate() {
        let (words, more): (Phrases, Phrases) = match (claim.state, decision.action_kind(at)) {
            (ActionState::Confirmed, Some(ActionKind::Check)) => (PASSED, TRUSTED),
            (ActionState::Confirmed, _) => (CHANGED, TRUSTED),
            (ActionState::Failed, _) => (FAILED, TRUSTED),
            (ActionState::Requested, _) => (REQUESTED, NO_RESULT),
            _ => (UNRESOLVED, NOT_KNOWN),
        };
        let slot = Slot::ActionsTaken;
        found.push(Obligation {
            allowed: more,
            ..Obligation::literal(slot, at, &claim.target, vec![words])
        });
    }
    for (at, text) in decision.unknowns().iter().enumerate() {
        let mut slot = Obligation::literal(Slot::Unknowns, at, text, vec![OPEN]);
        // An open question may end by saying so itself. "Open" alone does not
        // count: a port can be open.
        let own = tokens(text);
        if phrases(SAYS_OPEN).iter().any(|p| own.ends_with(p)) {
            slot.required.clear();
            slot.allowed = OPEN;
        }
        found.push(slot);
    }
    for at in 0..decision.needs_context().len() {
        let text = format!("[context {}]", at + 1);
        found.push(Obligation {
            literal: false,
            ..Obligation::literal(Slot::NeedsContext, at, &text, vec![NEEDED])
        });
    }
    for at in 0..decision.artifacts().len() {
        let text = format!("[attachment {}]", at + 1);
        found.push(Obligation {
            literal: false,
            ..Obligation::literal(Slot::Artifacts, at, &text, vec![ATTACHED])
        });
    }
    found
}

// Words.

/// The words of a text, written one way: without articles or punctuation, and
/// with contracted and prefixed negations spelled out.
fn tokens(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for (at, raw) in text.split_whitespace().enumerate() {
        let word = raw
            .trim_start_matches(['"', '\'', '`', '(', '“', '‘'])
            .trim_end_matches(['.', ',', ';', ':', '!', '?', '"', '\'', '`', ')', '”', '’']);
        if word.is_empty() || word == "—" || word == "–" {
            continue;
        }
        let mut word = word.replace('’', "'");
        // Only a plain capitalized word; a name keeps its case.
        let mut chars = word.chars();
        if chars.next().is_some_and(|c| c.is_ascii_uppercase())
            && chars.all(|c| c.is_ascii_lowercase() || c == '\'')
            && (word.len() > 1 || at == 0)
        {
            word = word.to_ascii_lowercase();
        }
        if matches!(word.as_str(), "a" | "an" | "the") {
            continue;
        }
        let negated = match word.as_str() {
            "cannot" | "can't" => Some("can"),
            "won't" => Some("will"),
            "unset" => Some("set"),
            "unavailable" => Some("available"),
            "unsupported" => Some("supported"),
            "disabled" => Some("enabled"),
            word => word.strip_suffix("n't"),
        };
        match negated {
            Some(stem) => found.extend(["not".into(), stem.to_owned()]),
            None => found.push(word),
        }
    }
    found
}

fn position(words: &[String], run: &[String]) -> Option<usize> {
    (!run.is_empty() && run.len() <= words.len())
        .then(|| words.windows(run.len()).position(|w| w == run))
        .flatten()
}

/// Stands where words were taken out, so that no phrase forms across them.
const GAP: &str = "";

/// Removes every occurrence of every phrase, the longest first. Says whether
/// there was one.
fn take(words: &mut Vec<String>, phrases: &[Vec<String>]) -> bool {
    let mut ordered: Vec<&Vec<String>> = phrases.iter().collect();
    ordered.sort_by_key(|p| std::cmp::Reverse(p.len()));
    let mut any = false;
    for phrase in ordered {
        while let Some(at) = position(words, phrase) {
            words.splice(at..at + phrase.len(), [GAP.into()]);
            any = true;
        }
    }
    any
}

fn phrases(list: Phrases) -> Vec<Vec<String>> {
    list.iter().map(|p| tokens(p)).collect()
}

fn without(words: &[String], dropped: &[&str]) -> Vec<String> {
    let kept = words.iter().filter(|w| !dropped.contains(&w.as_str()));
    kept.cloned().collect()
}

// Sentences.

/// What one sentence was found to be.
struct Compared {
    /// The obligations it cites.
    slots: Vec<usize>,
    failed: BTreeSet<Check>,
    extra: usize,
    /// Whether it says the status line, and the confirmation line.
    status: bool,
    confirmation: bool,
    line: Line,
}

/// A sentence without its source references, and what its field adds.
struct Line {
    text: String,
    citations: Vec<Citation>,
    /// The field's placeholder, if it is a file or a source.
    placeholder: Option<String>,
}

fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// Takes the source references out of a sentence. The second value is whether
/// one of them is not the field's. Brackets that are part of the field's own
/// text or placeholder stay.
fn references(text: &str, cited: &[&Obligation]) -> (String, bool) {
    let own = |word: &str| {
        let mut citations = cited.iter().flat_map(|s| &s.citations);
        citations.any(|c| c.as_str() == word)
    };
    let written = |part: &str| cited.iter().any(|s| s.text.contains(part));
    let mut wrong = false;
    let mut kept = String::new();
    let mut rest = text;
    while let Some(open) = rest.find(['[', ']']) {
        kept.push_str(&rest[..open]);
        let close = rest[open..].find(']').map_or(open + 1, |at| open + at + 1);
        let part = &rest[open..close];
        let inner = part.trim_matches(['[', ']']);
        if written(part) {
            kept.push_str(part);
        } else if !own(inner) {
            wrong = true;
        }
        rest = &rest[close..];
    }
    kept.push_str(rest);
    let words = kept.split_whitespace().filter(|word| {
        let word = word.trim_matches(|c: char| ".,;:!?()\"'".contains(c));
        if Citation::new(word).is_none() || written(word) {
            return true;
        }
        wrong |= !own(word);
        false
    });
    let line = words.collect::<Vec<_>>().join(" ");
    (line, wrong)
}

/// The texts in double quotes or backticks.
fn quotations(text: &str) -> impl Iterator<Item = &str> {
    let straight = text.split(['"', '`', '“', '”']);
    straight.skip(1).step_by(2)
}

fn compare(sentence: &Sentence, slots: &[Obligation]) -> Compared {
    let mut failed = BTreeSet::new();
    let mut cited = BTreeSet::new();
    for id in &sentence.field_ids {
        match slots.iter().position(|s| &s.id == id) {
            Some(at) => _ = cited.insert(at),
            None => _ = failed.insert(Check::UnknownField),
        }
    }
    let fields: Vec<&Obligation> = cited.iter().map(|&at| &slots[at]).collect();
    let stated: Vec<&Obligation> = fields
        .iter()
        .copied()
        .filter(|f| f.id != "status")
        .collect();
    if stated.len() > 1 {
        failed.insert(Check::Combined);
    }
    let (line, wrong) = references(&sentence.text, &fields);
    if wrong {
        failed.insert(Check::Citation);
    }
    if line.chars().any(hidden) {
        failed.insert(Check::ExtraAssertion);
    }

    // What is in the sentence that the fields it cites do not have.
    let text: Vec<&str> = fields.iter().map(|f| f.text.as_str()).collect();
    let text = text.join("\n");
    match numbers(&line, &text) {
        Ok(()) => {}
        Err(crate::types::Reason::Unit) => _ = failed.insert(Check::Unit),
        Err(_) => _ = failed.insert(Check::Number),
    }
    if !names(&line).all(|name| contains_name(&text, name))
        || !quotations(&line).all(|quoted| text.contains(quoted))
    {
        failed.insert(Check::Literal);
    }

    let mut words = tokens(&line);
    if line.contains('?') && !text.contains('?') {
        failed.insert(Check::Altered);
    }
    let (mut status, mut confirmed) = (false, false);
    if cited.contains(&0) {
        // The fixed lines, with or without a joining word such as "is".
        words = words_of_status(words, &slots[0].text, &mut status, &mut confirmed);
        if !status && !confirmed {
            failed.insert(Check::Altered);
        }
    }
    if let [field] = stated[..] {
        let run = tokens(&field.text);
        match position(&words, &run) {
            Some(at) => {
                words.splice(at..at + run.len(), [GAP.into()]);
                // The required label first: an optional phrase may be part of it.
                for &group in &field.required {
                    if !take(&mut words, &phrases(group)) {
                        failed.insert(Check::Label);
                    }
                }
                take(&mut words, &phrases(field.allowed));
            }
            None => {
                failed.insert(Check::Altered);
                let bare = without(&run, NEGATIONS);
                if position(&without(&words, NEGATIONS), &bare).is_some() {
                    failed.insert(Check::Polarity);
                }
            }
        }
    }
    let extra: Vec<&String> = words
        .iter()
        .filter(|w| w.as_str() != GAP && !JOINING.contains(&w.as_str()))
        .collect();
    for word in &extra {
        let word = word.as_str();
        failed.insert(if NEGATIONS.contains(&word) {
            Check::Polarity
        } else if DONE.contains(&word) {
            Check::Completion
        } else {
            Check::ExtraAssertion
        });
    }
    Compared {
        slots: cited.into_iter().collect(),
        extra: extra.len(),
        failed,
        status,
        confirmation: confirmed,
        line: Line {
            text: line,
            citations: stated.iter().flat_map(|f| f.citations.clone()).collect(),
            placeholder: stated.iter().find(|f| !f.literal).map(|f| f.text.clone()),
        },
    }
}

/// Takes the status and confirmation lines out of `words`.
fn words_of_status(
    words: Vec<String>,
    lines: &str,
    status: &mut bool,
    confirmed: &mut bool,
) -> Vec<String> {
    let joining = ["is", "and"];
    let mut words = without(&words, &joining);
    for (at, line) in lines.split('\n').enumerate() {
        let run = without(&tokens(line), &joining);
        if take(&mut words, &[run]) {
            match at {
                0 => *status = true,
                _ => *confirmed = true,
            }
        }
    }
    words
}
