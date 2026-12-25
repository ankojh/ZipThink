//! What a record's references are checked against: the run's sources, trusted
//! receipts and stored artifacts. All of it comes from the server; none of it
//! can be read from a request body or a model reply.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use zipthink_core::{ActionRef, ActionState, ContextRef, ProjectId, SessionId, SourceHandle};

use crate::{
    artifacts::{ArtifactScope, Artifacts},
    profiles::{Profile, Slot},
    types::{ActionClaim, DecisionError, DecisionV1, Finding, Reason},
};

/// What one alias stands for in one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSource {
    /// The opaque, scoped handle a `SourceStore` reads it by.
    pub handle: SourceHandle,
    pub revision: u32,
    /// How many lines its text has.
    pub lines: u32,
}

/// The source aliases of one run, for one caller. An alias such as `log` is
/// only a label the model was shown: it means nothing to another run.
pub trait SourceAliases {
    /// `None` for anything the run did not offer.
    fn resolve(&self, alias: &str) -> Option<ResolvedSource>;
}

impl SourceAliases for BTreeMap<String, ResolvedSource> {
    fn resolve(&self, alias: &str) -> Option<ResolvedSource> {
        self.get(alias).cloned()
    }
}

/// What an action did, as the trusted executor says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    /// Changed something.
    Change,
    /// Checked the result, such as a test run.
    Check,
}

#[derive(Clone)]
struct Receipt {
    action: ActionRef,
    kind: ActionKind,
    target: String,
}

/// The actions trusted caller events know of, in one project and session.
/// The core's `ActionRef` names no target, so the trusted side gives it here;
/// an action it did not record with a target backs no claim.
#[derive(Clone)]
pub struct Receipts {
    project: ProjectId,
    session: Option<SessionId>,
    entries: Vec<Receipt>,
}

impl fmt::Debug for Receipts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Receipts({})", self.entries.len())
    }
}

impl Receipts {
    pub fn new(project: ProjectId, session: Option<SessionId>) -> Self {
        Self {
            project,
            session,
            entries: Vec::new(),
        }
    }

    /// `false`, and nothing kept, for an action of another project or session.
    pub fn record(&mut self, action: &ActionRef, kind: ActionKind, target: &str) -> bool {
        let ours = action.project_id == self.project && action.session_id == self.session;
        if ours {
            self.entries.push(Receipt {
                action: action.clone(),
                kind,
                target: target.into(),
            });
        }
        ours
    }

    /// The one receipt with the claim's ID, if target and state agree. An ID
    /// recorded twice is ambiguous and backs nothing.
    fn backing(&self, claim: &ActionClaim) -> Option<&Receipt> {
        let mut found = self
            .entries
            .iter()
            .filter(|r| r.action.native_id == claim.action);
        let receipt = found.next().filter(|_| found.next().is_none())?;
        let ended = matches!(claim.state, ActionState::Confirmed | ActionState::Failed);
        (receipt.target == claim.target
            && receipt.action.state == claim.state
            && (!ended || receipt.action.evidence_ref.is_some()))
        .then_some(receipt)
    }

    /// Whether the claims hold a confirmed change and the run's latest check,
    /// which passed after the latest change.
    fn verifies(&self, claims: &[ActionClaim]) -> bool {
        let claimed = |kind| {
            claims
                .iter()
                .filter(|c| c.state == ActionState::Confirmed)
                .filter_map(|c| self.backing(c))
                .filter(move |r| r.kind == kind)
                .map(|r| r.action.turn)
                .max()
        };
        let of = |kind| self.entries.iter().filter(move |r| r.kind == kind);
        let changed = of(ActionKind::Change).map(|r| r.action.turn).max();
        let checked = of(ActionKind::Check).map(|r| r.action.turn).max();
        let passed = of(ActionKind::Check)
            .filter(|r| Some(r.action.turn) == checked)
            .all(|r| r.action.state == ActionState::Confirmed);
        claimed(ActionKind::Change).is_some()
            && passed
            && claimed(ActionKind::Check) == checked
            && checked > changed
    }
}

/// Everything one run can prove.
#[derive(Clone, Copy)]
pub struct Grounds<'a> {
    pub sources: &'a dyn SourceAliases,
    pub receipts: &'a Receipts,
    pub artifacts: &'a Artifacts,
    /// Who is reading the artifacts.
    pub scope: &'a ArtifactScope,
}

fn refuse(path: impl Into<String>, reason: Reason) -> Result<(), DecisionError> {
    Err(DecisionError::new(path, reason))
}

fn cited(
    field: &str,
    findings: &[Finding],
    sources: &dyn SourceAliases,
) -> Result<(), DecisionError> {
    for (at, finding) in findings.iter().enumerate() {
        let path = format!("{field}[{at}].evidence");
        if finding.evidence.is_empty() {
            return refuse(path, Reason::EmptyEvidence);
        }
        for (n, citation) in finding.evidence.iter().enumerate() {
            let source = sources.resolve(citation.alias());
            if source.is_none_or(|s| citation.last() > s.lines) {
                return refuse(format!("{path}[{n}]"), Reason::UnresolvedSource);
            }
        }
    }
    Ok(())
}

fn wanted(refs: &[ContextRef], sources: &dyn SourceAliases) -> Result<(), DecisionError> {
    for (at, wanted) in refs.iter().enumerate() {
        let source = sources.resolve(&wanted.handle);
        if source.is_none_or(|s| s.revision != wanted.revision) {
            return refuse(format!("needs_context[{at}].ref"), Reason::UnresolvedSource);
        }
    }
    Ok(())
}

/// A shorter artifact may well be a word of the commentary.
const MIN_EMBEDDED: usize = 32;

impl Profile {
    /// Checks a parsed record against this task's obligations and against what
    /// the run can prove. It does not judge whether a cited line supports its
    /// claim.
    pub fn check(&self, record: &DecisionV1, grounds: &Grounds<'_>) -> Result<(), DecisionError> {
        if record.task != self.task {
            return refuse("task", Reason::UnknownValue);
        }
        let Some(rule) = self.rule(record.status) else {
            return refuse("status", Reason::StatusNotAllowed);
        };
        for &slot in rule.forbid {
            if slot.len(record) > 0 {
                return refuse(slot.field(), Reason::Forbidden);
            }
        }
        for &slot in rule.require {
            if slot.len(record) == 0 {
                return refuse(slot.field(), Reason::Required);
            }
        }
        if let Some(first) = rule.require_any.first()
            && rule.require_any.iter().all(|slot| slot.len(record) == 0)
        {
            return refuse(first.field(), Reason::Required);
        }
        let citations: BTreeSet<&str> = record
            .findings
            .iter()
            .flat_map(|f| &f.evidence)
            .map(|c| c.as_str())
            .collect();
        if citations.len() < rule.min_citations {
            return refuse(Slot::Findings.field(), Reason::Required);
        }
        if self.advice_needs_unknown
            && !rule.verification
            && !record.recommendations.is_empty()
            && record.unknowns.is_empty()
        {
            return refuse(Slot::Unknowns.field(), Reason::Required);
        }

        cited("findings", &record.findings, grounds.sources)?;
        cited("exceptions", &record.exceptions, grounds.sources)?;
        wanted(&record.needs_context, grounds.sources)?;
        for (at, claim) in record.actions_taken.iter().enumerate() {
            if grounds.receipts.backing(claim).is_none() {
                return refuse(format!("actions_taken[{at}]"), Reason::UnprovenAction);
            }
        }
        if rule.verification && !grounds.receipts.verifies(&record.actions_taken) {
            return refuse(Slot::ActionsTaken.field(), Reason::Unverified);
        }
        let findings = record.findings.iter().chain(&record.exceptions);
        let commentary: Vec<&String> = findings
            .map(|f| &f.claim)
            .chain(&record.recommendations)
            .chain(&record.unknowns)
            .collect();
        for (at, link) in record.artifacts.iter().enumerate() {
            let path = format!("artifacts[{at}]");
            let Ok(bytes) = grounds.artifacts.read(grounds.scope, link) else {
                return refuse(path, Reason::UnavailableArtifact);
            };
            let embedded = |text: &&String| {
                text.as_bytes()
                    .windows(bytes.len())
                    .any(|window| window == bytes)
            };
            if bytes.len() >= MIN_EMBEDDED && commentary.iter().any(embedded) {
                return refuse(path, Reason::ArtifactInProse);
            }
        }
        Ok(())
    }
}
