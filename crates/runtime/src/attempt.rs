//! One attempt, from the counters to settlement:
//! queued, reserved, sent, streaming, then finished or unresolved.
//!
//! Every ledger write that follows a possible send runs in its own tracked
//! task, so a caller that goes away (a client disconnect) cannot lose it.

use std::{future::Future, sync::Arc, time::Duration};

use bytes::Bytes;
use tokio::runtime::Handle;
use tokio_util::task::TaskTracker;
use zipthink_accounting::{
    Evidence, Ledger, LedgerError, Receipt, Reservation, Reserve, Settlement, Unbounded,
};
use zipthink_core::{
    AttemptId, BoxFuture, Clock, DeliveryState, Denial, ErrorCode, Limit, NativeEnvelope, PolicyV1,
    ProjectId, RetryClass, RunError, Stage, StoreError, UpstreamRequestId,
    config::LOCAL_RATE_PREFIX,
    policy::{Storage, Usd},
};
use zipthink_providers::{
    CancellationToken, SendRequest, Transport, UpstreamResponse, header::HeaderMap,
};

use crate::{
    cancel::{RunBudget, RunSpec, Shared},
    meter::{Labels, Latency, Meter, Metric, Outcome},
    queue::{Class, PermitSet, Refused, Scheduler},
    switch::{REFUSED, Switch},
};

/// Wait before a safe retry when the provider names none.
const BACKOFF: Duration = Duration::from_millis(500);

/// Why a call is made. Only the first [`Kind::Main`] is not an extra call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Main,
    Compressor,
    Renderer,
    Recovery,
    Repair,
    Fallback,
}

impl Kind {
    /// Whether it produces the answer, so must not replace one whose fate is
    /// unknown.
    pub(crate) fn answers(self) -> bool {
        !matches!(self, Self::Compressor | Self::Renderer)
    }
}

/// Where an attempt stands. Commitment and cancellation are flags of the run,
/// not states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Queued,
    Reserved,
    /// Marked for dispatch: the provider may have the request.
    Sent,
    /// A response head arrived.
    Streaming,
    /// Settled, or released unsent.
    Finished,
    Unresolved,
}

impl Phase {
    fn can_become(self, next: Self) -> bool {
        use Phase::{Finished, Queued, Reserved, Sent, Streaming, Unresolved};
        matches!(
            (self, next),
            (Queued, Reserved | Finished)
                | (Reserved, Sent | Finished)
                | (Sent, Streaming | Finished | Unresolved)
                | (Streaming, Finished | Unresolved)
        )
    }
}

/// A concurrency permit, released by dropping it.
pub type Permit = Box<dyn Send>;

/// Waits in a queue for a [`Permit`]. Called once per attempt, so a retry
/// backoff holds none.
pub type Admit<'a> = &'a (dyn Fn() -> BoxFuture<'a, Result<Permit, RunError>> + Send + Sync);

/// One call to make. The policy, trace and deadline come from the budget.
#[derive(Clone, Copy)]
pub struct Call<'a> {
    pub kind: Kind,
    pub transport: &'a Transport,
    pub native: &'a NativeEnvelope,
    pub headers: &'a HeaderMap,
    pub data_class: &'a str,
    pub origin: Option<&'a str>,
    /// From `RateSheet::upper_bound`. A free call passes a zero amount. A
    /// call on a local connection is free whatever is passed here.
    pub bound: &'a Result<Reservation, Unbounded>,
    pub admit: Option<Admit<'a>>,
}

/// An attempt's hold in the ledger. Dropping it unfinished releases a hold that
/// was never marked, and keeps any other as unresolved.
pub(crate) struct Guard {
    ledger: Option<Ledger>,
    tasks: TaskTracker,
    handle: Handle,
    project: ProjectId,
    attempt: AttemptId,
    phase: Phase,
    bound: Option<Reservation>,
    /// The run, and whether the attempt answers, while its result is unknown.
    run: Option<(Arc<Shared>, bool)>,
    /// Set once the attempt is counted as sent, until its end is counted.
    meter: Option<(Meter, Labels)>,
}

impl Guard {
    fn advance(&mut self, next: Phase) {
        debug_assert!(self.phase.can_become(next), "{:?} to {next:?}", self.phase);
        self.phase = next;
    }

    /// The attempt is no longer open in its run.
    fn close(&mut self) -> Option<(Arc<Shared>, bool)> {
        let run = self.run.take();
        if let Some((run, _)) = &run {
            run.state().open -= 1;
        }
        run
    }

    /// Counts how a dispatched attempt's cost ended, once.
    fn counted(meter: Option<(Meter, Labels)>, outcome: Outcome) {
        if let Some((meter, labels)) = meter {
            meter.count(Metric::AttemptsFinished, labels, None, outcome);
        }
    }

    /// Notes in the run that this attempt has no settled cost.
    fn record_unresolved(&mut self) {
        if let Some((run, answers)) = self.close() {
            let mut state = run.state();
            state.unresolved.push(self.attempt.clone());
            // Without a response head, nobody knows what the provider did.
            state.ambiguous |= answers && self.phase == Phase::Sent;
        }
    }

    /// Starts a ledger write that runs to its end whatever the caller does.
    fn spawn<T, F>(
        &self,
        work: impl FnOnce(Ledger, ProjectId, AttemptId) -> F,
    ) -> Option<tokio::task::JoinHandle<T>>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let ledger = self.ledger.clone()?;
        let work = work(ledger, self.project.clone(), self.attempt.clone());
        Some(self.tasks.spawn_on(work, &self.handle))
    }

    /// Releases an unsent hold. `not_sent` is this attempt's own send error. A
    /// failed write leaves the hold in place.
    fn release(&mut self, not_sent: Option<RunError>) -> Option<tokio::task::JoinHandle<()>> {
        self.close();
        self.phase = Phase::Finished;
        Self::counted(self.meter.take(), Outcome::Released);
        self.spawn(|ledger, project, attempt| async move {
            let released = ledger
                .release_unsent(project.clone(), attempt.clone(), not_sent.as_ref())
                .await;
            // It was marked after all, or the write failed: keep the hold.
            if released.is_err() {
                let _ = ledger.mark_unresolved(project, attempt).await;
            }
        })
    }

    /// The charge of a call to a local runtime, which is zero whatever it
    /// reported, or did not.
    fn free(&self) -> Option<Evidence> {
        let bound = self.bound.as_ref()?;
        bound.rate_version.starts_with(LOCAL_RATE_PREFIX).then(|| {
            Evidence::Receipt(Receipt {
                source_id: format!("local:{}", self.attempt),
                currency: bound.currency.clone(),
                amount: Usd::default(),
            })
        })
    }

    fn abandon(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        if let Some(zero) = self.free() {
            // The outcome may be unknown, but its cost is not.
            if let Some((run, answers)) = self.close() {
                run.state().ambiguous |= answers && self.phase == Phase::Sent;
            }
            self.phase = Phase::Finished;
            Self::counted(self.meter.take(), Outcome::Settled);
            return self.spawn(|ledger, project, attempt| async move {
                let settled = ledger.settle(project.clone(), attempt.clone(), zero).await;
                if settled.is_err() {
                    let _ = ledger.mark_unresolved(project, attempt).await;
                }
            });
        }
        self.record_unresolved();
        self.phase = Phase::Unresolved;
        Self::counted(self.meter.take(), Outcome::Unresolved);
        self.spawn(|ledger, project, attempt| async move {
            // A failed write leaves the hold, and a restart marks it.
            let _ = ledger.mark_unresolved(project, attempt).await;
        })
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        match self.phase {
            Phase::Reserved => drop(self.release(None)),
            Phase::Sent | Phase::Streaming => drop(self.abandon()),
            Phase::Queued | Phase::Finished | Phase::Unresolved => {}
        }
    }
}

async fn done(task: Option<tokio::task::JoinHandle<()>>) {
    if let Some(task) = task {
        let _ = task.await;
    }
}

/// A sent attempt with its response. Read it, then [`Attempt::finish`] it.
/// Dropping it closes the connection and keeps the hold as unresolved.
pub struct Attempt {
    response: UpstreamResponse,
    guard: Guard,
    budget: RunBudget,
    token: CancellationToken,
    permit: Option<Permit>,
    admitted: Option<PermitSet>,
}

impl Attempt {
    pub fn id(&self) -> &AttemptId {
        &self.guard.attempt
    }

    pub fn status(&self) -> u16 {
        self.response.status()
    }

    pub fn request_id(&self) -> Option<&UpstreamRequestId> {
        self.response.request_id()
    }

    /// Commits the run to this response and returns its headers. Call it
    /// before anything, headers or body, goes to the client.
    pub fn commit(&self) -> &HeaderMap {
        self.budget.commit();
        self.response.headers()
    }

    /// The next piece of the body, as [`UpstreamResponse::chunk`], within the
    /// run's deadline. A failure starts no new attempt.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, RunError> {
        let shared = self.budget.0.clone();
        let mut late = self.budget.remaining().is_zero();
        let result = if late {
            None
        } else {
            tokio::select! {
                biased;
                chunk = self.response.chunk() => Some(chunk),
                _ = shared.clock.sleep_until(shared.deadline) => None,
            }
        };
        let result = match result {
            Some(result) => result,
            None => {
                late = true;
                self.token.cancel();
                // Closes the connection.
                self.response.chunk().await
            }
        };
        result.map_err(|error| {
            if self.guard.run.as_ref().is_some_and(|(_, answers)| *answers) {
                shared.state().ambiguous = true;
            }
            if late {
                self.budget
                    .expired()
                    .with_stage(Stage::Upstream)
                    .with_retry(RetryClass::Ambiguous)
                    .with_delivery(DeliveryState::Incomplete)
            } else {
                error
            }
        })
    }

    /// The rest of the body, if it is at most `limit` bytes.
    pub async fn read_to_end(&mut self, limit: usize) -> Result<Vec<u8>, RunError> {
        let mut body = Vec::new();
        while let Some(chunk) = self.chunk().await? {
            if chunk.len() > limit - body.len() {
                return Err(
                    RunError::new(ErrorCode::TooLarge, self.budget.trace_id().clone())
                        .with_stage(Stage::Upstream)
                        .with_delivery(DeliveryState::Incomplete),
                );
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Ends the attempt, once, with its final usage or receipt. Also call it for
    /// an error status and a broken stream. `None`, or evidence the ledger does
    /// not trust, keeps the hold as unresolved. `Ok(None)` when nothing was
    /// settled because there is no evidence or no ledger.
    ///
    /// The write completes even if this future is dropped.
    pub async fn finish(self, evidence: Option<Evidence>) -> Result<Option<Settlement>, RunError> {
        // Close the connection and free capacity before waiting on the store.
        let Self {
            response,
            mut guard,
            budget,
            permit,
            admitted,
            ..
        } = self;
        drop((response, permit, admitted));
        let trace = budget.trace_id().clone();
        let Some(evidence) = guard.free().or(evidence) else {
            done(guard.abandon()).await;
            return Ok(None);
        };
        let run = guard.close();
        guard.advance(Phase::Finished);
        let meter = guard.meter.take();
        let task = guard.spawn(|ledger, project, attempt| async move {
            let settled = ledger
                .settle(project.clone(), attempt.clone(), evidence)
                .await;
            let charged = matches!(
                settled,
                Ok(Settlement::Charged | Settlement::Adjusted | Settlement::Duplicate)
            );
            Guard::counted(
                meter,
                if charged {
                    Outcome::Settled
                } else {
                    Outcome::Unresolved
                },
            );
            if !charged {
                let _ = ledger.mark_unresolved(project, attempt.clone()).await;
                if let Some((run, _)) = run {
                    run.state().unresolved.push(attempt);
                }
            }
            settled
        });
        let Some(task) = task else {
            return Ok(None);
        };
        task.await
            .unwrap_or(Err(StoreError::Unavailable))
            .map(Some)
            .map_err(|error| {
                error
                    .into_run_error(trace)
                    .with_delivery(DeliveryState::Completed)
            })
    }
}

/// The one way to call a provider. Clones share the ledger.
#[derive(Clone)]
pub struct Coordinator {
    clock: Arc<dyn Clock>,
    ledger: Option<Ledger>,
    tasks: TaskTracker,
    bypass: Switch,
    admission: Option<(Scheduler, Class)>,
}

impl Coordinator {
    /// Without a ledger, only free calls are sent under a spending cap.
    pub fn new(clock: Arc<dyn Clock>, ledger: Option<Ledger>) -> Self {
        Self {
            clock,
            ledger,
            tasks: TaskTracker::new(),
            bypass: Switch::default(),
            admission: None,
        }
    }

    /// Every call of this coordinator takes `scheduler`'s permits, as work of
    /// `class`, and holds them while its connection is open.
    pub fn with_scheduler(mut self, scheduler: Scheduler, class: Class) -> Self {
        self.admission = Some((scheduler, class));
        self
    }

    pub fn scheduler(&self) -> Option<&Scheduler> {
        self.admission.as_ref().map(|(scheduler, _)| scheduler)
    }

    fn meter(&self) -> Option<&Meter> {
        self.scheduler().map(Scheduler::meter)
    }

    /// While `switch` is on, only a main call with the request as it came and
    /// the direct fallback are sent. Without one the switch is off.
    pub fn with_switch(mut self, switch: Switch) -> Self {
        self.bypass = switch;
        self
    }

    /// Refuses an optional call while the switch is on.
    fn allowed(&self, budget: &RunBudget, kind: Kind) -> Result<(), RunError> {
        let optional = match kind {
            Kind::Main => budget.0.state().optimized_main,
            Kind::Fallback => false,
            _ => true,
        };
        if optional && self.bypass.is_on() {
            return Err(budget.refused(ErrorCode::Conflict, "bypass", REFUSED));
        }
        Ok(())
    }

    /// The budget of a newly admitted run, under its effective policy.
    /// Cancelling `shutdown` cancels the run.
    pub fn budget(
        &self,
        spec: RunSpec,
        policy: Arc<PolicyV1>,
        shutdown: &CancellationToken,
    ) -> Result<RunBudget, RunError> {
        let budget = RunBudget::new(spec, policy, self.clock.clone(), shutdown)?;
        if let Some(scheduler) = self.scheduler() {
            scheduler.watch(&budget.0);
        }
        Ok(budget)
    }

    /// Waits for the ledger writes that dropped or finished attempts started.
    /// Call it before closing the store.
    pub async fn drain(&self) {
        self.tasks.close();
        self.tasks.wait().await;
        self.tasks.reopen();
    }

    /// Holds the main call's cost before any helper spends. The hold is used by
    /// the main dispatch, or released with the budget.
    pub async fn hold_main(
        &self,
        budget: &RunBudget,
        bound: &Result<Reservation, Unbounded>,
    ) -> Result<(), RunError> {
        budget.may_dispatch()?;
        let guard = self.reserve(budget, bound).await?;
        let mut state = budget.0.state();
        if state.main_started || state.main_hold.is_some() {
            drop(state);
            return Err(budget.refused(ErrorCode::Conflict, "budget", "main_already_reserved"));
        }
        state.main_hold = Some(guard);
        Ok(())
    }

    /// Makes one call, and repeats it only while that is demonstrably safe: the
    /// request never left, or the provider answered 429 to a call that is not a
    /// helper's. A repeat is an extra call and waits out `Retry-After` within the
    /// deadline.
    ///
    /// Any response, of any status, is an [`Attempt`] to read and finish. An
    /// error means no response: its attempt is already released, or kept as
    /// unresolved if the request may have arrived. Dropping the future cancels
    /// the waits and the connection.
    pub async fn dispatch(&self, budget: &RunBudget, call: Call<'_>) -> Result<Attempt, RunError> {
        let mut previous: Option<Result<Attempt, RunError>> = None;
        loop {
            let mut outcome = match self.send(budget, &call, previous.is_some()).await {
                Ok(outcome) => outcome,
                // The repeat could not start, so the earlier outcome stands.
                Err(error) => {
                    if let Some(meter) = self.meter() {
                        let stage = Some(error.safe().stage);
                        meter.count(
                            Metric::Refusals,
                            labels(budget, &call),
                            stage,
                            Outcome::None,
                        );
                    }
                    budget.check()?;
                    return previous.unwrap_or(Err(error));
                }
            };
            if let Some(Ok(superseded)) = previous.take() {
                // A refusal reports no usage, so its hold stays.
                superseded.finish(None).await?;
            }
            let Some(delay) = retry_delay(budget, call.kind, &outcome) else {
                return outcome;
            };
            if let Ok(attempt) = &mut outcome {
                attempt.permit = None;
                attempt.admitted = None;
            }
            let now = self.clock.now().map_err(|_| budget.expired())?;
            let until = now.monotonic.saturating_add(delay);
            budget
                .wait(self.clock.sleep_until(until))
                .await?
                .map_err(|_| budget.expired())?;
            previous = Some(outcome);
        }
    }

    /// One attempt. `Err` means nothing was sent; the inner result is what the
    /// send gave.
    async fn send(
        &self,
        budget: &RunBudget,
        call: &Call<'_>,
        retry: bool,
    ) -> Result<Result<Attempt, RunError>, RunError> {
        budget.may_dispatch()?;
        self.allowed(budget, call.kind)?;
        let free = local_bound(call.transport);
        let bound = free.as_ref().unwrap_or(call.bound);
        let permit = match call.admit {
            Some(admit) => Some(budget.wait(admit()).await??),
            None => None,
        };
        let admitted = match &self.admission {
            Some((scheduler, class)) => {
                let before = self.clock.now();
                let permits = admit(scheduler, *class, budget, call.transport).await?;
                if let (Ok(before), Ok(after)) = (before, self.clock.now()) {
                    let waited = after.monotonic.saturating_sub(before.monotonic);
                    let protocol = call.native.protocol();
                    scheduler.meter().observe(Latency::Queue, protocol, waited);
                }
                Some(permits)
            }
            None => None,
        };
        budget.may_dispatch()?;
        // The call may have waited in the queue while the switch was set.
        self.allowed(budget, call.kind)?;
        let shared = budget.0.clone();
        let claim = budget.claim(call.kind, retry)?;
        let held = {
            let mut state = shared.state();
            if claim.main {
                state.main_hold.take()
            } else if !call.kind.answers()
                && !state.main_started
                && state.main_hold.is_none()
                && self.durable(budget).is_some()
                && bound.as_ref().is_ok_and(|b| b.amount != Usd::default())
            {
                drop(state);
                return Err(budget.refused(
                    ErrorCode::BudgetExceeded,
                    "budget",
                    "main_not_reserved",
                ));
            } else {
                None
            }
        };
        let mut guard = match held {
            Some(held) if covers(&held.bound, bound) => held,
            held => {
                if let Some(mut smaller) = held {
                    done(smaller.release(None)).await;
                }
                self.reserve(budget, bound).await?
            }
        };

        let request = SendRequest {
            native: call.native,
            headers: call.headers,
            data_class: call.data_class,
            origin: call.origin,
            policy: &shared.policy,
            trace_id: &shared.spec.trace,
        };
        let checked = call.transport.check(&request).and(budget.may_dispatch());
        if let Err(error) = checked.and_then(|()| self.allowed(budget, call.kind)) {
            done(guard.release(None)).await;
            return Err(error);
        }
        // Authorized and reserved: the counters are spent.
        claim.confirm();
        // From here a dropped future keeps the hold: the mark may have landed.
        guard.advance(Phase::Sent);
        shared.state().open += 1;
        guard.run = Some((shared.clone(), call.kind.answers()));
        if !call.kind.answers()
            && let Some(ledger) = self.durable(budget)
            && let Err(error) = ledger
                .note_helper(shared.spec.project.clone(), guard.attempt.clone())
                .await
        {
            done(guard.release(None)).await;
            return Err(error.into_run_error(shared.spec.trace.clone()));
        }
        let gate = shared.state().gate.clone();
        if let Some(ledger) = self.durable(budget) {
            let project = shared.spec.project.clone();
            let attempt = guard.attempt.clone();
            if let Err(error) = ledger.mark_dispatch_gated(project, attempt, gate).await {
                done(guard.release(None)).await;
                return Err(ledger_error(error, budget));
            }
        } else if gate.is_some() {
            done(guard.release(None)).await;
            return Err(budget.refused(ErrorCode::Unsupported, "storage", "gate_needs_ledger"));
        }

        if let Some(meter) = self.meter() {
            let labels = labels(budget, call);
            meter.count(Metric::Attempts, labels, None, Outcome::None);
            if retry {
                meter.count(Metric::Retries, labels, None, Outcome::None);
            }
            if call.kind == Kind::Fallback {
                meter.count(Metric::Fallbacks, labels, None, Outcome::None);
            }
            guard.meter = Some((meter.clone(), labels));
        }

        let token = budget.token();
        // Stopped while marking: a cancelled send proves nothing left.
        let still = budget.may_dispatch();
        let mut stopped = still.and_then(|()| self.allowed(budget, call.kind)).err();
        if stopped.is_some() {
            token.cancel();
        }
        let run = shared.state().request.clone();
        let sent = {
            let send = call.transport.send_run(request, run.as_deref(), &token);
            tokio::pin!(send);
            tokio::select! {
                biased;
                sent = &mut send => sent,
                _ = shared.clock.sleep_until(shared.deadline) => {
                    stopped = Some(budget.expired());
                    token.cancel();
                    send.await
                }
            }
        };
        // A send that was stopped says nothing about the provider.
        if let Some(meter) = self.meter()
            && stopped.is_none()
        {
            meter.upstream(sent.as_ref().is_ok_and(|r| r.status() < 500));
        }
        match sent {
            Ok(response) => {
                if (500..600).contains(&response.status()) && call.kind.answers() {
                    shared.state().ambiguous = true;
                }
                guard.advance(Phase::Streaming);
                Ok(Ok(Attempt {
                    response,
                    guard,
                    budget: budget.clone(),
                    token,
                    permit,
                    admitted,
                }))
            }
            Err(error) => {
                let delivery = error.safe().delivery;
                if delivery == DeliveryState::NotSent {
                    done(guard.release(Some(error.clone()))).await;
                } else {
                    done(guard.abandon()).await;
                }
                // What stopped the run says more than "cancelled", but only
                // the transport knows whether the request left.
                Ok(Err(match stopped {
                    Some(stopped) if delivery != DeliveryState::NotSent => stopped
                        .with_retry(RetryClass::Ambiguous)
                        .with_delivery(delivery),
                    Some(stopped) => stopped,
                    None => error,
                }))
            }
        }
    }

    /// Attempts are recorded by the ledger: without one, nothing may name one.
    pub fn has_ledger(&self) -> bool {
        self.ledger.is_some()
    }

    /// The ledger, unless the run keeps nothing.
    fn durable(&self, budget: &RunBudget) -> Option<&Ledger> {
        self.ledger
            .as_ref()
            .filter(|_| budget.0.policy.storage != Storage::None)
    }

    async fn reserve(
        &self,
        budget: &RunBudget,
        bound: &Result<Reservation, Unbounded>,
    ) -> Result<Guard, RunError> {
        let spec = &budget.0.spec;
        let trace = spec.trace.clone();
        let attempt =
            AttemptId::generate().map_err(|_| RunError::new(ErrorCode::Internal, trace.clone()))?;
        let ledger = self.durable(budget).cloned();
        let mut guard = Guard {
            ledger: ledger.clone(),
            tasks: self.tasks.clone(),
            handle: Handle::current(),
            project: spec.project.clone(),
            attempt: attempt.clone(),
            phase: Phase::Queued,
            bound: bound.as_ref().ok().cloned(),
            run: None,
            meter: None,
        };
        let cap = Limit::Cap(budget.0.policy.max_spend);
        let Some(ledger) = ledger else {
            bound
                .as_ref()
                .map_err(|_| Denial::Unbounded)
                .and_then(|bound| cap.without_ledger(bound.amount))
                .map_err(|denial| denial.into_run_error(trace))?;
            guard.advance(Phase::Reserved);
            return Ok(guard);
        };
        // Before the write: it lands even if this future is dropped.
        guard.advance(Phase::Reserved);
        let reserved = ledger
            .reserve(Reserve {
                project: spec.project.clone(),
                run: spec.run.clone(),
                job: spec.job.clone(),
                attempt,
                run_limit: cap,
                bound: bound.clone(),
            })
            .await;
        match reserved {
            Ok(()) => Ok(guard),
            Err(error) => {
                if matches!(error, LedgerError::Denied(_)) {
                    guard.phase = Phase::Finished;
                }
                Err(ledger_error(error, budget))
            }
        }
    }
}

fn labels(budget: &RunBudget, call: &Call<'_>) -> Labels {
    Labels {
        protocol: call.native.protocol(),
        strategy: budget.0.policy.strategy,
    }
}

/// The permits of one send. A refusal reserved and sent nothing.
async fn admit(
    scheduler: &Scheduler,
    class: Class,
    budget: &RunBudget,
    transport: &Transport,
) -> Result<PermitSet, RunError> {
    let spec = &budget.0.spec;
    let provider = transport.destination().id().to_string();
    let admitted = budget
        .wait(scheduler.admit(&spec.project, &provider, class, budget.0.deadline))
        .await?;
    admitted.map_err(|refused| match refused {
        Refused::Overloaded => RunError::new(ErrorCode::Capacity, spec.trace.clone())
            .with_delivery(DeliveryState::NotSent),
        Refused::Expired => budget.expired(),
    })
}

/// What a call on a local connection holds: nothing, under a rate version that
/// names the connection and its model for history.
fn local_bound(transport: &Transport) -> Option<Result<Reservation, Unbounded>> {
    let destination = transport.destination();
    let profile = destination.local()?;
    Some(Ok(Reservation {
        amount: Usd::default(),
        currency: "USD".into(),
        rate_version: format!(
            "{LOCAL_RATE_PREFIX}{}@{}",
            destination.id(),
            profile.model_digest
        ),
    }))
}

/// Whether the hold taken for the main call is enough for what is now sent.
fn covers(held: &Option<Reservation>, bound: &Result<Reservation, Unbounded>) -> bool {
    match (held, bound) {
        (Some(held), Ok(bound)) => {
            held.currency == bound.currency
                && held.rate_version == bound.rate_version
                && held.amount >= bound.amount
        }
        _ => false,
    }
}

fn ledger_error(error: LedgerError, budget: &RunBudget) -> RunError {
    let trace = budget.trace_id().clone();
    match error {
        LedgerError::Denied(denial) => denial.into_run_error(trace),
        LedgerError::Store(error) => error.into_run_error(trace),
        _ => RunError::new(ErrorCode::StoreUnavailable, trace),
    }
}

/// How long to wait before repeating, if repeating is safe and there is room.
fn retry_delay(
    budget: &RunBudget,
    kind: Kind,
    outcome: &Result<Attempt, RunError>,
) -> Option<Duration> {
    // A recovery round, a repair, a rendering and a fallback are one send
    // each: the extra slot does not buy a second.
    if matches!(
        kind,
        Kind::Recovery | Kind::Repair | Kind::Renderer | Kind::Fallback
    ) {
        return None;
    }
    let delay = match outcome {
        // A helper that was sent is not sent again.
        Ok(attempt) if attempt.status() == 429 && kind.answers() => {
            retry_after(attempt.response.headers())?
        }
        Err(error)
            if error.safe().delivery == DeliveryState::NotSent
                && error.safe().retry == RetryClass::Safe
                && error.safe().stage != Stage::Storage =>
        {
            BACKOFF
        }
        _ => return None,
    };
    let room = budget.extras_left() > 0 && delay < budget.remaining();
    (room && !budget.is_committed() && !budget.is_cancelled()).then_some(delay)
}

/// The wait the provider asked for. `None` for one that cannot be read without
/// a wall clock, such as a date.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let number = |name| {
        headers
            .get(name)
            .map(|value| value.to_str().ok()?.trim().parse::<u64>().ok())
    };
    match (number("retry-after-ms"), number("retry-after")) {
        (Some(ms), _) => ms.map(Duration::from_millis),
        (None, Some(seconds)) => seconds.map(Duration::from_secs),
        (None, None) => Some(BACKOFF),
    }
}
