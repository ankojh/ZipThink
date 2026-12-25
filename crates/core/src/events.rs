//! The content-free view of a run: its timeline, attempts, costs and outcomes.
//!
//! Every type here is an allowlist of what may be exported. Nothing holds a
//! prompt, an answer, a tool argument or a key. A store supplies the records and
//! [`fold`] turns them into the view that the API and `inspect` both show.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    error::{DeliveryState, Stage},
    id::{AttemptId, EvidenceRef, ReasonCode, RunId, SourceRef},
    policy::Usd,
    ports::{Event, EventKind},
    record::AttemptState,
    run::{TaskOutcome, Usage},
};

/// The route chosen for a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Route {
    pub model: String,
    /// [`PolicyV1::revision`](crate::PolicyV1::revision) of the settings used.
    pub policy_revision: String,
    pub policy_mode: String,
}

/// Why the model was chosen, and what else was considered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RouteChoice {
    #[serde(flatten)]
    pub route: Route,
    /// Only `caller_requested` today: the requested model is forwarded.
    pub reason: &'static str,
    /// Other models that were considered. None today.
    pub alternatives: Vec<String>,
}

impl From<Route> for RouteChoice {
    fn from(route: Route) -> Self {
        Self {
            route,
            reason: "caller_requested",
            alternatives: Vec::new(),
        }
    }
}

/// One safe step of a run's timeline.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Step {
    /// The event's sequence number. 0 for the route choice.
    pub seq: u64,
    pub at_unix_ms: u64,
    pub stage: Stage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<AttemptId>,
    #[serde(flatten)]
    pub detail: Detail,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Detail {
    RouteChoice(RouteChoice),
    /// A send and its progress.
    Attempt {
        phase: EventKind,
    },
    Usage {
        usage: Usage,
    },
    /// A further attempt of the same run, numbered from 2.
    Retry {
        number: u32,
    },
    Cancellation {
        reason_code: ReasonCode,
    },
    /// How the transport ended. It says nothing about the task.
    Terminal {
        failed: bool,
        delivery: Option<DeliveryState>,
        reason_code: Option<ReasonCode>,
    },
    /// Anything else, such as admission or a failed capture.
    Stage {
        kind: EventKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason_code: Option<ReasonCode>,
    },
}

/// Transport state: what happened on the wire, never whether the task succeeded.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TransportState {
    /// `None` until a terminal event is recorded.
    pub delivery: Option<DeliveryState>,
    pub reason_code: Option<ReasonCode>,
}

/// Where the ledger holds an attempt's money.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldFact {
    Held,
    Released,
    Settled,
}

/// What the ledger records for one attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChargeFacts {
    pub hold: HoldFact,
    pub bound: Usd,
    /// The journal's total for the attempt, counted once per source.
    pub spent: Usd,
    /// Whether the provider confirmed the settled cost.
    pub confirmed: bool,
    /// An estimated total from usage that did not settle.
    pub estimate: Option<Usd>,
}

/// What an attempt on a local connection adds to the record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalAttempt {
    pub connection: String,
    pub model_digest: String,
    /// From dispatch to the end of the answer, waiting included. It is not
    /// compute time.
    pub elapsed_ms: Option<u64>,
}

/// One attempt as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptFacts {
    pub id: AttemptId,
    pub run_id: RunId,
    pub state: AttemptState,
    pub created_at_unix_ms: u64,
    pub dispatched_at_unix_ms: Option<u64>,
    pub charge: Option<ChargeFacts>,
    /// Evidence that the ledger kept for review instead of applying.
    pub conflicts: u32,
    pub local: Option<LocalAttempt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CostStatus {
    Known,
    /// Sent, or possibly sent, with no settled cost.
    Unresolved,
    /// Reserved and not yet sent.
    Pending,
    /// Never sent, so it cost nothing.
    NotSent,
}

/// Why a known amount is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CostBasis {
    /// The provider confirmed it.
    Receipt,
    /// Priced locally from the provider's usage counters.
    Usage,
    /// A local runtime is never priced, so it charges nothing.
    Local,
}

/// Amounts are nanodollars. `None` means not known, never zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttemptCost {
    pub status: CostStatus,
    pub amount_nanousd: Option<Usd>,
    pub basis: Option<CostBasis>,
    pub estimated_nanousd: Option<Usd>,
    /// The most an unresolved or pending attempt was held for.
    pub reserved_bound_nanousd: Option<Usd>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AttemptView {
    pub attempt_id: AttemptId,
    /// From 1, in creation order.
    pub number: u32,
    pub state: &'static str,
    pub created_at_unix_ms: u64,
    pub dispatched_at_unix_ms: Option<u64>,
    pub cost: AttemptCost,
    pub usage: Option<Usage>,
    pub ledger_conflict: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local: Option<LocalAttempt>,
}

/// Known, estimated and unresolved money, kept apart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Costs {
    /// The sum of settled charges. `None` if nothing is known.
    pub known_nanousd: Option<Usd>,
    pub estimated_nanousd: Option<Usd>,
    pub unresolved_attempts: u32,
    /// The most the unresolved attempts were held for. `None` if there are none
    /// or one has no recorded bound.
    pub unresolved_bound_nanousd: Option<Usd>,
    pub pending_attempts: u32,
    pub ledger_conflicts: u32,
}

/// Saturates at the largest amount.
fn add(total: Option<Usd>, more: Usd) -> Option<Usd> {
    let sum = total.map_or(0, Usd::nanos).saturating_add(more.nanos());
    Usd::from_nanos(sum.min(i64::MAX as u64))
}

fn cost(attempt: &AttemptFacts) -> AttemptCost {
    let mut cost = AttemptCost {
        status: CostStatus::Unresolved,
        amount_nanousd: None,
        basis: None,
        estimated_nanousd: None,
        reserved_bound_nanousd: None,
    };
    let unsent = attempt.dispatched_at_unix_ms.is_none();
    match &attempt.charge {
        Some(charge) if charge.hold == HoldFact::Settled => {
            cost.status = CostStatus::Known;
            cost.amount_nanousd = Some(charge.spent);
            cost.basis = Some(if attempt.local.is_some() {
                CostBasis::Local
            } else if charge.confirmed {
                CostBasis::Receipt
            } else {
                CostBasis::Usage
            });
        }
        Some(charge) if charge.hold == HoldFact::Released => {
            cost.status = CostStatus::NotSent;
            cost.amount_nanousd = Some(Usd::default());
        }
        charge => {
            if attempt.state == AttemptState::Reserved {
                cost.status = CostStatus::Pending;
            } else if charge.is_none() && unsent && attempt.state == AttemptState::Completed {
                cost.status = CostStatus::NotSent;
                cost.amount_nanousd = Some(Usd::default());
            }
            if let Some(charge) = charge {
                cost.reserved_bound_nanousd = Some(charge.bound);
                cost.estimated_nanousd = charge.estimate;
            }
        }
    }
    cost
}

impl Costs {
    /// Sums attempts, each counted once however often it is listed.
    pub fn of<'a>(attempts: impl IntoIterator<Item = &'a AttemptFacts>) -> Self {
        let mut seen = BTreeSet::new();
        let mut total = Self::default();
        let mut unbounded = false;
        for attempt in attempts {
            if !seen.insert(&attempt.id) {
                continue;
            }
            total.ledger_conflicts = total.ledger_conflicts.saturating_add(attempt.conflicts);
            let cost = cost(attempt);
            if let Some(amount) = cost.amount_nanousd {
                total.known_nanousd = add(total.known_nanousd, amount);
            }
            if let Some(estimate) = cost.estimated_nanousd {
                total.estimated_nanousd = add(total.estimated_nanousd, estimate);
            }
            match cost.status {
                CostStatus::Pending => total.pending_attempts += 1,
                CostStatus::Unresolved => {
                    total.unresolved_attempts += 1;
                    match cost.reserved_bound_nanousd {
                        Some(bound) => {
                            total.unresolved_bound_nanousd =
                                add(total.unresolved_bound_nanousd, bound);
                        }
                        None => unbounded = true,
                    }
                }
                CostStatus::Known | CostStatus::NotSent => {}
            }
        }
        if unbounded {
            total.unresolved_bound_nanousd = None;
        }
        total
    }
}

/// Times from the run's admission.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Timing {
    pub first_content_ms: Option<u64>,
    /// Until the terminal event.
    pub total_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Fold {
    pub transport: TransportState,
    pub timing: Timing,
    pub cost: Costs,
    pub attempts: Vec<AttemptView>,
    pub timeline: Vec<Step>,
}

/// Folds one run's records. Events are taken in increasing sequence, once each;
/// records of another run are ignored.
pub fn fold(
    run: &RunId,
    admitted_at_unix_ms: u64,
    route: Option<&Route>,
    events: &[(u64, Event)],
    attempts: &[AttemptFacts],
) -> Fold {
    let mut events: Vec<_> = events.iter().filter(|(_, e)| &e.run_id == run).collect();
    events.sort_by_key(|(seq, _)| *seq);
    events.dedup_by_key(|(seq, _)| *seq);
    let mut attempts: Vec<_> = attempts.iter().filter(|a| &a.run_id == run).collect();
    attempts.sort_by_key(|a| (a.created_at_unix_ms, &a.id));
    attempts.dedup_by_key(|a| &a.id);

    let mut timeline: Vec<Step> = route
        .map(|route| Step {
            seq: 0,
            at_unix_ms: admitted_at_unix_ms,
            stage: Stage::Policy,
            attempt_id: None,
            detail: Detail::RouteChoice(route.clone().into()),
        })
        .into_iter()
        .collect();
    let mut transport = TransportState::default();
    let mut timing = Timing::default();
    let mut named = BTreeSet::new();
    for (seq, event) in &events {
        let mut push = |detail| {
            timeline.push(Step {
                seq: *seq,
                at_unix_ms: event.at_unix_ms,
                stage: event.stage,
                attempt_id: event.attempt_id.clone(),
                detail,
            });
        };
        let since = event.at_unix_ms.saturating_sub(admitted_at_unix_ms);
        if let Some(attempt) = &event.attempt_id
            && named.insert(attempt)
            && named.len() > 1
        {
            push(Detail::Retry {
                number: u32::try_from(named.len()).unwrap_or(u32::MAX),
            });
        }
        if let Some(usage) = event.usage {
            push(Detail::Usage { usage });
        }
        match event.kind {
            EventKind::DispatchIntent | EventKind::FirstUpstreamEvent | EventKind::FirstContent => {
                if event.kind == EventKind::FirstContent {
                    timing.first_content_ms.get_or_insert(since);
                }
                push(Detail::Attempt { phase: event.kind });
            }
            // A failed capture is not the end of the run.
            EventKind::Failed if event.stage == Stage::Storage => push(Detail::Stage {
                kind: event.kind,
                reason_code: event.reason_code.clone(),
            }),
            EventKind::Delivered | EventKind::Failed => {
                let reason = event.reason_code.as_ref();
                if let Some(reason) = reason
                    && matches!(reason.as_str(), "client_disconnected" | "deadline")
                {
                    push(Detail::Cancellation {
                        reason_code: reason.clone(),
                    });
                }
                timing.total_ms = Some(since);
                transport = TransportState {
                    delivery: event.delivery,
                    reason_code: event.reason_code.clone(),
                };
                push(Detail::Terminal {
                    failed: event.kind == EventKind::Failed,
                    delivery: event.delivery,
                    reason_code: event.reason_code.clone(),
                });
            }
            _ => push(Detail::Stage {
                kind: event.kind,
                reason_code: event.reason_code.clone(),
            }),
        }
    }

    let views = attempts
        .iter()
        .zip(1..)
        .map(|(attempt, number)| AttemptView {
            attempt_id: attempt.id.clone(),
            number,
            state: attempt.state.as_str(),
            created_at_unix_ms: attempt.created_at_unix_ms,
            dispatched_at_unix_ms: attempt.dispatched_at_unix_ms,
            cost: cost(attempt),
            usage: events
                .iter()
                .rev()
                .find(|(_, e)| e.attempt_id.as_ref() == Some(&attempt.id) && e.usage.is_some())
                .and_then(|(_, e)| e.usage),
            ledger_conflict: attempt.conflicts > 0,
            local: attempt.local.clone().map(|local| LocalAttempt {
                elapsed_ms: events
                    .iter()
                    .rev()
                    .find(|(_, e)| {
                        e.attempt_id.as_ref() == Some(&attempt.id)
                            && matches!(e.kind, EventKind::Delivered | EventKind::Failed)
                    })
                    .zip(attempt.dispatched_at_unix_ms)
                    .map(|((_, e), from)| e.at_unix_ms.saturating_sub(from)),
                ..local
            }),
        })
        .collect();
    Fold {
        transport,
        timing,
        cost: Costs::of(attempts.iter().copied()),
        attempts: views,
        timeline,
    }
}

/// Who states an outcome. Neither one is the transport state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeKind {
    /// The caller's own judgement of the task.
    Caller,
    /// A test or grader's result.
    Evaluator,
}

impl OutcomeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Caller => "caller",
            Self::Evaluator => "evaluator",
        }
    }
}

/// A typed outcome to record for a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutcomeWrite {
    pub kind: OutcomeKind,
    /// `unknown` withdraws an earlier result of this kind.
    pub result: TaskOutcome,
    pub source: SourceRef,
    pub evidence: EvidenceRef,
}

/// One stored revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outcome {
    pub revision: u64,
    pub kind: OutcomeKind,
    pub result: TaskOutcome,
    pub source: SourceRef,
    pub evidence: EvidenceRef,
    pub recorded_at_unix_ms: u64,
}

/// What is known about a task. A task counts once, whatever its number of runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TaskResult {
    /// The active caller outcome if it is not `unknown`, else the active
    /// evaluator result, else `unknown`.
    pub success: TaskOutcome,
    pub caller_outcome: Option<Outcome>,
    pub evaluator_result: Option<Outcome>,
}

impl TaskResult {
    /// The latest revision of each kind is the active one.
    pub fn of(revisions: impl IntoIterator<Item = Outcome>) -> Self {
        let mut result = Self::default();
        for outcome in revisions {
            let active = match outcome.kind {
                OutcomeKind::Caller => &mut result.caller_outcome,
                OutcomeKind::Evaluator => &mut result.evaluator_result,
            };
            if active
                .as_ref()
                .is_none_or(|a| a.revision < outcome.revision)
            {
                *active = Some(outcome);
            }
        }
        result.success = [&result.caller_outcome, &result.evaluator_result]
            .into_iter()
            .flatten()
            .map(|outcome| outcome.result)
            .find(|result| *result != TaskOutcome::Unknown)
            .unwrap_or_default();
        result
    }
}
