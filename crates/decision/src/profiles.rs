//! What each task and profile version requires, as data. A prompt, the checks
//! and a template read the same tables.

use serde::Serialize;

use crate::types::{DecisionError, DecisionV1, Reason, Status, Task};

/// A list field of the record, in the order a reader should meet them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Slot {
    Findings,
    Exceptions,
    Recommendations,
    ActionsTaken,
    Unknowns,
    NeedsContext,
    Artifacts,
}

impl Slot {
    pub const ALL: [Slot; 7] = [
        Self::Findings,
        Self::Exceptions,
        Self::Recommendations,
        Self::ActionsTaken,
        Self::Unknowns,
        Self::NeedsContext,
        Self::Artifacts,
    ];

    /// The field's name in the record.
    pub fn field(self) -> &'static str {
        match self {
            Self::Findings => "findings",
            Self::Exceptions => "exceptions",
            Self::Recommendations => "recommendations",
            Self::ActionsTaken => "actions_taken",
            Self::Unknowns => "unknowns",
            Self::NeedsContext => "needs_context",
            Self::Artifacts => "artifacts",
        }
    }

    pub fn len(self, record: &DecisionV1) -> usize {
        match self {
            Self::Findings => record.findings.len(),
            Self::Exceptions => record.exceptions.len(),
            Self::Recommendations => record.recommendations.len(),
            Self::ActionsTaken => record.actions_taken.len(),
            Self::Unknowns => record.unknowns.len(),
            Self::NeedsContext => record.needs_context.len(),
            Self::Artifacts => record.artifacts.len(),
        }
    }
}

/// The obligations of one status.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct StatusRule {
    pub status: Status,
    /// Whether the task counts as answered.
    pub complete: bool,
    /// Each must be filled.
    pub require: &'static [Slot],
    /// At least one must be filled, if any are listed.
    pub require_any: &'static [Slot],
    /// Each must be empty.
    pub forbid: &'static [Slot],
    /// The least number of different citations in the findings.
    pub min_citations: usize,
    /// Needs a trusted change followed by a trusted successful check.
    pub verification: bool,
    /// The statuses an earlier record of the task may have had.
    pub follows: &'static [Status],
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Profile {
    pub task: Task,
    pub version: u32,
    pub statuses: &'static [StatusRule],
    /// Advice that no check has verified needs a stated unknown.
    pub advice_needs_unknown: bool,
}

use Slot::{
    ActionsTaken, Artifacts, Exceptions, Findings, NeedsContext, Recommendations, Unknowns,
};

/// Every status but `Refused`: nothing follows a refusal.
const OPEN: &[Status] = &[
    Status::Answered,
    Status::Diagnosed,
    Status::Verified,
    Status::Conflict,
    Status::Uncertain,
    Status::Incomplete,
    Status::ClarificationNeeded,
];

const fn rule(status: Status, require: &'static [Slot]) -> StatusRule {
    StatusRule {
        status,
        complete: false,
        require,
        require_any: &[],
        forbid: &[],
        min_citations: 0,
        verification: false,
        follows: OPEN,
    }
}

/// A complete status never has context outstanding.
const fn complete(status: Status, require: &'static [Slot]) -> StatusRule {
    StatusRule {
        complete: true,
        forbid: &[NeedsContext],
        ..rule(status, require)
    }
}

const ANSWERED: StatusRule = complete(Status::Answered, &[Findings]);
const DIAGNOSED: StatusRule = complete(Status::Diagnosed, &[Findings]);
/// A correction is verified only after a diagnosis.
const VERIFIED: StatusRule = StatusRule {
    verification: true,
    follows: &[Status::Diagnosed, Status::Verified],
    ..complete(Status::Verified, &[Findings, ActionsTaken])
};
const CONFLICT: StatusRule = StatusRule {
    min_citations: 2,
    ..rule(Status::Conflict, &[Findings, Unknowns])
};
const UNCERTAIN: StatusRule = rule(Status::Uncertain, &[Unknowns]);
const INCOMPLETE: StatusRule = StatusRule {
    require_any: &[NeedsContext, Unknowns],
    ..rule(Status::Incomplete, &[])
};
const CLARIFICATION: StatusRule = rule(Status::ClarificationNeeded, &[Unknowns]);
const REFUSED: StatusRule = StatusRule {
    forbid: &[
        Findings,
        Exceptions,
        Recommendations,
        ActionsTaken,
        NeedsContext,
        Artifacts,
    ],
    follows: &[
        Status::Answered,
        Status::Diagnosed,
        Status::Verified,
        Status::Conflict,
        Status::Uncertain,
        Status::Incomplete,
        Status::ClarificationNeeded,
        Status::Refused,
    ],
    ..rule(Status::Refused, &[])
};

const ANSWERING: &[StatusRule] = &[
    ANSWERED,
    CONFLICT,
    UNCERTAIN,
    INCOMPLETE,
    CLARIFICATION,
    REFUSED,
];

const fn answering(task: Task) -> Profile {
    Profile {
        task,
        version: 1,
        statuses: ANSWERING,
        advice_needs_unknown: false,
    }
}

static PROFILES: [Profile; 4] = [
    Profile {
        task: Task::ExplainCiFailure,
        version: 1,
        statuses: &[
            DIAGNOSED,
            VERIFIED,
            CONFLICT,
            UNCERTAIN,
            INCOMPLETE,
            CLARIFICATION,
            REFUSED,
        ],
        advice_needs_unknown: true,
    },
    answering(Task::CitedAnswer),
    answering(Task::Review),
    answering(Task::ShortAnswer),
];

/// Every profile of every version.
pub fn profiles() -> &'static [Profile] {
    &PROFILES
}

pub fn profile(task: Task, version: u32) -> Option<&'static Profile> {
    PROFILES
        .iter()
        .find(|p| p.task == task && p.version == version)
}

impl Profile {
    pub fn rule(&self, status: Status) -> Option<&'static StatusRule> {
        self.statuses.iter().find(|r| r.status == status)
    }

    /// Whether a record of status `to` may follow one of status `from` in the
    /// same task. `None` is the first record.
    pub fn transition(&self, from: Option<Status>, to: Status) -> Result<(), DecisionError> {
        let refuse = |reason| Err(DecisionError::new("status", reason));
        match (self.rule(to), from) {
            (None, _) => refuse(Reason::StatusNotAllowed),
            (Some(rule), Some(from)) if !rule.follows.contains(&from) => refuse(Reason::Transition),
            _ => Ok(()),
        }
    }
}
