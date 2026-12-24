//! Tool calls a model asked for, and what is known about whether they happened.
//!
//! A call ID proves that a request existed. It cannot prove that a tool ran.
//! ZipThink runs no tool, so only evidence the server trusts can end an action
//! as [`ActionState::Confirmed`] or [`ActionState::Failed`]. Model text, tool
//! text and a `tool_result` block from an untrusted caller never do.
//!
//! An action is scoped to project, session, turn and native ID. Everything
//! here is safe metadata: no tool name, argument, result or text.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::id::{EvidenceRef, NativeActionId, ProjectId, RunId, SessionId, TraceId};

/// Where one requested tool call stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ActionState {
    /// The model asked for it and no result is due yet.
    Requested,
    /// Trusted evidence says it ran and succeeded.
    Confirmed,
    /// Trusted evidence says it failed.
    Failed,
    /// Nobody can say: no result, an untrusted or contradictory one, an
    /// ambiguous ID or an interrupted answer. Never a reason to run it again.
    Unresolved,
}

/// Who a reported result comes from. The server decides this from the
/// authenticated caller and its policy. It deliberately cannot be
/// deserialized: nothing in a request body or in tool text can set it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Trust {
    /// A claim. The default, and what every transcript is today.
    #[default]
    Untrusted,
    /// The server has established that this authenticated caller runs the
    /// tools itself and that its results are receipts.
    TrustedExecutor,
}

/// What a result block says about its call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reported {
    Success,
    /// `is_error` is set.
    Error,
    /// `is_error` is not a boolean.
    Unreadable,
}

/// One tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActionRef {
    pub project_id: ProjectId,
    pub session_id: Option<SessionId>,
    /// Index in `messages` of the assistant turn that asked.
    pub turn: u32,
    /// The provider's ID for the call.
    pub native_id: NativeActionId,
    pub state: ActionState,
    /// Set exactly when the state is `Confirmed` or `Failed`.
    pub evidence_ref: Option<EvidenceRef>,
}

#[derive(Debug, Clone)]
struct Entry {
    action: ActionRef,
    /// The ID was used twice in this turn.
    ambiguous: bool,
    results: u32,
}

/// The tool calls of one conversation in one project and session.
#[derive(Debug, Clone)]
pub struct ActionLog {
    project_id: ProjectId,
    session_id: Option<SessionId>,
    entries: Vec<Entry>,
    /// Where each call is in `entries`.
    ids: BTreeMap<(NativeActionId, u32), usize>,
    unmatched: u32,
    untrusted: u32,
    unindexed: u32,
}

impl ActionLog {
    pub fn new(project_id: ProjectId, session_id: Option<SessionId>) -> Self {
        Self {
            project_id,
            session_id,
            entries: Vec::new(),
            ids: BTreeMap::new(),
            unmatched: 0,
            untrusted: 0,
            unindexed: 0,
        }
    }

    /// Records a call. A repeated ID in the same turn adds nothing and keeps
    /// what is already known, but no later result can be attributed to it.
    pub fn request(&mut self, turn: u32, native_id: NativeActionId) -> bool {
        if let Some(&at) = self.ids.get(&(native_id.clone(), turn)) {
            let entry = &mut self.entries[at];
            entry.ambiguous = true;
            if entry.action.state == ActionState::Requested {
                entry.action.state = ActionState::Unresolved;
            }
            return false;
        }
        let at = self.entries.len();
        self.ids.insert((native_id.clone(), turn), at);
        self.entries.push(Entry {
            action: ActionRef {
                project_id: self.project_id.clone(),
                session_id: self.session_id.clone(),
                turn,
                native_id,
                state: ActionState::Requested,
                evidence_ref: None,
            },
            ambiguous: false,
            results: 0,
        });
        true
    }

    /// Applies a result found in turn `turn`. It belongs to the latest earlier
    /// call with its ID, wherever it stands among other results. One that
    /// matches no call changes none. A second result for a call, even an equal
    /// one, leaves it unresolved.
    pub fn result(
        &mut self,
        turn: u32,
        native_id: &NativeActionId,
        reported: Reported,
        trust: Trust,
        evidence: EvidenceRef,
    ) {
        if trust == Trust::Untrusted {
            self.untrusted = self.untrusted.saturating_add(1);
        }
        let earlier = (native_id.clone(), 0)..(native_id.clone(), turn);
        let Some((_, &at)) = self.ids.range(earlier).next_back() else {
            self.unmatched = self.unmatched.saturating_add(1);
            return;
        };
        let entry = &mut self.entries[at];
        entry.results = entry.results.saturating_add(1);
        let proven = match reported {
            _ if trust != Trust::TrustedExecutor => None,
            _ if entry.ambiguous || entry.results > 1 => None,
            Reported::Success => Some(ActionState::Confirmed),
            Reported::Error => Some(ActionState::Failed),
            Reported::Unreadable => None,
        };
        entry.action.state = proven.unwrap_or(ActionState::Unresolved);
        entry.action.evidence_ref = proven.map(|_| evidence);
    }

    /// Counts a call or result whose ID cannot be kept as metadata.
    pub fn skip(&mut self) {
        self.unindexed = self.unindexed.saturating_add(1);
    }

    /// Leaves unresolved every call before turn `turn` that has no result.
    pub fn close_before(&mut self, turn: u32) {
        self.unresolve(|t| t < turn);
    }

    /// Leaves unresolved every open call of turn `turn`, whose answer was
    /// interrupted or cut off.
    pub fn interrupt(&mut self, turn: u32) {
        self.unresolve(|t| t == turn);
    }

    fn unresolve(&mut self, turns: impl Fn(u32) -> bool) {
        for entry in &mut self.entries {
            if entry.action.state == ActionState::Requested && turns(entry.action.turn) {
                entry.action.state = ActionState::Unresolved;
            }
        }
    }

    /// The calls, in the order they were made.
    pub fn actions(&self) -> impl Iterator<Item = &ActionRef> {
        self.entries.iter().map(|entry| &entry.action)
    }

    /// What may leave the process for run `run_id`.
    pub fn report(&self, run_id: RunId, trace_id: TraceId) -> ActionReport {
        ActionReport {
            run_id,
            trace_id,
            actions: self.actions().cloned().collect(),
            unmatched_results: self.unmatched,
            untrusted_results: self.untrusted,
            unindexed: self.unindexed,
        }
    }
}

/// Content-free description of one run's tool calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActionReport {
    pub run_id: RunId,
    pub trace_id: TraceId,
    pub actions: Vec<ActionRef>,
    /// Results that named no earlier call.
    pub unmatched_results: u32,
    /// Results taken as claims only.
    pub untrusted_results: u32,
    /// Calls and results with no usable ID.
    pub unindexed: u32,
}
