use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue};
use zipthink_accounting::{Charge, Ledger, RateSheet};
use zipthink_core::{
    AttemptId, AttemptRecord, Clock, ErrorCode, Event, EventSink, Fingerprint, IdempotencyKey,
    JobId, Operation, PageRequest, ProjectId, Protocol, Provider, RunError, RunId, RunRecord,
    RunStore, Scope, SessionId, SourceMapping, SourceStore, StoreError, TaskId, TraceId,
    builtin_registry,
    config::Connection,
    policy::{EffectivePolicy, PartialPolicy},
};
use zipthink_decision::{ClientOffer, NativeCause, Route, Task, negotiate_handoff};
use zipthink_engine::{
    Caller, CancellationToken, Keyed, MAX_PLANNED_BYTES, Messages, MessagesParts, Plan, PlanInput,
    Planner, SESSION_HEADER, TASK_HEADER, Unsent,
};
use zipthink_eval::jobs::{Created, JobError, JobRequest, JobStatus, Jobs};
use zipthink_providers::Transport;
use zipthink_runtime::{Class, Coordinator, Limits, Scheduler};

use crate::answer::{Answer, Registration, keep_originals};

/// The price sheet of a client built without one: no model has a price, so
/// nothing that costs money can be sent.
const NO_PRICES: &str = r#"{"version":"unpriced","synthetic":true,"rows":[]}"#;

pub(crate) type InFlight = Arc<Mutex<HashMap<(ProjectId, TraceId), CancellationToken>>>;

/// One request in a provider's native form, sent byte for byte.
pub struct Input {
    pub protocol: Protocol,
    pub body: Bytes,
}

impl Input {
    pub fn new(protocol: Protocol, body: impl Into<Bytes>) -> Self {
        Self {
            protocol,
            body: body.into(),
        }
    }

    /// An Anthropic `/v1/messages` body.
    pub fn messages(body: impl Into<Bytes>) -> Self {
        Self::new(Protocol::AnthropicMessages, body)
    }
}

impl fmt::Debug for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Input({:?}, <content redacted>)", self.protocol)
    }
}

/// An original to keep for one run, such as the text a summary stands for.
#[derive(Clone)]
pub struct Original {
    /// The name, revision and ranges that may be read.
    pub allowed: SourceMapping,
    pub text: String,
}

/// Who would receive a decision, checked before anything is sent.
#[derive(Clone, Copy)]
pub struct Recipient<'a> {
    pub task: Task,
    pub offer: ClientOffer<'a>,
}

/// What one call asks for, in place of the gateway's headers.
#[derive(Default)]
pub struct RunOptions<'a> {
    /// Name it to cancel the run while [`Client::run`] is still waiting.
    pub trace: Option<TraceId>,
    pub session: Option<SessionId>,
    pub task: Option<TaskId>,
    /// One more policy layer, which can only narrow.
    pub policy: Option<PartialPolicy>,
    /// The `anthropic-version` to send.
    pub api_version: Option<String>,
    /// `anthropic-beta` names, each approved in the capability registry.
    pub betas: Vec<String>,
    pub idempotency_key: Option<IdempotencyKey>,
    pub recipient: Option<Recipient<'a>>,
    pub originals: Vec<Original>,
}

impl fmt::Debug for RunOptions<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunOptions")
            .field("trace", &self.trace)
            .field("originals", &self.originals.len())
            .finish_non_exhaustive()
    }
}

/// What the store and the ledger hold about one run.
#[derive(Debug)]
pub struct Inspection {
    pub run: RunRecord,
    /// Recorded by the ledger: empty without one.
    pub attempts: Vec<AttemptRecord>,
    /// With their sequence numbers, in order.
    pub events: Vec<(u64, Event)>,
    /// What the ledger holds for each attempt it knows. An attempt that is not
    /// here, or has no `paid` amount, cost an unknown amount, never zero.
    pub charges: Vec<(AttemptId, Charge)>,
}

/// Something to cancel.
#[derive(Debug, Clone)]
pub enum Work {
    Run(TraceId),
    Comparison(JobId),
}

/// Why no client was built.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum BuildError {
    /// A required part was not given: `provider`, `store`, `clock` or `policy`.
    Missing(&'static str),
    /// The connection cannot send, such as one without the origin it needs.
    Connection(String),
    /// The built-in capability documents or price sheet did not load.
    Builtin,
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(part) => write!(f, "the client needs a {part}"),
            Self::Connection(why) => write!(f, "the connection cannot be used: {why}"),
            Self::Builtin => f.write_str("a built-in document did not load"),
        }
    }
}

impl std::error::Error for BuildError {}

enum Wire {
    Injected(Arc<dyn Provider>),
    #[cfg(feature = "http")]
    Network(zipthink_providers::SecretLookup),
}

impl Wire {
    fn transport(&self, connection: &Connection) -> Result<Transport, BuildError> {
        let built = match self {
            Self::Injected(provider) => Transport::injected(connection, provider.clone()),
            #[cfg(feature = "http")]
            Self::Network(secrets) => Transport::new(connection, secrets.clone()),
        };
        built.map_err(|refusal| BuildError::Connection(format!("{refusal:?}")))
    }
}

/// The parts of a [`Client`]. A provider, a store, a clock and a policy are
/// required.
#[derive(Default)]
pub struct ClientBuilder {
    provider: Option<(Connection, Wire)>,
    store: Option<Arc<dyn RunStore>>,
    clock: Option<Arc<dyn Clock>>,
    policy: Option<EffectivePolicy>,
    events: Option<Arc<dyn EventSink>>,
    prices: Option<(RateSheet, String)>,
    ledger: Option<Ledger>,
    sources: Option<Arc<dyn SourceStore>>,
    jobs: Option<Arc<Jobs>>,
}

impl fmt::Debug for ClientBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientBuilder").finish_non_exhaustive()
    }
}

impl ClientBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// The application's own provider, for the connection it stands for.
    pub fn provider(mut self, connection: Connection, provider: Arc<dyn Provider>) -> Self {
        self.provider = Some((connection, Wire::Injected(provider)));
        self
    }

    /// The network adapter instead. `secrets` is asked for the connection's
    /// credential when a request leaves.
    #[cfg(feature = "http")]
    pub fn network(
        mut self,
        connection: Connection,
        secrets: zipthink_providers::SecretLookup,
    ) -> Self {
        self.provider = Some((connection, Wire::Network(secrets)));
        self
    }

    pub fn store(mut self, store: Arc<dyn RunStore>) -> Self {
        self.store = Some(store);
        self
    }

    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// The snapshot every run starts from.
    pub fn policy(mut self, policy: EffectivePolicy) -> Self {
        self.policy = Some(policy);
        self
    }

    /// Takes each recorded event and each run's tool-call metadata.
    pub fn events(mut self, sink: Arc<dyn EventSink>) -> Self {
        self.events = Some(sink);
        self
    }

    /// The price rows that bound each send; `billing` is the connection name
    /// in them. A send whose cost has no bound is refused, so every
    /// connection but a local one needs them.
    pub fn prices(mut self, prices: RateSheet, billing: impl Into<String>) -> Self {
        self.prices = Some((prices, billing.into()));
        self
    }

    /// Reserves and settles each send. A spending cap must survive a restart,
    /// so without a ledger only calls that cost nothing are sent: a local
    /// runtime, or price rows at zero.
    pub fn ledger(mut self, ledger: Ledger) -> Self {
        self.ledger = Some(ledger);
        self
    }

    /// Where originals are kept when the policy retains them for a session.
    /// Without it, or otherwise, they are in memory and end with their run.
    pub fn sources(mut self, store: Arc<dyn SourceStore>) -> Self {
        self.sources = Some(store);
        self
    }

    /// Serves [`Client::compare`].
    pub fn comparisons(mut self, jobs: Arc<Jobs>) -> Self {
        self.jobs = Some(jobs);
        self
    }

    /// Reads nothing and sends nothing.
    pub fn build(self) -> Result<Client, BuildError> {
        let missing = BuildError::Missing;
        let (connection, wire) = self.provider.ok_or(missing("provider"))?;
        let store = self.store.ok_or(missing("store"))?;
        let clock = self.clock.ok_or(missing("clock"))?;
        let policy = self.policy.ok_or(missing("policy"))?;
        let registry = || builtin_registry().map_err(|_| BuildError::Builtin);
        let ledger = self.ledger;
        let (prices, billing) = match self.prices {
            Some(prices) => prices,
            None => {
                let none = RateSheet::parse(NO_PRICES).map_err(|_| BuildError::Builtin)?;
                (none, "unpriced".into())
            }
        };
        let scheduler = Scheduler::new(clock.clone(), Limits::default());
        let provider = connection.provider.as_str();
        let protocols: &[Protocol] = match provider {
            "openai" => &[Protocol::OpenaiChatCompletions, Protocol::OpenaiResponses],
            _ => &[Protocol::AnthropicMessages],
        };
        let mut services = Vec::new();
        for &protocol in protocols {
            let parts = MessagesParts {
                coordinator: Coordinator::new(clock.clone(), ledger.clone())
                    .with_scheduler(scheduler.clone(), Class::Live),
                store: store.clone(),
                capture: None,
                transport: Some(wire.transport(&connection)?),
                provider: provider.to_owned(),
                prices: prices.clone(),
                price_connection: billing.clone(),
                policy: policy.policy().clone(),
                registry: registry()?,
                sink: self.events.clone(),
                clock: clock.clone(),
            };
            let service = match protocol {
                Protocol::OpenaiChatCompletions => Messages::chat_completions(parts, None),
                Protocol::OpenaiResponses => Messages::responses(parts, None, &connection, None),
                _ => Messages::new(parts),
            };
            services.push((protocol, service.emitting()));
        }
        let alias = connection.alias.clone();
        let planner = Planner::for_connection(
            connection,
            registry()?,
            prices,
            &billing,
            clock.clone(),
            MAX_PLANNED_BYTES,
        );
        Ok(Client {
            services,
            planner,
            alias,
            store,
            ledger,
            clock,
            policy,
            sources: self.sources,
            jobs: self.jobs,
            in_flight: InFlight::default(),
        })
    }
}

/// See the crate documentation.
pub struct Client {
    services: Vec<(Protocol, Arc<Messages>)>,
    planner: Planner,
    /// The connection that originals may be read for.
    alias: zipthink_core::policy::Alias,
    store: Arc<dyn RunStore>,
    ledger: Option<Ledger>,
    clock: Arc<dyn Clock>,
    policy: EffectivePolicy,
    sources: Option<Arc<dyn SourceStore>>,
    jobs: Option<Arc<Jobs>>,
    in_flight: InFlight,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

fn new_trace() -> Result<TraceId, RunError> {
    // Generation fails only if the OS cannot supply randomness.
    TraceId::generate().map_err(|_| {
        let unknown = TraceId::new("trc_unavailable").expect("a valid ID");
        RunError::new(ErrorCode::Internal, unknown)
    })
}

/// Before anything else: may this principal do `operation`?
fn require(scope: &Scope, operation: Operation, trace: &TraceId) -> Result<(), RunError> {
    match scope.allows(operation) {
        true => Ok(()),
        false => Err(RunError::new(ErrorCode::Denied, trace.clone())),
    }
}

/// An agent that reads no handoff version written here is refused.
fn negotiate(recipient: &Recipient<'_>, trace: &TraceId) -> Result<Route, RunError> {
    match negotiate_handoff(recipient.task, &recipient.offer) {
        Route::Native(NativeCause::UnsupportedVersion) => {
            Err(RunError::new(ErrorCode::UnsupportedVersion, trace.clone())
                .with_field("recipient.handoff_versions", "unsupported_version"))
        }
        route => Ok(route),
    }
}

impl Client {
    /// The policy with the call's layer on it, which must not widen it.
    fn narrowed(
        &self,
        options: &RunOptions<'_>,
        trace: &TraceId,
    ) -> Result<EffectivePolicy, RunError> {
        let Some(layer) = &options.policy else {
            return Ok(self.policy.clone());
        };
        self.policy.restrict(layer).map_err(|error| {
            RunError::new(ErrorCode::MalformedRequest, trace.clone()).with_rejected(error)
        })
    }

    /// Sends once, as the gateway's route for this protocol does. The answer is
    /// the provider's own, whatever its status. Dropping this future, or the
    /// answer before its end, cancels the run; nothing is retried.
    pub async fn run(
        &self,
        scope: &Scope,
        input: Input,
        options: RunOptions<'_>,
    ) -> Result<Answer, RunError> {
        let trace = match &options.trace {
            Some(trace) => trace.clone(),
            None => new_trace()?,
        };
        require(scope, Operation::Run, &trace)?;
        let effective = self.narrowed(&options, &trace)?;
        if let Some(recipient) = &options.recipient {
            negotiate(recipient, &trace)?;
        }
        let headers = headers(&options, &trace)?;
        let service = self.services.iter().find(|(p, _)| *p == input.protocol);
        let (_, service) = service.ok_or_else(|| {
            RunError::new(ErrorCode::Unsupported, trace.clone())
                .with_field("protocol", "not_served_by_this_connection")
        })?;
        let deadline = Duration::from_millis(effective.policy().deadline_ms);
        let fingerprint = Fingerprint::of(&[
            &input.body,
            effective.revision().as_bytes(),
            options
                .api_version
                .as_deref()
                .unwrap_or_default()
                .as_bytes(),
            options.betas.join(",").as_bytes(),
        ]);
        let policy = effective.policy().clone();
        let accepted = service.accept(&trace, &headers, input.body, Some(effective))?;
        // Kept before the send, so that a refusal costs nothing.
        let sources = keep_originals(
            &options,
            scope,
            &policy,
            &self.alias,
            &self.clock,
            deadline,
            self.sources.as_ref(),
            &trace,
        )
        .await?;
        let cancel = CancellationToken::new();
        let registration = Registration::new(&self.in_flight, &scope.project, &trace, &cancel)?;
        let caller = Caller {
            principal: scope.principal.clone(),
            project: scope.project.clone(),
        };
        let keyed = options
            .idempotency_key
            .map(|key| Keyed { key, fingerprint });
        let sent = service.send_cancellable(
            caller,
            trace.clone(),
            headers,
            accepted,
            keyed,
            cancel.clone(),
        );
        let reply = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return Err(RunError::new(ErrorCode::Cancelled, trace));
            }
            reply = sent => reply,
        };
        let reply = reply.map_err(|unsent| match unsent {
            Unsent::Refused(error) => error,
            Unsent::Submitted(earlier) => RunError::new(
                ErrorCode::Conflict,
                earlier.unwrap_or_else(|| trace.clone()),
            )
            .with_field("idempotency_key", "already_submitted"),
        })?;
        Ok(Answer::new(trace, reply, registration, cancel, sources))
    }

    /// The plan [`Client::run`]'s input would get. It cannot send or store.
    pub fn preview(
        &self,
        scope: &Scope,
        input: Input,
        options: RunOptions<'_>,
    ) -> Result<Plan, RunError> {
        let trace = match &options.trace {
            Some(trace) => trace.clone(),
            None => new_trace()?,
        };
        require(scope, Operation::Run, &trace)?;
        let policy = self.narrowed(&options, &trace)?;
        if let Some(recipient) = &options.recipient {
            negotiate(recipient, &trace)?;
        }
        let malformed = |reason| {
            RunError::new(ErrorCode::MalformedRequest, trace.clone()).with_field("body", reason)
        };
        if input.protocol != Protocol::AnthropicMessages {
            return Err(RunError::new(ErrorCode::Unsupported, trace.clone())
                .with_field("protocol", "not_planned"));
        }
        let native = zipthink_core::NativeEnvelope::parse(input.protocol, &*input.body)
            .map_err(|_| malformed("not_a_json_object_with_unique_keys"))?;
        Ok(self.planner.plan(&PlanInput {
            native: &native,
            policy: &policy,
            api_version: options.api_version.as_deref(),
            bypass: false,
            bypass_revision: 0,
        }))
    }

    /// One run of this principal's project. A run that is still streaming is
    /// recorded as delivered or failed only once its stream ends.
    pub async fn inspect(&self, scope: &Scope, run: RunId) -> Result<Inspection, RunError> {
        let trace = new_trace()?;
        require(scope, Operation::ReadTraces, &trace)?;
        let failed = |error: StoreError| error.into_run_error(trace.clone());
        let project = || scope.project.clone();
        let record = self.store.run(project(), run.clone()).await;
        let record = record.map_err(failed)?;
        let attempts = self.store.attempts(project(), run.clone()).await;
        let attempts = attempts.map_err(failed)?;
        let events = self
            .store
            .events(project(), run, 0, PageRequest::MAX_LIMIT)
            .await
            .map_err(failed)?;
        let mut charges = Vec::new();
        if let Some(ledger) = &self.ledger {
            for attempt in &attempts {
                match ledger.charge(project(), attempt.id.clone()).await {
                    Ok(charge) => charges.push((attempt.id.clone(), charge)),
                    Err(StoreError::NotFound) => {}
                    Err(error) => return Err(failed(error)),
                }
            }
        }
        Ok(Inspection {
            run: record,
            attempts,
            events,
            charges,
        })
    }

    fn jobs(&self, scope: &Scope, trace: &TraceId) -> Result<&Arc<Jobs>, RunError> {
        require(scope, Operation::Compare, trace)?;
        self.jobs.as_ref().ok_or_else(|| {
            RunError::new(ErrorCode::Unsupported, trace.clone())
                .with_field("comparisons", "not_configured")
        })
    }

    /// Submits a comparison job; the same input under the same key is the same
    /// job. The injected [`Jobs`] must have been started.
    pub async fn compare(
        &self,
        scope: &Scope,
        key: &IdempotencyKey,
        request: JobRequest,
    ) -> Result<Created, RunError> {
        let trace = new_trace()?;
        let jobs = self.jobs(scope, &trace)?;
        let created = jobs.create(scope, key, request).await;
        created.map_err(|error| job_error(error, trace))
    }

    pub async fn comparison(&self, scope: &Scope, job: JobId) -> Result<JobStatus, RunError> {
        let trace = new_trace()?;
        let jobs = self.jobs(scope, &trace)?;
        let status = jobs.status(&scope.project, job).await;
        status.map_err(|error| job_error(error, trace))
    }

    /// Cancels a run in flight in this client, or a comparison job. A run that
    /// has ended, or is another project's, is `not_found`.
    pub async fn cancel(&self, scope: &Scope, work: Work) -> Result<(), RunError> {
        match work {
            Work::Run(trace) => {
                require(scope, Operation::Run, &trace)?;
                let runs = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
                let key = (scope.project.clone(), trace);
                match runs.get(&key) {
                    Some(token) => {
                        token.cancel();
                        Ok(())
                    }
                    None => Err(RunError::new(ErrorCode::NotFound, key.1)),
                }
            }
            Work::Comparison(job) => {
                let trace = new_trace()?;
                let jobs = self.jobs(scope, &trace)?;
                let cancelled = jobs.cancel(&scope.project, job).await;
                cancelled.map(drop).map_err(|error| job_error(error, trace))
            }
        }
    }

    /// Which form of a decision this recipient may be given. Nothing is sent.
    pub fn handoff(
        &self,
        scope: &Scope,
        task: Task,
        offer: ClientOffer<'_>,
    ) -> Result<Route, RunError> {
        let trace = new_trace()?;
        require(scope, Operation::Run, &trace)?;
        negotiate(&Recipient { task, offer }, &trace)
    }

    /// Waits for every run and ledger write. Read or drop the answers first,
    /// and call it before closing the store.
    pub async fn shutdown(&self) {
        for (_, service) in &self.services {
            service.drain().await;
        }
    }
}

fn headers(options: &RunOptions<'_>, trace: &TraceId) -> Result<HeaderMap, RunError> {
    let mut headers = HeaderMap::new();
    let betas = (!options.betas.is_empty()).then(|| options.betas.join(","));
    for (name, field, value) in [
        (
            "anthropic-version",
            "api_version",
            options.api_version.as_deref(),
        ),
        ("anthropic-beta", "betas", betas.as_deref()),
        (
            SESSION_HEADER,
            "session",
            options.session.as_ref().map(SessionId::as_str),
        ),
        (
            TASK_HEADER,
            "task",
            options.task.as_ref().map(TaskId::as_str),
        ),
    ] {
        let Some(value) = value else {
            continue;
        };
        let value = HeaderValue::from_str(value).map_err(|_| {
            RunError::new(ErrorCode::MalformedRequest, trace.clone())
                .with_field(field, "invalid_value")
        })?;
        headers.insert(name, value);
    }
    Ok(headers)
}

fn job_error(error: JobError, trace: TraceId) -> RunError {
    let (code, field, reason) = match error {
        JobError::NotFound => (ErrorCode::NotFound, "job", "not_found"),
        JobError::KeyReused => (
            ErrorCode::Conflict,
            "idempotency_key",
            "used_with_different_input",
        ),
        JobError::TooManyWaiting => (ErrorCode::Capacity, "job", "too_many_waiting"),
        JobError::Invalid { field, reason } => (ErrorCode::MalformedRequest, field, reason),
        JobError::Store => (ErrorCode::StoreUnavailable, "job", "store"),
    };
    RunError::new(code, trace).with_field(field, reason)
}
