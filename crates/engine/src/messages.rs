//! `POST /v1/messages`: the client's bytes go to the provider unchanged, once,
//! and the provider's status, allowed headers and body come back unchanged,
//! streamed as they arrive if the client asked for that. Every send is
//! reserved, recorded and settled.
//!
//! This is the send path of every native protocol; a [`Dialect`] says what
//! differs.

use std::{collections::BTreeSet, sync::Arc};

use bytes::Bytes;
use http::HeaderMap;
use tokio_util::task::TaskTracker;
use zipthink_accounting::{
    Evidence, Limits, Measurement, Query, RateSheet, Receipt, Reservation, Tool, Unbounded,
};
use zipthink_context::{Context, Grant};
use zipthink_core::{
    ActionLog, Admission, Admitted, AttemptId, BoxFuture, Clock, DeliveryState, EndpointId,
    ErrorCode, Event, EventKind, EventSink, FieldError, Fingerprint, IdempotencyKey,
    NativeEnvelope, Operation, PolicyV1, PrincipalId, Protocol, ReasonCode, RunError, RunHeader,
    RunRequest, RunStore, Scope, SessionId, Stage, StoreError, TaskId, TraceId,
    capability::{NativeFeatures, Registry},
    changes::Answer as SentAnswer,
    config::{Connection, DEFAULT_DATA_CLASS},
    events::Route,
    policy::{EffectivePolicy, PartialPolicy, Storage, Strategy, Usd},
};
use zipthink_providers::{
    CancellationToken, SendRequest, Transport, anthropic::messages::Stop,
    openai::responses::MAX_INPUT_TOKENS,
};
use zipthink_runtime::{
    Attempt, Call, Coordinator, Counted, Input, InputOptions, InputRecord, Kind, Labels, Metric,
    RunBudget, RunMeter, RunSpec, plan_input,
};
use zipthink_store::{ContentStage, ContentStore, MAX_ITEM_BYTES, SqliteStore};

use crate::{
    Caller, changes,
    chat::ChatCompletions,
    controls::{Controls, Overrides, POLICY},
    dialect::{self, Dialect, Facts, Served, Whole},
    policies::{DEFAULT_ID, Policies},
    promotion::{Admitted as PromotionAdmitted, Ask, Promotions, Sample},
    relay::{self, Body, Ended, Relayed, Reply, Sender},
    responses::{Continuation, Responses},
};

/// The only principal granted captured content: this installation's browser.
pub const BROWSER_PRINCIPAL: &str = "prn_local_browser";

/// Where the route is mounted.
pub const MESSAGES_PATH: &str = "/v1/messages";
/// Optional caller handles that group runs. They are scoped to the project of
/// the key, grant nothing and are never sent to the provider.
pub const SESSION_HEADER: &str = "x-zipthink-session";
pub const TASK_HEADER: &str = "x-zipthink-task";
/// Far above the longest answer a model can write.
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
/// What a route sends with. It serves one connection.
pub struct MessagesParts {
    pub coordinator: Coordinator,
    pub store: Arc<dyn RunStore>,
    /// Set in capture mode.
    pub capture: Option<Arc<ContentStore>>,
    /// `None` if the connection cannot send, such as one without an origin.
    pub transport: Option<Transport>,
    /// The provider name of that connection, which selects the approved betas.
    pub provider: String,
    pub prices: RateSheet,
    /// The billing route that the price rows are for.
    pub price_connection: String,
    pub policy: PolicyV1,
    pub registry: Registry,
    /// Takes each run's tool-call metadata. Without one none is derived.
    pub sink: Option<Arc<dyn EventSink>>,
    pub clock: Arc<dyn Clock>,
}

/// One native route, on one connection, and the work it has in flight.
pub struct Messages {
    parts: MessagesParts,
    dialect: &'static dyn Dialect,
    policy: Arc<PolicyV1>,
    tasks: TaskTracker,
    /// The local input strategy. Only [`Messages::with_local_input`] sets it.
    local_input: bool,
    /// Set by [`Messages::controlled`].
    controls: Option<Arc<Controls>>,
    /// Set by [`Messages::responses`].
    continuation: Option<Arc<Continuation>>,
    /// Set by [`Messages::emitting`].
    emits: bool,
}

/// A request that may be sent.
pub struct Accepted {
    pub native: NativeEnvelope,
    pub model: String,
    facts: Facts,
    handles: Handles,
    /// The policy of this request, with one upstream call at most.
    pub policy: Arc<PolicyV1>,
    policy_revision: String,
    /// The workload policy and its revision before the request's headers.
    workload: Option<(String, String)>,
    /// With the request's overrides, for the planner.
    pub effective: Option<EffectivePolicy>,
}

impl Accepted {
    /// Applies one more request layer, which can only narrow the policy.
    pub fn narrow(&mut self, layer: &PartialPolicy) -> Result<(), FieldError> {
        let Some(effective) = &self.effective else {
            return Ok(());
        };
        let narrowed = effective.restrict(layer)?;
        self.policy = Arc::new(one_call(&narrowed));
        self.policy_revision = narrowed.revision().to_owned();
        self.effective = Some(narrowed);
        Ok(())
    }
}

/// One client request is one upstream call: no retry and no helper.
fn one_call(effective: &EffectivePolicy) -> PolicyV1 {
    let mut policy = effective.policy().clone();
    policy.max_extra_calls = 0;
    policy
}

/// A key that makes one submission of one request, however often it arrives.
#[derive(Clone, Copy)]
pub struct Keyed {
    pub key: IdempotencyKey,
    /// Of everything the caller submitted.
    pub fingerprint: Fingerprint,
}

/// Why an accepted request got no answer.
pub enum Unsent {
    Refused(RunError),
    /// The key was used for this submission before: the earlier run's trace,
    /// if it can be read. Nothing was sent again.
    Submitted(Option<TraceId>),
}

impl From<RunError> for Unsent {
    fn from(error: RunError) -> Self {
        Self::Refused(error)
    }
}

/// The caller's session and task, if it named them.
struct Handles {
    session: Option<SessionId>,
    task: Option<TaskId>,
}

impl Messages {
    pub fn new(parts: MessagesParts) -> Arc<Self> {
        Self::build(parts, &dialect::Messages, false, None, None)
    }

    /// The same send path for `/v1/chat/completions`, on the OpenAI connection.
    /// Nothing is planned or edited, with or without `controls`.
    pub fn chat_completions(
        mut parts: MessagesParts,
        controls: Option<Arc<Controls>>,
    ) -> Arc<Self> {
        if let Some(controls) = &controls {
            parts.coordinator = parts.coordinator.with_switch(controls.switch());
        }
        Self::build(parts, &ChatCompletions, false, controls, None)
    }

    /// The same send path for `/v1/responses`, on the OpenAI connection, with
    /// `store` to remember who may continue a response. `connection` is as
    /// configured, before any built-in mock gave it an address.
    pub fn responses(
        mut parts: MessagesParts,
        controls: Option<Arc<Controls>>,
        connection: &Connection,
        store: Option<Arc<SqliteStore>>,
    ) -> Arc<Self> {
        if let Some(controls) = &controls {
            parts.coordinator = parts.coordinator.with_switch(controls.switch());
        }
        let continuation = Continuation::new(connection, store);
        Self::build(parts, &Responses, false, controls, Some(continuation))
    }

    /// The route as `serve` runs it: `X-ZipThink-*` headers are checked and
    /// narrow the policy, each request is planned, and the emergency switch
    /// holds for every send. The body still goes as it came.
    pub fn controlled(mut parts: MessagesParts, controls: Arc<Controls>) -> Arc<Self> {
        parts.coordinator = parts.coordinator.with_switch(controls.switch());
        Self::build(parts, &dialect::Messages, false, Some(controls), None)
    }

    /// Sends what [`InputOptions::local`] makes of each request: one main call
    /// with the client's model, output options and headers, and the answer as
    /// it comes. Live use is not approved, so nothing in ZipThink calls this:
    /// no setting and nothing a client sends can turn it on.
    pub fn with_local_input(parts: MessagesParts) -> Arc<Self> {
        Self::build(parts, &dialect::Messages, true, None, None)
    }

    fn build(
        parts: MessagesParts,
        dialect: &'static dyn Dialect,
        local_input: bool,
        controls: Option<Arc<Controls>>,
        continuation: Option<Continuation>,
    ) -> Arc<Self> {
        let mut policy = parts.policy.clone();
        // One client request is one upstream call: no retry and no helper.
        policy.max_extra_calls = 0;
        Arc::new(Self {
            parts,
            dialect,
            policy: Arc::new(policy),
            tasks: TaskTracker::new(),
            local_input,
            controls,
            continuation: continuation.map(Arc::new),
            emits: false,
        })
    }

    /// Also hands the sink every event that the store took. Call it before the
    /// route is shared.
    pub fn emitting(mut self: Arc<Self>) -> Arc<Self> {
        if let Some(route) = Arc::get_mut(&mut self) {
            route.emits = true;
        }
        self
    }

    /// Waits for every request and ledger write. Call it after the gateway has
    /// stopped and before closing the store.
    pub async fn drain(&self) {
        self.tasks.close();
        self.tasks.wait().await;
        self.parts.coordinator.drain().await;
    }

    /// Everything that is refused before anything is recorded or sent. `under`
    /// replaces the policy that would otherwise apply.
    pub fn accept(
        &self,
        trace: &TraceId,
        headers: &HeaderMap,
        body: Bytes,
        under: Option<EffectivePolicy>,
    ) -> Result<Accepted, RunError> {
        let strategy = under
            .as_ref()
            .map_or(self.parts.policy.strategy, |p| p.policy().strategy);
        let checked = self.checked(trace, headers, body, under);
        if let (Err(error), Some(scheduler)) = (&checked, self.parts.coordinator.scheduler()) {
            let labels = Labels {
                protocol: self.dialect.protocol(),
                strategy,
            };
            let stage = Some(error.safe().stage);
            let meter = scheduler.meter();
            meter.count(Metric::Refusals, labels, stage, Counted::None);
        }
        checked
    }

    fn checked(
        &self,
        trace: &TraceId,
        headers: &HeaderMap,
        body: Bytes,
        under: Option<EffectivePolicy>,
    ) -> Result<Accepted, RunError> {
        let refuse = |code, field: &str, reason| {
            RunError::new(code, trace.clone())
                .with_field(field, reason)
                .with_delivery(DeliveryState::NotSent)
        };
        let malformed = |reason| refuse(ErrorCode::MalformedRequest, "body", reason);
        let handle = |name: &str| {
            let mut values = headers.get_all(name).iter();
            match (values.next(), values.next()) {
                (None, _) => Ok(None),
                (Some(value), None) => value
                    .to_str()
                    .map(|value| Some(value.to_owned()))
                    .map_err(|_| refuse(ErrorCode::InvalidId, name, "invalid_id")),
                _ => Err(refuse(ErrorCode::InvalidId, name, "repeated")),
            }
        };
        let invalid = |name| refuse(ErrorCode::InvalidId, name, "invalid_id");
        let handles = Handles {
            session: handle(SESSION_HEADER)?
                .map(SessionId::new)
                .transpose()
                .map_err(|_| invalid(SESSION_HEADER))?,
            task: handle(TASK_HEADER)?
                .map(TaskId::new)
                .transpose()
                .map_err(|_| invalid(TASK_HEADER))?,
        };
        let mut workload = None;
        let effective = match &self.controls {
            _ if under.is_some() => under,
            None => None,
            Some(controls) => {
                let refused =
                    |field: &str, reason| refuse(ErrorCode::MalformedRequest, field, reason);
                let overrides = Overrides::from_headers(headers)
                    .map_err(|(field, reason)| refused(&field, reason))?;
                // The one read of the snapshot: the run keeps what it got.
                let base = controls
                    .base(overrides.policy.as_deref())
                    .map_err(|(code, reason)| refuse(code, POLICY.header, reason))?;
                let name = overrides.policy.as_deref().unwrap_or(DEFAULT_ID);
                workload = Some((name.to_owned(), base.revision().to_owned()));
                let effective = overrides
                    .apply(&base)
                    .map_err(|(name, reason)| refused(name.header, reason))?;
                Some(effective)
            }
        };
        let (policy, policy_revision) = match &effective {
            None => (self.policy.clone(), self.parts.policy.revision()),
            Some(effective) => (
                Arc::new(one_call(effective)),
                effective.revision().to_owned(),
            ),
        };
        let native = NativeEnvelope::parse(self.dialect.protocol(), &*body)
            .map_err(|_| malformed("not_a_json_object_with_unique_keys"))?;
        if NativeFeatures::of(&native).is_unparsed() {
            return Err(malformed("not_a_json_object_with_unique_keys"));
        }
        let view = native.view();
        let model = view.model.clone().filter(|m| !m.is_empty());
        let model =
            model.ok_or_else(|| refuse(ErrorCode::MalformedRequest, "model", "required"))?;
        let connection = Served {
            provider: &self.parts.provider,
            registry: &self.parts.registry,
        };
        let facts = self
            .dialect
            .request(&native, headers, connection)
            .map_err(|(code, field, reason)| refuse(code, field, reason))?;
        // Without one, nothing that needs a check of storage or ownership goes.
        match &self.continuation {
            Some(continuation) => continuation
                .permit(&facts, policy.storage)
                .map_err(|(code, field, reason)| refuse(code, field, reason))?,
            None if facts.stores || facts.previous.is_some() => {
                let code = ErrorCode::Unsupported;
                return Err(refuse(code, "store", "continuation_not_available"));
            }
            None => {}
        }
        let transport = self.parts.transport.as_ref().ok_or_else(|| {
            let code = ErrorCode::Unsupported;
            refuse(code, "connections.base_url", "required_to_send")
        })?;
        // The destination, model allowlist and policy, before a run exists.
        transport.check(&SendRequest {
            native: &native,
            headers,
            data_class: DEFAULT_DATA_CLASS,
            origin: None,
            policy: &policy,
            trace_id: trace,
        })?;
        Ok(Accepted {
            native,
            model,
            facts,
            handles,
            policy,
            policy_revision,
            workload,
            effective,
        })
    }

    /// The body to send instead of the client's, if any, and the reason code
    /// to record.
    fn reduce(
        &self,
        run: &RunRequest,
        native: &NativeEnvelope,
    ) -> (Option<NativeEnvelope>, &str, Option<InputRecord>) {
        let indexed = Context::index(native, run.run_id(), run.trace_id(), &Grant::default());
        let Ok(context) = indexed else {
            return (None, "unsupported_request", None);
        };
        match plan_input(&context, &InputOptions::local()) {
            Input::Original(reason) => (None, reason, None),
            Input::Verified(envelope, record) => {
                match NativeEnvelope::parse(Protocol::AnthropicMessages, envelope.body()) {
                    Ok(body) => (Some(body), "input_reduced", Some(record)),
                    Err(_) => (None, "invariant_failed", None),
                }
            }
        }
    }

    fn bypassed(&self) -> bool {
        self.controls.as_ref().is_some_and(|c| c.switch().is_on())
    }

    /// Admission to the optimized route, for a request whose policy asks for
    /// it. `None` for any other request.
    #[allow(clippy::type_complexity)]
    fn admit_promoted(
        &self,
        accepted: &Accepted,
    ) -> Option<Result<(Arc<Policies>, PromotionAdmitted), &'static str>> {
        let controls = self.controls.as_ref().filter(|_| self.dialect.plans())?;
        let effective = accepted.effective.as_ref()?;
        if !Policies::needs_approval(effective) {
            return None;
        }
        let strategy = effective.policy().strategy;
        let admitted = || {
            if !matches!(strategy, Strategy::Input | Strategy::Adaptive) {
                return Err("strategy_has_no_live_route");
            }
            let policies = controls.policies().ok_or("promotion_not_approved")?;
            let promotions = policies.promotions().ok_or("promotion_not_approved")?;
            let (workload, revision) = accepted.workload.as_ref().ok_or("unknown_policy")?;
            let admitted = promotions.admit(&Ask {
                workload,
                policy_revision: revision,
                model: &accepted.model,
                native: &accepted.native,
                task: accepted.handles.task.as_ref().map(TaskId::as_str),
                bypass: self.bypassed(),
            })?;
            Ok((policies.clone(), admitted))
        };
        Some(admitted())
    }

    /// Counts one finished run toward its cohort.
    async fn watched(&self, watch: Watch, evidence: Option<&Evidence>) {
        let Ok(at) = self.parts.clock.now() else {
            return;
        };
        let cost_nanos = match evidence {
            Some(Evidence::Usage { charge, .. }) if charge.gaps.is_empty() => {
                Some(charge.known_amount.nanos())
            }
            _ => None,
        };
        let sample = Sample {
            optimized: watch.optimized,
            latency_ms: at.unix_ms.saturating_sub(watch.started_unix_ms),
            cost_nanos,
        };
        watch.promotions.observe(&watch.record_id, sample).await;
    }

    fn query<'a>(&'a self, model: &'a str, facts: &'a Facts, location: &'a str) -> Query<'a> {
        Query {
            connection: &self.parts.price_connection,
            model,
            currency: "USD",
            tier: if facts.fast { "fast" } else { "standard" },
            location,
        }
    }

    /// The most the call can cost, at the dearest location it may run in.
    pub fn bound(&self, accepted: &Accepted) -> Result<Reservation, Unbounded> {
        let facts = &accepted.facts;
        let limits = Limits {
            max_input_tokens: facts.max_input_tokens.ok_or(Unbounded::Tool(Tool::Other))?,
            max_output_tokens: facts.max_output_tokens,
            tools: &[],
        };
        let at = self.parts.clock.now().map_err(|_| Unbounded::Overflow)?;
        let mut dearest = Err(Unbounded::NoRow);
        for location in facts.bound_at {
            let query = self.query(&accepted.model, facts, location);
            match self.parts.prices.upper_bound(&query, &limits, at.unix_ms) {
                Ok(bound)
                    if dearest
                        .as_ref()
                        .is_ok_and(|d: &Reservation| d.amount >= bound.amount) => {}
                Ok(bound) => dearest = Ok(bound),
                Err(error) if dearest.is_err() => dearest = Err(error),
                Err(_) => {}
            }
        }
        dearest
    }

    /// Sends the sink the run's tool calls: those in the request, then those
    /// `add` finds in the answer. A transcript is the caller's claim, so
    /// nothing here confirms an action: no policy makes a caller a trusted
    /// executor yet.
    fn report_actions(
        &self,
        run: &RunRequest,
        native: &NativeEnvelope,
        add: impl FnOnce(&mut ActionLog, u32),
    ) {
        let Some(sink) = &self.parts.sink else {
            return;
        };
        let session = run.session_id().cloned();
        let mut log = ActionLog::new(run.project_id().clone(), session);
        let Some(turn) = self.dialect.transcript(native, run.trace_id(), &mut log) else {
            return;
        };
        add(&mut log, turn);
        // A sink that refuses changes nothing about the answer.
        let _ = sink.actions(log.report(run.run_id().clone(), run.trace_id().clone()));
    }

    /// Admits a run. A task the caller names is created by its first turn and
    /// resumed by the later ones.
    async fn admit(&self, mut admission: Admission) -> Result<Admitted, StoreError> {
        let named = admission.resumes_task;
        let mut result = self.parts.store.admit(admission.clone()).await;
        if named && result == Err(StoreError::NotFound) {
            admission.resumes_task = false;
            result = self.parts.store.admit(admission.clone()).await;
            // Another turn created it in between.
            if result == Err(StoreError::Conflict) {
                admission.resumes_task = true;
                result = self.parts.store.admit(admission).await;
            }
        }
        result
    }

    /// Appends an event. Only the one before a send has to succeed.
    async fn record(
        &self,
        run: &RunRequest,
        stage: Stage,
        kind: EventKind,
        set: impl FnOnce(&mut Event),
    ) -> Result<(), RunError> {
        let failed = || {
            RunError::new(ErrorCode::StoreUnavailable, run.trace_id().clone())
                .with_stage(Stage::Storage)
        };
        let at = self.parts.clock.now().map_err(|_| failed())?;
        let mut event = Event::new(run, at, stage, kind);
        set(&mut event);
        let emitted = self.emits.then(|| event.clone());
        let seq = self.parts.store.append(event).await.map_err(|_| failed())?;
        if let (Some(sink), Some(event)) = (&self.parts.sink, emitted) {
            // A sink that refuses changes nothing about the run.
            let _ = sink.recorded(seq, event);
        }
        Ok(())
    }

    /// Stores one body in capture mode. A failure is recorded and changes
    /// nothing else; there is no plaintext fallback.
    async fn capture(
        &self,
        run: &RunRequest,
        policy: &PolicyV1,
        stage: ContentStage,
        body: &NativeEnvelope,
    ) {
        let Some(content) = &self.parts.capture else {
            return;
        };
        // This request's policy, which may keep less than the installation's.
        if !policy.capture_content {
            return;
        }
        let stored = content.put(run.scope(), policy, run.run_id(), stage, 0, body);
        let kept = match stored.await {
            // This installation's browser may read it until it expires.
            Ok(expires) => match PrincipalId::new(BROWSER_PRINCIPAL) {
                Ok(browser) => {
                    let project = run.project_id();
                    content
                        .grant(project, run.run_id(), stage, 0, &browser, expires)
                        .await
                }
                Err(_) => Ok(()),
            },
            Err(error) => Err(error),
        };
        if kept.is_err() {
            let _ = self
                .record(run, Stage::Storage, EventKind::Failed, |e| {
                    e.reason_code = reason("capture_failed");
                })
                .await;
        }
    }

    /// Sends an accepted request in a tracked task. A caller that goes away
    /// drops this future, which cancels the run; the task still settles and
    /// records it.
    pub async fn send(
        self: &Arc<Self>,
        caller: Caller,
        trace: TraceId,
        headers: HeaderMap,
        accepted: Accepted,
        keyed: Option<Keyed>,
    ) -> Result<Reply, Unsent> {
        let cancel = CancellationToken::new();
        self.send_cancellable(caller, trace, headers, accepted, keyed, cancel)
            .await
    }

    /// [`Messages::send`], where `cancel` also stops the run, a streamed answer
    /// that nobody is reading included.
    pub async fn send_cancellable(
        self: &Arc<Self>,
        caller: Caller,
        trace: TraceId,
        headers: HeaderMap,
        accepted: Accepted,
        keyed: Option<Keyed>,
        cancel: CancellationToken,
    ) -> Result<Reply, Unsent> {
        let guard = cancel.clone().drop_guard();
        let work = self
            .clone()
            .forward(caller, trace.clone(), headers, accepted, keyed, cancel);
        let result = self.tasks.spawn(work).await;
        guard.disarm();
        result.unwrap_or_else(|_| Err(Unsent::Refused(RunError::new(ErrorCode::Internal, trace))))
    }

    async fn forward(
        self: Arc<Self>,
        caller: Caller,
        trace: TraceId,
        headers: HeaderMap,
        mut accepted: Accepted,
        keyed: Option<Keyed>,
        cancel: CancellationToken,
    ) -> Result<Reply, Unsent> {
        let parts = &self.parts;
        let scope = Scope {
            principal: caller.principal,
            project: caller.project,
            operations: BTreeSet::from([Operation::Run]),
        };
        // Ownership is checked on every continuation, a repeated one too,
        // before anything is recorded, reserved or sent.
        if let (Some(continuation), Some(previous)) =
            (&self.continuation, accepted.facts.previous.as_deref())
        {
            let history = continuation.history(&scope, previous, &accepted.model);
            let history = history.await;
            let history = history.map_err(|(code, why)| {
                RunError::new(code, trace.clone())
                    .with_field("previous_response_id", why)
                    .with_delivery(DeliveryState::NotSent)
            })?;
            // The history is billed as input again. Unreported, or counted by
            // another model, it is bounded only by what the model takes.
            let written = accepted.facts.max_input_tokens;
            let input = written.zip(history).map_or(MAX_INPUT_TOKENS, |(a, b)| {
                a.saturating_add(b).min(MAX_INPUT_TOKENS)
            });
            accepted.facts.max_input_tokens = Some(input);
        }
        let header = RunHeader {
            session_id: accepted.handles.session.clone(),
            task_id: accepted.handles.task.clone(),
            ..RunHeader::default()
        };
        let run = RunRequest::new(trace.clone(), scope, header, accepted.native.clone())?;
        let endpoint = EndpointId::new(self.dialect.endpoint()).map_err(|_| {
            RunError::new(ErrorCode::Internal, trace.clone()).with_delivery(DeliveryState::NotSent)
        })?;
        let fingerprint = keyed.map_or_else(
            || Fingerprint::of(&[accepted.native.bytes()]),
            |keyed| keyed.fingerprint,
        );
        let key = keyed.map(|keyed| keyed.key);
        let admitted = self
            .admit(Admission::new(&run, endpoint, key, fingerprint))
            .await
            .map_err(|error| {
                let conflict = key.is_some() && error == StoreError::Conflict;
                let error = error
                    .into_run_error(trace.clone())
                    .with_delivery(DeliveryState::NotSent);
                match conflict {
                    true => error.with_field("idempotency-key", "used_with_different_input"),
                    false => error,
                }
            })?;
        if let Admitted::Existing(earlier) = admitted {
            let found = parts.store.run(run.project_id().clone(), earlier).await;
            return Err(Unsent::Submitted(found.ok().map(|run| run.trace_id)));
        }
        let mut meter = parts.coordinator.scheduler().map(|scheduler| {
            let labels = Labels {
                protocol: accepted.native.protocol(),
                strategy: accepted.policy.strategy,
            };
            scheduler
                .meter()
                .run(labels, trace.clone(), parts.clock.clone())
        });
        self.record(&run, Stage::Validation, EventKind::Admitted, |_| {})
            .await?;
        // History only: a route that cannot be written stops nothing. A model
        // that does not read as a name stays out, as it could carry any text.
        if is_model_name(&accepted.model) {
            let route = Route {
                model: accepted.model.clone(),
                policy_revision: accepted.policy_revision.clone(),
                policy_mode: accepted.policy.mode.as_str().into(),
            };
            let _ = parts
                .store
                .record_route(run.project_id().clone(), run.run_id().clone(), route)
                .await;
        }
        self.capture(
            &run,
            &accepted.policy,
            ContentStage::Request,
            &accepted.native,
        )
        .await;
        // Observe: the plan is noted and changes nothing about the send.
        let controls = self.controls.as_ref().filter(|_| self.dialect.plans());
        let planned = match (controls, &accepted.effective) {
            (Some(controls), Some(effective)) => {
                let version = headers.get("anthropic-version");
                let version = version.and_then(|v| v.to_str().ok()).map(str::to_owned);
                let plan = controls.observe(
                    trace.clone(),
                    accepted.native.clone(),
                    effective.clone(),
                    version,
                );
                Some(plan.await)
            }
            _ => None,
        };

        let spec = RunSpec {
            project: run.project_id().clone(),
            run: run.run_id().clone(),
            job: None,
            trace: trace.clone(),
        };
        let budget = parts
            .coordinator
            .budget(spec, accepted.policy.clone(), &cancel)?
            .with_request(run.clone());
        let bound = self.bound(&accepted);
        let promoted = self.admit_promoted(&accepted);
        let optimize = match &promoted {
            Some(Ok((_, admitted))) => admitted.refused.is_none(),
            _ => self.local_input,
        };
        // The client's request stays what is recorded, captured and reported.
        let (mut reduced, input, plan) = match (optimize, &promoted) {
            (true, _) => {
                let (body, code, plan) = self.reduce(&run, &accepted.native);
                (body, reason(code), plan)
            }
            (false, Some(Ok((_, admitted)))) => (None, admitted.refused.and_then(reason), None),
            (false, Some(Err(why))) => (None, reason(why), None),
            (false, None) => (None, planned.as_deref().and_then(reason), None),
        };
        let watched = promoted.and_then(Result::ok);
        // A transform that broke an invariant is a critical event.
        if reduced.is_none()
            && input.as_ref().map(ReasonCode::as_str) == Some("invariant_failed")
            && let Some((policies, admitted)) = &watched
            && let Ok(gate) = PrincipalId::new("prn_gate")
        {
            let withdrawn = policies.withdraw(&admitted.record_id, "critical_failure", &gate);
            // Memory holds it even if the write fails.
            let _ = withdrawn.await;
        }
        // A plan that was made and could not be used.
        if reduced.is_none()
            && input.as_ref().map(ReasonCode::as_str) == Some("invariant_failed")
            && let Some(scheduler) = parts.coordinator.scheduler()
        {
            let labels = Labels {
                protocol: accepted.native.protocol(),
                strategy: accepted.policy.strategy,
            };
            let meter = scheduler.meter();
            meter.count(Metric::RejectedTransforms, labels, None, Counted::None);
        }
        // Kept only when it differs from the request.
        if let Some(reduced) = &reduced {
            self.capture(&run, &accepted.policy, ContentStage::Sent, reduced)
                .await;
        }
        // Why this body went, not what observe would have done.
        let mut why = match &input {
            Some(code) if self.local_input || watched.is_some() => code.as_str().to_owned(),
            _ => "not_optimized".to_owned(),
        };
        self.record(&run, Stage::Dispatch, EventKind::DispatchIntent, |e| {
            e.reason_code = input;
        })
        .await
        .map_err(|error| error.with_delivery(DeliveryState::NotSent))?;
        // The last moment before the send: a withdrawn approval sends the
        // request as it came.
        if let Some((policies, admitted)) = &watched
            && let Some(promotions) = policies.promotions()
            && reduced.is_some()
            && (!promotions.still(&admitted.record_id) || self.bypassed())
        {
            reduced = None;
            why = "approval_withdrawn".to_owned();
        }
        let watch = watched.and_then(|(policies, admitted)| {
            Some(Watch {
                promotions: policies.promotions()?.clone(),
                record_id: admitted.record_id,
                optimized: reduced.is_some(),
                started_unix_ms: parts.clock.now().ok()?.unix_ms,
            })
        });
        let call = Call {
            kind: Kind::Main,
            // `accept` refused the request if there is none.
            transport: parts.transport.as_ref().ok_or_else(|| {
                RunError::new(ErrorCode::Internal, trace.clone())
                    .with_delivery(DeliveryState::NotSent)
            })?,
            native: reduced.as_ref().unwrap_or(&accepted.native),
            headers: &headers,
            data_class: DEFAULT_DATA_CLASS,
            origin: None,
            bound: &bound,
            // The coordinator takes the process's permits.
            admit: None,
        };
        // History only: a record that cannot be written stops nothing.
        let keep = |answer, attempt| {
            let (native, sent) = (&accepted.native, reduced.as_ref());
            let record = changes::record(native, sent, plan.as_ref(), &why, answer, attempt);
            let (project, run) = (run.project_id().clone(), run.run_id().clone());
            parts.store.record_changes(project, run, record)
        };
        let mut attempt = match parts.coordinator.dispatch(&budget, call).await {
            Ok(attempt) => attempt,
            Err(error) => {
                let delivery = error.safe().delivery;
                let outcome = if delivery == DeliveryState::NotSent {
                    "not_sent"
                } else {
                    let _ = keep(SentAnswer::NotReceived, None).await;
                    "unknown_outcome"
                };
                let _ = self
                    .record(&run, Stage::Dispatch, EventKind::Failed, |e| {
                        e.reason_code = reason(outcome);
                        e.delivery = Some(delivery);
                    })
                    .await;
                return Err(explain(error, &bound).into());
            }
        };
        // Attempts are kept, and can be named in events, only with a store and
        // the ledger that records them.
        let keeps = accepted.policy.storage != Storage::None && parts.coordinator.has_ledger();
        let kept = keeps.then(|| attempt.id().clone());
        let _ = keep(SentAnswer::ProviderReply, kept.clone()).await;
        let status = attempt.status();
        // Nothing has reached the client yet, but no other answer may replace
        // this one.
        let allowed = attempt.commit().clone();
        // An error status is a whole body, whatever was asked for.
        if accepted.native.view().stream && (200..=299).contains(&status) {
            let (sender, body) = relay::channel(parts.coordinator.scheduler().cloned());
            let id = run.run_id().clone();
            let stream = Stream {
                run,
                accepted,
                attempt,
                budget,
                kept,
                meter,
                watch,
            };
            // Tracked, so that a shutdown waits for it to be finalized.
            self.tasks.spawn(self.clone().relay(stream, sender));
            return Ok(Reply::new(id, status, allowed, body));
        }
        let body = match attempt.read_to_end(MAX_RESPONSE_BYTES).await {
            Ok(body) => Bytes::from(body),
            Err(error) => {
                let _ = attempt.finish(None).await;
                let _ = self
                    .record(&run, Stage::Upstream, EventKind::Failed, |e| {
                        e.attempt_id = kept;
                        e.reason_code = reason("unknown_outcome");
                        e.delivery = Some(DeliveryState::Incomplete);
                    })
                    .await;
                return Err(error.into());
            }
        };

        let answer = self.dialect.answer(&body);
        if let Some(meter) = &mut meter {
            if (200..=299).contains(&status) && !answer.failed {
                meter.first_useful();
                meter.finished(Counted::Delivered);
            }
            if let Some(scheduler) = parts.coordinator.scheduler() {
                let usage = answer.usage.as_ref().map(Measurement::usage);
                scheduler.meter().usage(usage.as_ref());
            }
        }
        // Kept before the caller can learn the ID and continue from it.
        if let (Some(continuation), Some(kept), 200..=299) =
            (&self.continuation, answer.kept.clone(), status)
            && accepted.facts.stores
        {
            let model = accepted.model.clone();
            continuation.keep(run.scope(), model, kept).await;
        }
        let evidence = self.evidence(&attempt, &accepted, &answer);
        if let (Some(watch), 200..=299) = (watch, status) {
            self.watched(watch, evidence.as_ref()).await;
        }
        // A failed write keeps the hold; the provider's answer still stands.
        let _ = attempt.finish(evidence).await;

        let (kind, outcome) = match status {
            200..=299 if answer.failed => (EventKind::Failed, "upstream_error"),
            200..=299 if answer.is_answer => (EventKind::Delivered, outcome(answer.stop)),
            200..=299 => (EventKind::Delivered, "unknown_outcome"),
            _ => (EventKind::Failed, "upstream_error"),
        };
        let _ = self
            .record(&run, Stage::Upstream, kind, |e| {
                e.attempt_id = kept;
                e.reason_code = reason(outcome);
                e.delivery = Some(DeliveryState::Completed);
                e.usage = answer.usage.as_ref().map(Measurement::usage);
            })
            .await;
        self.report_actions(&run, &accepted.native, |log, turn| {
            if !(200..=299).contains(&status) || !answer.is_answer {
                return;
            }
            self.dialect.answer_calls(&body, run.trace_id(), log, turn);
            if answer.stop != Stop::Finished {
                log.interrupt(turn);
            }
        });
        if parts.capture.is_some() {
            let response = NativeEnvelope::opaque(self.dialect.protocol(), &*body);
            self.capture(&run, &accepted.policy, ContentStage::Response, &response)
                .await;
        }

        let id = run.run_id().clone();
        Ok(Reply::new(id, status, allowed, Body::whole(body)))
    }

    /// Relays a streamed answer, then finalizes it. Every way a stream can end
    /// comes through here, once.
    async fn relay(self: Arc<Self>, stream: Stream, mut sender: Sender) {
        let Stream {
            run,
            accepted,
            mut attempt,
            budget,
            kept,
            mut meter,
            watch,
        } = stream;
        let capture = self.parts.capture.is_some() && accepted.policy.capture_content;
        let mut observer = self.dialect.observer(capture.then_some(MAX_ITEM_BYTES));
        let continuation = self.continuation.clone();
        let continuation = continuation.filter(|_| accepted.facts.stores);
        let (scope, model) = (run.scope().clone(), accepted.model.clone());
        let keep = move |kept| -> BoxFuture<'static, ()> {
            let (continuation, scope) = (continuation.clone(), scope.clone());
            let model = model.clone();
            Box::pin(async move {
                if let Some(continuation) = continuation {
                    continuation.keep(&scope, model, kept).await;
                }
            })
        };
        let Relayed {
            ended,
            first_useful,
            answered,
        } = relay::pump(
            &mut attempt,
            &budget,
            &mut *observer,
            &mut sender,
            &*self.parts.clock,
            meter.as_ref(),
            &keep,
        )
        .await;

        let complete = observer.is_complete();
        let measured = observer.usage();
        let evidence = measured
            .as_ref()
            .filter(|(_, billable)| *billable)
            .and_then(|(measured, _)| self.usage_evidence(&attempt, &accepted, measured));
        let measured = measured.map(|(measured, _)| measured);
        if let Some(scheduler) = self.parts.coordinator.scheduler() {
            let usage = measured.as_ref().map(Measurement::usage);
            scheduler.meter().usage(usage.as_ref());
        }
        if let Some(watch) = watch
            && complete
        {
            self.watched(watch, evidence.as_ref()).await;
        }
        // Closes the connection and frees the permit. Anything but final
        // usage keeps the hold.
        let _ = attempt.finish(evidence).await;

        if let Some(at) = first_useful {
            let _ = self
                .record(&run, Stage::Upstream, EventKind::FirstContent, |e| {
                    e.at_unix_ms = at;
                    e.attempt_id = kept.clone();
                })
                .await;
        }
        let failure = match ended {
            _ if answered => None,
            _ if observer.has_error() => Some("stream_error"),
            Ended::ClientGone => Some("client_disconnected"),
            Ended::Failed(ErrorCode::Deadline) => Some("deadline"),
            Ended::Failed(_) => Some("unknown_outcome"),
            Ended::Eof if complete || observer.has_failed() => None,
            Ended::Eof => Some("incomplete_stream"),
        };
        if let Some(meter) = &mut meter {
            meter.finished(match failure {
                None => Counted::Delivered,
                Some("client_disconnected") => Counted::ClientGone,
                Some(_) => Counted::Failed,
            });
        }
        let (kind, outcome, delivery) = match failure {
            Some(failure) => (EventKind::Failed, failure, DeliveryState::Incomplete),
            None => {
                let stop = if observer.has_failed() {
                    Stop::Unknown
                } else {
                    observer.stop()
                };
                let outcome = outcome(stop);
                (EventKind::Delivered, outcome, DeliveryState::Completed)
            }
        };
        let _ = self
            .record(&run, Stage::Upstream, kind, |e| {
                e.attempt_id = kept;
                e.reason_code = reason(outcome);
                e.delivery = Some(delivery);
                e.usage = measured.as_ref().map(Measurement::usage);
            })
            .await;
        self.report_actions(&run, &accepted.native, |log, turn| {
            // An interrupted stream leaves its calls unresolved, and so does
            // a block that never ended.
            let whole = delivery == DeliveryState::Completed
                && complete
                && observer.stop() == Stop::Finished;
            let calls = observer.tool_calls();
            for call in &calls {
                match &call.id {
                    Some(id) => {
                        log.request(turn, id.clone());
                    }
                    None => log.skip(),
                }
            }
            if !whole || calls.iter().any(|call| !call.complete) {
                log.interrupt(turn);
            }
        });
        if let Some(message) = observer.into_message() {
            let response = NativeEnvelope::opaque(self.dialect.protocol(), message);
            self.capture(&run, &accepted.policy, ContentStage::Response, &response)
                .await;
        }
        // Ends the client's body, after everything above is durable.
        drop(sender);
    }

    /// What the response proves about its cost. `None` keeps the whole hold.
    fn evidence(&self, attempt: &Attempt, accepted: &Accepted, answer: &Whole) -> Option<Evidence> {
        if let Some(measured) = &answer.usage {
            return self.usage_evidence(attempt, accepted, measured);
        }
        let source_id = attempt.id().as_str().to_owned();
        (answer.is_error && self.dialect.unbilled(attempt.status())).then(|| {
            Evidence::Receipt(Receipt {
                source_id,
                currency: "USD".into(),
                amount: Usd::default(),
            })
        })
    }

    fn usage_evidence(
        &self,
        attempt: &Attempt,
        accepted: &Accepted,
        measured: &Measurement,
    ) -> Option<Evidence> {
        let source_id = attempt.id().as_str().to_owned();
        let location = &accepted.facts.priced_at;
        let query = self.query(&accepted.model, &accepted.facts, location);
        let at = self.parts.clock.now().ok()?;
        let charge = Box::new(self.parts.prices.price(&query, measured, at.unix_ms));
        Some(Evidence::Usage { source_id, charge })
    }
}

/// An answer that is being streamed.
struct Stream {
    run: RunRequest,
    accepted: Accepted,
    attempt: Attempt,
    budget: RunBudget,
    kept: Option<AttemptId>,
    meter: Option<RunMeter>,
    watch: Option<Watch>,
}

/// A run of a promoted workload, to be counted when it ends.
struct Watch {
    promotions: Arc<Promotions>,
    record_id: String,
    optimized: bool,
    started_unix_ms: u64,
}

fn is_model_name(model: &str) -> bool {
    model.len() <= 200
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-/@".contains(&b))
}

/// How a whole answer ended. None of these says that the task was done.
fn outcome(stop: Stop) -> &'static str {
    match stop {
        Stop::Finished => "completed_transport",
        Stop::Refusal => "refusal",
        Stop::Truncated => "truncated",
        Stop::Paused => "paused",
        Stop::Unknown => "unknown_outcome",
    }
}

fn reason(code: &str) -> Option<ReasonCode> {
    ReasonCode::new(code).ok()
}

/// Says what to configure when the budget refused the call.
fn explain(error: RunError, bound: &Result<Reservation, Unbounded>) -> RunError {
    if error.safe().code != ErrorCode::BudgetExceeded {
        return error;
    }
    match bound {
        Err(Unbounded::Tool(_)) => error.with_field(
            "body",
            "cost_cannot_be_bounded_remove_server_tools_and_unlisted_fields",
        ),
        Err(_) => error.with_field(
            "model",
            "no_price_for_this_model_use_one_listed_in_config_prices",
        ),
        Ok(_) => error.with_field(
            "spending.project_limit_usd",
            "raise_it_and_policy.limits.max_spend_usd_to_cover_the_bound",
        ),
    }
}
