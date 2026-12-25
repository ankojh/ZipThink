//! One more call for a reply that only had the wrong format.
//!
//! [`repair`] takes the [`ValidationFailure`] of a reply nobody has seen, asks
//! the same target once more with [`repair_request`], as [`Kind::Repair`] on
//! the run's own budget, and puts the second reply through every check again.
//! A policy with `max_repairs: 0` turns it off. It logs nothing.

use zipthink_accounting::{Evidence, Reservation, Unbounded};
use zipthink_core::{
    ActionReport, AttemptId, BoxFuture, DeliveryState, ErrorCode, NativeEnvelope, RunError,
};
use zipthink_decision::{
    EvidenceText, FailureClass, Grounds, Profile, Reason, ValidatedDecision, ValidationFailure,
    generate, repair_request, validate,
};
use zipthink_providers::{Transport, header::HeaderMap};

use crate::{
    attempt::{Admit, Call, Coordinator, Kind},
    cancel::RunBudget,
    recovery::{Queue, may_replace},
};

/// Largest reply that is read.
const MAX_REPLY: usize = 1 << 20;

/// What an attempt cost, from its ID, status and body.
pub type Settle = dyn Fn(&AttemptId, u16, &[u8]) -> Option<Evidence> + Send + Sync;

/// A [`Settle`] that may borrow from its caller.
type Observer<'a> = dyn Fn(&AttemptId, u16, &[u8]) -> Option<Evidence> + Send + Sync + 'a;

/// What the repair call is made and checked with.
#[derive(Clone, Copy)]
pub struct RepairStep<'a> {
    pub coordinator: &'a Coordinator,
    /// The budget the first call was sent on. That attempt is finished.
    pub budget: &'a RunBudget,
    /// The request that got the rejected reply, as it was sent.
    pub sent: &'a NativeEnvelope,
    /// The connection it was sent on.
    pub transport: &'a Transport,
    pub headers: &'a HeaderMap,
    pub data_class: &'a str,
    pub origin: Option<&'a str>,
    /// The tool calls of the run.
    pub actions: &'a ActionReport,
    /// The price bound of the repair request, as `RateSheet::upper_bound`.
    pub price: &'a (dyn Fn(&NativeEnvelope) -> Result<Reservation, Unbounded> + Send + Sync),
    /// The queue of the first call, as [`Call::admit`].
    pub admit: Option<&'a Queue>,
    /// What the second attempt cost, from its status and body. `None` keeps
    /// its hold as unresolved.
    pub settle: &'a Observer<'a>,
    pub profile: &'static Profile,
    /// The same sources, receipts and artifacts the first reply was checked
    /// against.
    pub grounds: Grounds<'a>,
    pub evidence: &'a dyn EvidenceText,
}

/// Why no repair was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocked {
    /// The failure is not one of format, or there is no record to correct.
    NotRepairable,
    /// Something reached the client, a tool may have acted, a cost is unknown
    /// or the run is cancelled.
    Unsafe,
    /// No repair, extra call, time or money is left.
    NoBudget,
}

#[derive(Debug)]
pub enum RepairError {
    /// Nothing was sent. The failure is the first reply's.
    Blocked(Blocked, ValidationFailure),
    /// The second reply failed too. There is no third.
    Exhausted(ValidationFailure),
    /// The repair call gave no reply to check.
    Call(RunError),
    /// The provider answered it with this error status.
    Status(u16),
}

impl RepairError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Blocked(Blocked::NotRepairable, _) => "repair_not_applicable",
            Self::Blocked(Blocked::Unsafe, _) => "repair_unsafe",
            Self::Blocked(Blocked::NoBudget, _) => "repair_unaffordable",
            Self::Exhausted(_) => "repair_exhausted",
            Self::Call(_) | Self::Status(_) => "repair_call_failed",
        }
    }
}

#[derive(Debug)]
pub struct RepairOutcome {
    pub result: Result<ValidatedDecision, RepairError>,
    /// Whether the run may still be answered by one direct call instead. Never
    /// after a refusal, a tool request, commitment, cancellation or an unknown
    /// cost. The fallback path decides whether it does.
    pub fallback_permitted: bool,
}

/// Tries once to get a reply that passes, after `failure`.
pub async fn repair(failure: ValidationFailure, step: RepairStep<'_>) -> RepairOutcome {
    // A refusal or a tool request is an answer, not something to route around.
    let mut declined = declined(&failure);
    let result = attempt(failure, step).await;
    if let Err(RepairError::Exhausted(second)) = &result {
        declined |= self::declined(second);
    }
    let fallback_permitted = result.is_err()
        && !declined
        && may_replace(step.budget, step.actions)
        && !step.budget.remaining().is_zero();
    RepairOutcome {
        result,
        fallback_permitted,
    }
}

fn declined(failure: &ValidationFailure) -> bool {
    matches!(failure.error.reason, Reason::Refused | Reason::NativeAction)
}

async fn attempt(
    failure: ValidationFailure,
    step: RepairStep<'_>,
) -> Result<ValidatedDecision, RepairError> {
    let budget = step.budget;
    let blocked = |why, failure| Err(RepairError::Blocked(why, failure));
    if failure.class != FailureClass::Repairable {
        return blocked(Blocked::NotRepairable, failure);
    }
    // A request with tools may act again, and a stream is read as it comes.
    let sent = serde_json::from_slice::<serde_json::Value>(step.sent.bytes()).ok();
    let read_only = sent.is_some_and(|body| {
        body["tools"].as_array().is_none_or(Vec::is_empty) && body["stream"] != true
    });
    if !read_only || !may_replace(budget, step.actions) {
        return blocked(Blocked::Unsafe, failure);
    }
    if budget.repairs_left() == 0 || budget.extras_left() == 0 || budget.remaining().is_zero() {
        return blocked(Blocked::NoBudget, failure);
    }
    let protocol = step.sent.protocol();
    let native = repair_request(&failure, step.sent.bytes())
        .and_then(|body| NativeEnvelope::parse(protocol, body).ok());
    let Some(native) = native else {
        return blocked(Blocked::NotRepairable, failure);
    };

    let bound = (step.price)(&native);
    let queued = step
        .admit
        .map(|queue| move || -> BoxFuture<'_, _> { queue() });
    let call = Call {
        kind: Kind::Repair,
        transport: step.transport,
        native: &native,
        headers: step.headers,
        data_class: step.data_class,
        origin: step.origin,
        bound: &bound,
        admit: queued.as_ref().map(|queued| queued as Admit<'_>),
    };
    let mut attempt = match step.coordinator.dispatch(budget, call).await {
        Ok(attempt) => attempt,
        Err(error) if error.safe().delivery == DeliveryState::NotSent => {
            return match error.safe().code {
                ErrorCode::BudgetExceeded | ErrorCode::Deadline => {
                    blocked(Blocked::NoBudget, failure)
                }
                ErrorCode::Cancelled | ErrorCode::Conflict => blocked(Blocked::Unsafe, failure),
                _ => Err(RepairError::Call(error)),
            };
        }
        Err(error) => return Err(RepairError::Call(error)),
    };
    let id = attempt.id().clone();
    let status = attempt.status();
    let body = match attempt.read_to_end(MAX_REPLY).await {
        Ok(body) => body,
        Err(error) => {
            attempt.finish(None).await.map_err(RepairError::Call)?;
            return Err(RepairError::Call(error));
        }
    };
    let evidence = (step.settle)(&id, status, &body);
    attempt.finish(evidence).await.map_err(RepairError::Call)?;
    if !(200..300).contains(&status) {
        return Err(RepairError::Status(status));
    }
    let reply = generate(step.profile, &body, true, step.grounds.sources);
    validate(reply.outcome, &step.grounds, step.evidence).map_err(RepairError::Exhausted)
}
