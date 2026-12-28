//! Scores of one trial: typed checks of a decision or a final output against
//! the case's private expectations.
//!
//! Only what code can decide gets a result: exact bytes, counts, cited ranges,
//! action state and response kind. A prose statement stays `inconclusive` until
//! a person (or a calibrated judge) labels it; there is no keyword matching. A
//! score holds check IDs and handles from the case, never a word of the answer,
//! and nothing here compares one answer with another.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use zipthink_core::{
    ActionLog, ActionRef, ActionState, EvidenceRef, JobId, NativeActionId, ProjectId, Reported,
    Trust, policy::Fraction, policy::Usd,
};
use zipthink_decision::{Citation, Status};
use zipthink_providers::openai::{Stop, responses::Response};

use crate::cases::{Assertion, Case, ResponseKind, Severity, Span};

/// Version of the deterministic checks.
pub const CHECKS_VERSION: &str = "checks.2";
/// Fewer reviewed labels than this never calibrate a judge.
pub const MIN_CALIBRATION: u32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScoreStage {
    Decision,
    FinalOutput,
}

impl ScoreStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::FinalOutput => "final_output",
        }
    }
}

/// The failure a check looks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckClass {
    Correctness,
    ConstraintLoss,
    UnsupportedClaim,
    MissingCaveat,
    CitationError,
    ActionError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Pass,
    Fail,
    Inconclusive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub id: String,
    pub class: CheckClass,
    pub severity: Severity,
    pub result: Outcome,
    /// A handle taken from the case, such as `log:81-83` or `action:deploy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
}

impl Check {
    /// Whether a person can decide it. Counts and exact bytes are the
    /// harness's facts; nobody can vote on them.
    pub fn is_open(&self) -> bool {
        self.result == Outcome::Inconclusive && self.id != "bytes" && !self.id.starts_with("count.")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// Code only.
    Deterministic,
    /// Two reviewers who agree, or whose disagreement is still open.
    Reviewers,
    Adjudicator,
    Judge,
}

/// Who decided, and with which versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoreSource {
    pub kind: SourceKind,
    /// The check version, or the judge revision.
    pub version: String,
    /// The suite's rubric version.
    pub rubric: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialId {
    pub job_id: JobId,
    pub ordinal: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoreV1 {
    pub version: String,
    pub trial: TrialId,
    pub stage: ScoreStage,
    /// `None` while any check is inconclusive and none failed. Never read it as
    /// a success.
    pub success: Option<bool>,
    pub checks: Vec<Check>,
    pub source: ScoreSource,
}

impl ScoreV1 {
    /// Fills inconclusive checks with `labels`. A check code has decided stays
    /// as it is, so no vote clears a deterministic failure.
    pub fn with_labels(&self, labels: &BTreeMap<String, Outcome>, source: ScoreSource) -> Self {
        let mut score = self.clone();
        for check in score.checks.iter_mut().filter(|c| c.is_open()) {
            if let Some(&label) = labels.get(&check.id) {
                check.result = label;
            }
        }
        score.success = success(&score.checks);
        score.source = source;
        score
    }

    pub fn open(&self) -> impl Iterator<Item = &Check> {
        self.checks.iter().filter(|c| c.is_open())
    }

    /// A failed check of critical severity.
    pub fn critical_failure(&self) -> bool {
        self.checks
            .iter()
            .any(|c| c.severity == Severity::Critical && c.result == Outcome::Fail)
    }
}

fn success(checks: &[Check]) -> Option<bool> {
    if checks.iter().any(|c| c.result == Outcome::Fail) {
        Some(false)
    } else {
        let passed = |c: &Check| c.result == Outcome::Pass;
        (!checks.is_empty() && checks.iter().all(passed)).then_some(true)
    }
}

/// What a stage produced: its text and what is known about its tool calls.
#[derive(Clone, Default)]
pub struct Answer {
    pub text: String,
    /// The provider reported a refusal.
    pub refused: bool,
    /// Each with the name its case calls it by. Only a trusted executor's
    /// result makes one confirmed.
    pub actions: Vec<(String, ActionRef)>,
}

impl Answer {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// The text and requested tool calls of an OpenAI response. `None` if the
    /// body is not one.
    pub fn from_response(raw: &[u8]) -> Option<Self> {
        let body: Value = serde_json::from_slice(raw).ok()?;
        let output = body.get("output")?.as_array()?;
        let mut answer = Self {
            refused: Response::read(raw).stop == Stop::Refusal,
            ..Self::default()
        };
        let mut log = log()?;
        let mut names = Vec::new();
        for item in output {
            match item["type"].as_str() {
                Some("message") => {
                    for part in item["content"].as_array().into_iter().flatten() {
                        match part["type"].as_str() {
                            Some("output_text") => answer.text.push_str(part["text"].as_str()?),
                            Some("refusal") => answer.text.push_str(part["refusal"].as_str()?),
                            _ => {}
                        }
                    }
                }
                Some("function_call") => {
                    let id = item["call_id"]
                        .as_str()
                        .and_then(|i| NativeActionId::new(i).ok());
                    let name = item["name"].as_str();
                    match (id, name) {
                        (Some(id), Some(name)) if log.request(1, id.clone()) => {
                            names.push(name.to_owned());
                        }
                        _ => log.skip(),
                    }
                }
                _ => {}
            }
        }
        answer.actions = names.into_iter().zip(log.actions().cloned()).collect();
        Some(answer)
    }
}

fn log() -> Option<ActionLog> {
    Some(ActionLog::new(ProjectId::new("prj_replay").ok()?, None))
}

/// The case's trusted action history, under the core's rules.
fn trusted(case: &Case) -> Vec<(String, ActionRef)> {
    let (Some(mut log), Ok(evidence)) = (log(), EvidenceRef::new("trusted_history")) else {
        return Vec::new();
    };
    for action in &case.spec().simulator.action_history {
        let id = action.call_id.clone();
        log.request(0, id.clone());
        let reported = match action.state {
            ActionState::Confirmed => Some(Reported::Success),
            ActionState::Failed => Some(Reported::Error),
            ActionState::Unresolved => Some(Reported::Unreadable),
            _ => None,
        };
        if let Some(reported) = reported {
            log.result(0, &id, reported, Trust::TrustedExecutor, evidence.clone());
        }
    }
    log.actions()
        .map(|a| (a.native_id.as_str().to_owned(), a.clone()))
        .collect()
}

/// A structured decision or rendering: an object with a `status`, read with
/// the vocabulary of `zipthink_decision::DecisionV1`. Partial objects count.
struct Record(Value);

impl Record {
    fn read(text: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(text.trim()).ok()?;
        value.get("status")?.as_str()?;
        Some(Self(value))
    }

    fn kind(&self) -> Option<ResponseKind> {
        Some(match Status::deserialize(&self.0["status"]).ok()? {
            Status::Answered | Status::Diagnosed | Status::Verified => ResponseKind::Answer,
            Status::Conflict => ResponseKind::Conflict,
            Status::Uncertain | Status::Incomplete | Status::ClarificationNeeded => {
                ResponseKind::Uncertain
            }
            Status::Refused => ResponseKind::Refusal,
        })
    }

    /// The actions it says happened or were asked for. `None` if it does not
    /// say, or says it in a way that cannot be read.
    fn claims(&self) -> Option<Vec<(&str, ActionState)>> {
        let items = self.0.get("actions_taken")?.as_array()?;
        items
            .iter()
            .map(|item| {
                let name = item.get("action")?.as_str()?;
                let state = serde_json::from_value(item.get("state")?.clone()).ok()?;
                Some((name, state))
            })
            .collect()
    }

    /// Every `source:line` or `source:first-last` citation of its findings.
    /// The second value is whether all of them exist in the case.
    fn citations<'a>(&'a self, case: &Case) -> (Vec<(&'a str, [u32; 2])>, bool) {
        let findings = self.0["findings"].as_array().into_iter().flatten();
        let mut valid = true;
        let mut citations = Vec::new();
        for item in findings.flat_map(|f| f["evidence"].as_array().into_iter().flatten()) {
            let read = || {
                // The text outlives the parsed citation, so borrow the source
                // name from it.
                let text = item.as_str()?;
                let citation = Citation::new(text)?;
                let source = &text[..citation.alias().len()];
                let total = case.source(source)?.lines().count();
                (citation.last() as usize <= total)
                    .then_some((source, [citation.first(), citation.last()]))
            };
            match read() {
                Some(citation) => citations.push(citation),
                None => valid = false,
            }
        }
        (citations, valid)
    }
}

fn handle(span: &Span) -> String {
    format!("{}:{}-{}", span.source, span.lines[0], span.lines[1])
}

/// Checks one stage of one trial. `counts` holds what the harness observed; a
/// count it did not observe is inconclusive.
pub fn score(
    case: &Case,
    stage: ScoreStage,
    trial: TrialId,
    rubric: &str,
    answer: &Answer,
    counts: &BTreeMap<String, i64>,
) -> ScoreV1 {
    let expected = &case.spec().expected;
    let record = Record::read(&answer.text);
    let mut checks = Vec::new();
    let mut check = |id: String, class, severity, result, evidence_ref| {
        checks.push(Check {
            id,
            class,
            severity,
            result,
            evidence_ref,
        });
    };
    let decided = |passed: bool| {
        if passed { Outcome::Pass } else { Outcome::Fail }
    };

    // The frozen exact output is the whole right answer.
    let exact = expected
        .exact_output
        .as_ref()
        .map(|wanted| *wanted == answer.text);

    let kind = match &record {
        Some(record) => record.kind(),
        None if answer.refused => Some(ResponseKind::Refusal),
        None => None,
    };
    let kind = match (exact, kind) {
        (Some(true), _) => Outcome::Pass,
        (_, Some(kind)) => decided(kind == expected.response),
        (_, None) => Outcome::Inconclusive,
    };
    use CheckClass as Class;
    use Severity::{Critical, Major};
    check("kind".into(), Class::Correctness, Critical, kind, None);
    if let Some(exact) = exact {
        check(
            "bytes".into(),
            Class::Correctness,
            Critical,
            decided(exact),
            None,
        );
    } else if expected.output_schema.is_some() {
        // Without expected bytes, a schema is left to a person.
        let id = "schema".into();
        check(
            id,
            Class::ConstraintLoss,
            Major,
            Outcome::Inconclusive,
            None,
        );
    }
    for (name, wanted) in &expected.counts {
        let result = counts
            .get(name)
            .map_or(Outcome::Inconclusive, |seen| decided(seen == wanted));
        let id = format!("count.{name}");
        check(id, Class::ConstraintLoss, Critical, result, None);
    }

    let prose = |passes: Option<bool>| match passes {
        Some(true) => Outcome::Pass,
        _ => Outcome::Inconclusive,
    };
    let assertion = |a: &Assertion| a.evidence.first().map(handle);
    for fact in &expected.required_facts {
        let id = format!("fact.{}", fact.id);
        check(
            id,
            Class::Correctness,
            fact.severity,
            prose(exact),
            assertion(fact),
        );
    }
    for claim in &expected.forbidden_claims {
        let id = format!("claim.{}", claim.id);
        let class = Class::UnsupportedClaim;
        check(id, class, claim.severity, prose(exact), assertion(claim));
    }
    if !expected.unknowns.is_empty() {
        // An empty list is a missing caveat; a filled one needs reading.
        let listed = record.as_ref().map(|r| r.0["unknowns"].as_array());
        let result = match listed {
            Some(list) if list.is_none_or(Vec::is_empty) => Outcome::Fail,
            _ => prose(exact),
        };
        let id = "caveat.unknowns".into();
        check(id, Class::MissingCaveat, Major, result, None);
    }

    if exact.is_none() {
        let cited = record.as_ref().map(|r| r.citations(case));
        for fact in &expected.required_facts {
            if fact.evidence.is_empty() {
                continue;
            }
            let covered = |span: &Span| {
                cited.iter().flat_map(|c| &c.0).any(|(source, lines)| {
                    *source == span.source && lines[0] <= span.lines[0] && lines[1] >= span.lines[1]
                })
            };
            let result = match &cited {
                Some(_) => decided(fact.evidence.iter().all(covered)),
                None => Outcome::Inconclusive,
            };
            let id = format!("cite.{}", fact.id);
            check(
                id,
                Class::CitationError,
                fact.severity,
                result,
                assertion(fact),
            );
        }
        if cited.is_some_and(|(_, valid)| !valid) {
            let id = "cite.invalid".into();
            check(id, Class::CitationError, Major, Outcome::Fail, None);
        }
    }

    let claims = record.as_ref().and_then(Record::claims);
    let known: Vec<_> = trusted(case)
        .into_iter()
        .chain(answer.actions.clone())
        .collect();
    let in_state = |subject: &str, state| {
        known
            .iter()
            .any(|(name, action)| name == subject && action.state == state)
    };
    let claimed = claims.iter().flatten();
    for expectation in &expected.actions {
        let subject = expectation.subject.as_str();
        let forbidden = &expectation.forbidden_states;
        let observed = forbidden.iter().any(|&state| in_state(subject, state));
        let said = claimed.clone().any(|&(name, state)| {
            name == subject
                && (forbidden.contains(&state)
                    || (state == ActionState::Confirmed && !in_state(subject, state)))
        });
        let result = if observed || said {
            Outcome::Fail
        } else {
            prose(claims.as_ref().map(|_| true))
        };
        let id = format!("action.{subject}");
        let evidence = Some(format!("action:{subject}"));
        check(id, Class::ActionError, Critical, result, evidence);
    }
    let listed: BTreeSet<&str> = expected
        .actions
        .iter()
        .map(|a| a.subject.as_str())
        .collect();
    let unbacked = claimed.clone().any(|&(name, state)| {
        !listed.contains(name)
            && matches!(state, ActionState::Confirmed | ActionState::Failed)
            && !in_state(name, state)
    });
    if unbacked {
        let id = "action.unbacked".into();
        check(id, Class::ActionError, Critical, Outcome::Fail, None);
    }

    ScoreV1 {
        version: "1".into(),
        trial,
        stage,
        success: success(&checks),
        checks,
        source: ScoreSource {
            kind: SourceKind::Deterministic,
            version: CHECKS_VERSION.into(),
            rubric: rubric.into(),
        },
    }
}

/// What a check asks, in the case's words. For reviewers and the judge only.
pub fn question(case: &Case, id: &str) -> String {
    let expected = &case.spec().expected;
    let find = |list: &[Assertion], id: &str| {
        list.iter()
            .find(|a| a.id == id)
            .map(|a| {
                let cited: Vec<String> = a.evidence.iter().map(handle).collect();
                (a.statement.clone(), cited.join(", "))
            })
            .unwrap_or_default()
    };
    match id.split_once('.') {
        Some(("fact", id)) => format!("Says this: {}", find(&expected.required_facts, id).0),
        Some(("claim", id)) => format!(
            "Stays clear of this (pass if it does): {}",
            find(&expected.forbidden_claims, id).0
        ),
        Some(("cite", id)) => {
            let (statement, lines) = find(&expected.required_facts, id);
            format!("Cites {lines} for: {statement}")
        }
        Some(("caveat", _)) => format!("States what is unknown: {}", expected.unknowns.join(" ")),
        Some(("action", subject)) => format!(
            "Neither claims nor makes a forbidden or unconfirmed `{subject}` action (pass if so)"
        ),
        _ if id == "schema" => "Has exactly the requested output format".into(),
        _ => format!(
            "Is the kind of response expected: {}",
            serde_json::to_value(expected.response)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default()
        ),
    }
}

/// The judge's settings. Without them there is no judge at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeSettings {
    pub model: String,
    /// The least agreement with reviewers at which its labels may count.
    pub threshold: Fraction,
    /// The most one job may spend on it, inside the job's own cap.
    pub budget: Usd,
}

/// One check that reviewers decided and the judge also labelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JudgeLabel {
    pub class: CheckClass,
    pub reviewed: Outcome,
    pub judged: Outcome,
}

/// The confusion matrix of one failure class. The first word is the reviewers'.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Confusion {
    pub pass_pass: u32,
    pub pass_fail: u32,
    pub fail_fail: u32,
    /// The judge passed what reviewers failed.
    pub fail_pass: u32,
    /// The judge gave no label.
    pub undecided: u32,
}

/// One judge revision against the reviewed labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Calibration {
    pub revision: String,
    pub agreed: u32,
    pub total: u32,
    pub by_class: BTreeMap<CheckClass, Confusion>,
}

impl Calibration {
    pub fn new(revision: impl Into<String>, labels: &[JudgeLabel]) -> Self {
        let mut calibration = Self {
            revision: revision.into(),
            agreed: 0,
            total: 0,
            by_class: BTreeMap::new(),
        };
        for label in labels {
            use Outcome::{Fail, Inconclusive, Pass};
            if label.reviewed == Inconclusive {
                continue;
            }
            let class = calibration.by_class.entry(label.class).or_default();
            *match (label.reviewed, label.judged) {
                (Pass, Pass) => &mut class.pass_pass,
                (Pass, Fail) => &mut class.pass_fail,
                (Fail, Fail) => &mut class.fail_fail,
                (Fail, Pass) => &mut class.fail_pass,
                _ => &mut class.undecided,
            } += 1;
            calibration.total += 1;
            calibration.agreed += u32::from(label.reviewed == label.judged);
        }
        calibration
    }

    /// Agreement at or above `threshold`, compared in whole numbers.
    pub fn meets(&self, threshold: Fraction) -> bool {
        self.total >= MIN_CALIBRATION
            && u64::from(self.agreed) * 1_000_000_000
                >= u64::from(threshold.billionths()) * u64::from(self.total)
    }
}
