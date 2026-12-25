//! The run's shared state: counters, commitment, cancellation and the deadline
//! that every wait of the run is bound to.

use std::{
    future::Future,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use zipthink_accounting::DispatchGate;
use zipthink_core::{
    AttemptId, Clock, DeliveryState, ErrorCode, JobId, PolicyV1, ProjectId, RetryClass, RunError,
    RunId, RunRequest, Stage, TraceId, policy::Mode,
};
use zipthink_providers::CancellationToken;

use crate::attempt::{Guard, Kind};

/// Which run a budget belongs to. With a ledger, the run must already be
/// admitted in its store.
#[derive(Debug, Clone)]
pub struct RunSpec {
    pub project: ProjectId,
    pub run: RunId,
    pub job: Option<JobId>,
    pub trace: TraceId,
}

pub(crate) struct State {
    pub main_started: bool,
    /// The next main call is a changed request, which the switch may refuse.
    pub optimized_main: bool,
    extras_left: u32,
    recoveries_left: u32,
    repairs_left: u32,
    committed: bool,
    /// A main answer may have been produced or charged without our knowing its
    /// result, so nothing may replace it.
    pub ambiguous: bool,
    pub unresolved: Vec<AttemptId>,
    /// Attempts marked for sending that have not ended.
    pub open: u32,
    /// The main call's cost, held before a helper spends.
    pub main_hold: Option<Guard>,
    pub gate: Option<DispatchGate>,
    /// The admitted run, for an injected provider.
    pub request: Option<Arc<RunRequest>>,
}

pub(crate) struct Shared {
    pub spec: RunSpec,
    pub policy: Arc<PolicyV1>,
    pub clock: Arc<dyn Clock>,
    /// Monotonic.
    pub deadline: Duration,
    pub cancel: CancellationToken,
    pub state: Mutex<State>,
}

impl Shared {
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The one budget of a run. Clones share it.
#[derive(Clone)]
pub struct RunBudget(pub(crate) Arc<Shared>);

impl RunBudget {
    /// The deadline runs from now. Cancelling `parent` cancels the run. In
    /// observe mode there are no extra calls, whatever the limit says.
    pub(crate) fn new(
        spec: RunSpec,
        policy: Arc<PolicyV1>,
        clock: Arc<dyn Clock>,
        parent: &CancellationToken,
    ) -> Result<Self, RunError> {
        let now = clock
            .now()
            .map_err(|_| RunError::new(ErrorCode::Internal, spec.trace.clone()))?;
        let deadline = now
            .monotonic
            .saturating_add(Duration::from_millis(policy.deadline_ms));
        let state = State {
            main_started: false,
            optimized_main: false,
            extras_left: match policy.mode {
                Mode::Observe => 0,
                _ => policy.max_extra_calls,
            },
            recoveries_left: policy.max_recovery_rounds,
            repairs_left: policy.max_repairs,
            committed: false,
            ambiguous: false,
            unresolved: Vec::new(),
            open: 0,
            main_hold: None,
            gate: None,
            request: None,
        };
        Ok(Self(Arc::new(Shared {
            spec,
            policy,
            clock,
            deadline,
            cancel: parent.child_token(),
            state: Mutex::new(state),
        })))
    }

    /// Keeps the admitted run, which an injected provider is given. Without
    /// it, a budget's calls through one are refused as not sent.
    pub fn with_request(self, request: RunRequest) -> Self {
        self.0.state().request = Some(Arc::new(request));
        self
    }

    /// Runs `gate` in the ledger transaction that records each later dispatch
    /// intent of this run. If it fails, nothing is sent. A run with a gate and
    /// no durable ledger sends nothing.
    pub fn gate_dispatch(&self, gate: DispatchGate) {
        self.0.state().gate = Some(gate);
    }

    pub fn trace_id(&self) -> &TraceId {
        &self.0.spec.trace
    }

    pub(crate) fn optimized_main(&self, optimized: bool) {
        self.0.state().optimized_main = optimized;
    }

    pub fn main_started(&self) -> bool {
        self.0.state().main_started
    }

    pub fn extras_left(&self) -> u32 {
        self.0.state().extras_left
    }

    pub fn recoveries_left(&self) -> u32 {
        self.0.state().recoveries_left
    }

    pub fn repairs_left(&self) -> u32 {
        self.0.state().repairs_left
    }

    /// Attempts of this run that ended without a settled cost.
    pub fn unresolved(&self) -> Vec<AttemptId> {
        self.0.state().unresolved.clone()
    }

    /// Whether the main call was sent, no sent attempt is still being read and
    /// every one that ended has a known cost.
    pub fn is_settled(&self) -> bool {
        let state = self.0.state();
        state.main_started && state.open == 0 && state.unresolved.is_empty()
    }

    pub fn is_committed(&self) -> bool {
        self.0.state().committed
    }

    /// From now on no attempt starts: the client is about to see a response.
    pub fn commit(&self) {
        self.0.state().committed = true;
    }

    pub fn cancel(&self) {
        self.0.cancel.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancel.is_cancelled()
    }

    /// Cancelled with the run. Give it to child work.
    pub fn token(&self) -> CancellationToken {
        self.0.cancel.child_token()
    }

    /// Time left before the deadline; zero if the clock cannot be read.
    pub fn remaining(&self) -> Duration {
        self.0.clock.now().map_or(Duration::ZERO, |now| {
            self.0.deadline.saturating_sub(now.monotonic)
        })
    }

    /// Runs `work`, a queue wait or a timer, until the run is cancelled or out
    /// of time. Then `work` is dropped.
    pub async fn wait<F: Future>(&self, work: F) -> Result<F::Output, RunError> {
        self.check()?;
        tokio::select! {
            biased;
            () = self.0.cancel.cancelled() => Err(self.cancelled()),
            _ = self.0.clock.sleep_until(self.0.deadline) => Err(self.expired()),
            output = work => Ok(output),
        }
    }

    pub(crate) fn check(&self) -> Result<(), RunError> {
        if self.is_cancelled() {
            Err(self.cancelled())
        } else if self.remaining().is_zero() {
            Err(self.expired())
        } else {
            Ok(())
        }
    }

    /// [`RunBudget::check`], and that a response is not already committed.
    pub(crate) fn may_dispatch(&self) -> Result<(), RunError> {
        self.check()?;
        if self.is_committed() {
            return Err(self.refused(ErrorCode::Conflict, "attempt", "response_committed"));
        }
        Ok(())
    }

    /// Takes the counters for one attempt, all or none. They return unless the
    /// claim is confirmed, so two callers cannot both take the last one.
    pub(crate) fn claim(&self, kind: Kind, retry: bool) -> Result<Claim, RunError> {
        let mut state = self.0.state();
        if kind.answers() && state.ambiguous {
            return Err(self.refused(ErrorCode::Conflict, "attempt", "unknown_status"));
        }
        let main = kind == Kind::Main && !retry && !state.main_started;
        let extra = !main;
        let recovery = kind == Kind::Recovery && !retry;
        let repair = kind == Kind::Repair && !retry;
        let exhausted = |reason| Err(self.refused(ErrorCode::BudgetExceeded, "budget", reason));
        if extra && state.extras_left == 0 {
            return exhausted("extra_calls_exhausted");
        }
        if recovery && state.recoveries_left == 0 {
            return exhausted("recovery_rounds_exhausted");
        }
        if repair && state.repairs_left == 0 {
            return exhausted("repairs_exhausted");
        }
        state.main_started |= main;
        state.extras_left -= u32::from(extra);
        state.recoveries_left -= u32::from(recovery);
        state.repairs_left -= u32::from(repair);
        Ok(Claim {
            budget: self.clone(),
            main,
            extra,
            recovery,
            repair,
            confirmed: false,
        })
    }

    pub(crate) fn cancelled(&self) -> RunError {
        RunError::new(ErrorCode::Cancelled, self.trace_id().clone())
            .with_retry(RetryClass::Never)
            .with_delivery(DeliveryState::NotSent)
    }

    pub(crate) fn expired(&self) -> RunError {
        RunError::new(ErrorCode::Deadline, self.trace_id().clone())
            .with_retry(RetryClass::Never)
            .with_delivery(DeliveryState::NotSent)
    }

    pub(crate) fn refused(
        &self,
        code: ErrorCode,
        field: &'static str,
        reason: &'static str,
    ) -> RunError {
        RunError::new(code, self.trace_id().clone())
            .with_stage(Stage::Budget)
            .with_delivery(DeliveryState::NotSent)
            .with_field(field, reason)
    }
}

pub(crate) struct Claim {
    budget: RunBudget,
    pub main: bool,
    extra: bool,
    recovery: bool,
    repair: bool,
    confirmed: bool,
}

impl Claim {
    pub fn confirm(mut self) {
        self.confirmed = true;
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if self.confirmed {
            return;
        }
        let mut state = self.budget.0.state();
        state.main_started &= !self.main;
        state.extras_left += u32::from(self.extra);
        state.recoveries_left += u32::from(self.recovery);
        state.repairs_left += u32::from(self.repair);
    }
}
