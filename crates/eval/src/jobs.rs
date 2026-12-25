//! Capped comparison jobs: a fixed grid of case, variant, repeat and cache
//! stratum, run by a few workers that lease one cell at a time.
//!
//! A cell is `queued`, `leased`, then `sent` once its dispatch intent is
//! recorded. Only a leased cell can be taken over. A sent one that loses its
//! worker is `unresolved` and is never sent again. A paid job's cap is one more
//! ledger limit, checked in the same write as each reservation.

mod queue;
mod report;
mod review;
mod variant;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{sync::watch, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use zipthink_accounting::{Ledger, Limits, Measurement, RateSheet};
use zipthink_core::{
    Admission, AttemptId, Clock, EndpointId, ErrorCode, Event, EventSink, Fingerprint,
    IdempotencyKey, JobId, Limit, LimitScope, Measure, NativeEnvelope, Operation, PolicyV1,
    ProjectId, Protocol, RunError, RunHeader, RunRequest, RunStore, Scope, SinkError, StoreError,
    TraceId,
    config::DEFAULT_DATA_CLASS,
    policy::{Alias, Mode, Storage, Usd},
};
use zipthink_decision::{Allowlist, ExpansionRequest, ProvisionalExpansion, ValidatedDecision};
use zipthink_providers::{Ask, Transport};
use zipthink_runtime::{Coordinator, Kind, RunSpec, renderer_body};

pub use queue::{Claim, JobQueue};
pub use review::{
    Capture, Labels, ReviewError, ReviewItem, ReviewList, ReviewRole, ReviewSubmission, Reviewed,
    RubricCheck, TrialScore,
};
pub(crate) use variant::variant_error;
pub use variant::{Accept, Accepted, Armed, HelperPlan, HelperRoute, PaidCell, Variant, Variants};

use queue::{CellEnd, Inserted, NewJob};
use review::{Judging, SeenAnswers};
use variant::{NoReply, Seen};

use crate::{
    cases::{Case, Suite},
    replay::{ReplayContext, ReplayMode, admit},
    schedule::schedule,
    score::{Answer, JudgeSettings},
    variants::{
        Controls, Effort, Group, HelperSpec, MAX_OUTPUT_TOKENS, Models, NO_MODEL, Trial, TrialSpec,
        differences,
        expand::{self, RenderState, Rendering},
        handoff,
        input::InputStages,
        original_request, tool_names,
    },
};

pub const MAX_REPEATS: u32 = 20;
pub const MAX_VARIANTS: usize = 8;
/// Most cells of one job.
pub const MAX_CELLS: u32 = 2_000;
/// Most unfinished jobs of one project.
pub const MAX_WAITING_JOBS: i64 = 8;
/// Cells that run at once, apart from the permits of live requests.
pub const WORKERS: usize = 2;

/// An offline cell only talks to an in-process script.
const OFFLINE_LEASE_MS: u64 = 30_000;
/// Added to the run deadline, so a live worker never loses a sent cell.
const LEASE_MARGIN_MS: u64 = 10_000;
/// How long an idle worker waits before it looks for an expired lease.
const IDLE: Duration = Duration::from_secs(1);

macro_rules! names {
    ($(#[$doc:meta])* $name:ident { $($variant:ident => $text:literal,)* }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum $name {
            $($variant,)*
        }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)*
                }
            }

            fn parse(text: &str) -> Result<Self, StoreError> {
                match text {
                    $($text => Ok(Self::$variant),)*
                    _ => Err(StoreError::Unavailable),
                }
            }
        }
    };
}

names!(JobMode { Offline => "offline", Paid => "paid", });
names!(
    /// The provider cache state a cell is meant to run under.
    Stratum { Cold => "cold", Warm => "warm", }
);
names!(JobState {
    Queued => "queued",
    Running => "running",
    Cancelling => "cancelling",
    Completed => "completed",
    Cancelled => "cancelled",
});
names!(CellState {
    Queued => "queued",
    Leased => "leased",
    Sent => "sent",
    Completed => "completed",
    Failed => "failed",
    Unresolved => "unresolved",
    Cancelled => "cancelled",
});

impl JobState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }
}

/// Which trial a cell is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrialKey {
    pub suite_digest: String,
    pub case_id: String,
    pub repeat: u32,
    pub cache_stratum: Stratum,
    pub variant_id: String,
}

fn cold() -> Vec<Stratum> {
    vec![Stratum::Cold]
}

/// A submission. The project and principal are never part of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobRequest {
    pub suite_digest: String,
    pub variants: Vec<String>,
    pub repeats: u32,
    #[serde(default)]
    pub seed: u64,
    #[serde(default = "cold")]
    pub cache: Vec<Stratum>,
    pub mode: JobMode,
    /// Dollars, as a decimal string. Required for paid jobs.
    #[serde(default)]
    pub cap: Option<String>,
    /// The price sheet version. Required for paid jobs.
    #[serde(default)]
    pub price_revision: Option<String>,
    /// Sent with every arm. The provider's default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Created {
    pub job_id: JobId,
    pub cells: u32,
    pub mode: JobMode,
    /// False: the job is lost at a restart.
    pub durable: bool,
    /// Whether it may call a provider and spend up to its cap.
    pub outbound_calls: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobCell {
    pub ordinal: u32,
    pub case_id: String,
    pub variant_id: String,
    pub repeat: u32,
    pub cache_stratum: Stratum,
    pub state: CellState,
    /// A short code, never content.
    pub reason: Option<String>,
    /// The ledger attempts it dispatched.
    pub attempts: Vec<AttemptId>,
    /// The trace of its stored run, if it dispatched any attempt.
    pub trace_id: Option<TraceId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRecord {
    pub job_id: JobId,
    pub state: JobState,
    pub mode: JobMode,
    pub suite_digest: String,
    pub seed: u64,
    pub repeats: u32,
    /// Nanodollars.
    pub cap: Option<u64>,
    pub price_revision: Option<String>,
    pub last_event_id: u64,
    pub cells: Vec<JobCell>,
}

/// The job's ledger totals. They never overlap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cost {
    pub settled: Usd,
    pub held: Usd,
    /// Bounds of calls whose cost is unknown.
    pub unresolved: Usd,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobStatus {
    pub job: JobRecord,
    /// The whole job's bill, the judge's part included.
    pub cost: Cost,
    /// The judge's part of `cost`; the rest is what the policies spent.
    pub judge: Cost,
    pub durable: bool,
    /// The helper this job froze, for a job with an arm that calls one.
    pub helper: Option<HelperSpec>,
}

/// One step of a job's history. It holds no content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JobEvent {
    pub seq: u64,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cell: Option<u32>,
    pub at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobError {
    /// Missing, or another project's.
    NotFound,
    /// The submission key belongs to a different input.
    KeyReused,
    TooManyWaiting,
    Invalid {
        field: &'static str,
        reason: &'static str,
    },
    Store,
}

impl From<StoreError> for JobError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::NotFound => Self::NotFound,
            _ => Self::Store,
        }
    }
}

fn invalid<T>(field: &'static str, reason: &'static str) -> Result<T, JobError> {
    Err(JobError::Invalid { field, reason })
}

/// A suite the installation's configuration approves, by the digest it must
/// still have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuiteSource {
    pub directory: PathBuf,
    pub digest: String,
}

/// What paid jobs need. Without it there are none.
pub struct PaidDeps {
    pub coordinator: Coordinator,
    pub ledger: Ledger,
    pub runs: Arc<dyn RunStore>,
    pub transport: Transport,
    pub prices: RateSheet,
    /// The billing route of the price rows.
    pub price_connection: String,
    /// The connection the transport sends to; a case must allow it.
    pub connection: Alias,
    pub policy: Arc<PolicyV1>,
}

pub struct JobsParts {
    pub project: ProjectId,
    pub queue: JobQueue,
    pub suites: Vec<SuiteSource>,
    pub variants: Variants,
    pub paid: Option<PaidDeps>,
    pub clock: Arc<dyn Clock>,
}

/// Submits, runs, reports and cancels the comparison jobs of one installation.
pub struct Jobs {
    parts: JobsParts,
    models: Models,
    /// Moves after every stored change.
    changes: watch::Sender<u64>,
    /// The cancellation of each cell a worker of this process holds.
    active: Mutex<HashMap<(JobId, u32), CancellationToken>>,
    stop: CancellationToken,
    workers: Mutex<Vec<JoinHandle<()>>>,
    /// Without it no answer is stored.
    capture: Option<Capture>,
    judge: Option<JudgeSettings>,
    judge_lock: tokio::sync::Mutex<()>,
    /// Why a paid job is refused when there are no [`PaidDeps`].
    no_paid: &'static str,
    /// For agreement with `direct`; held in memory only.
    answers: Mutex<SeenAnswers>,
}

/// Offline trials export nothing.
struct NoEvents;

impl EventSink for NoEvents {
    fn emit(&self, _: Event) -> Result<(), SinkError> {
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Forgets a cell's cancellation however its turn ends.
struct Active<'a>(&'a Jobs, (JobId, u32));

impl Drop for Active<'_> {
    fn drop(&mut self) {
        lock(&self.0.active).remove(&self.1);
    }
}

impl Jobs {
    pub fn new(parts: JobsParts) -> Self {
        Self {
            parts,
            models: Models::default(),
            changes: watch::Sender::new(0),
            active: Mutex::default(),
            stop: CancellationToken::new(),
            workers: Mutex::default(),
            capture: None,
            judge: None,
            judge_lock: tokio::sync::Mutex::default(),
            no_paid: "paid_not_available",
            answers: Mutex::default(),
        }
    }

    /// The models the installation authorizes for comparisons.
    pub fn with_models(mut self, models: Models) -> Self {
        self.models = models;
        self
    }

    /// Says why this installation has no paid jobs.
    pub fn without_paid(mut self, reason: &'static str) -> Self {
        self.no_paid = reason;
        self
    }

    pub fn models(&self) -> &Models {
        &self.models
    }

    pub fn variants(&self) -> &Variants {
        &self.parts.variants
    }

    /// The variant's group, the model it asks for (if one is configured), and
    /// whether the current price sheet covers that model.
    pub fn describe<'a>(&'a self, variant: &'a dyn Variant) -> (Group, Option<&'a str>, bool) {
        let model = self.paid_model(variant);
        let now = self.parts.clock.now();
        let priced = match (&self.parts.paid, model, now) {
            (Some(paid), Some(model), Ok(now)) => covered(paid, model, now.unix_ms),
            _ => false,
        };
        (variant.group(), model, priced)
    }

    /// Why a paid submission would be refused for its helper, renderer or
    /// transfer destination.
    pub fn unavailable(&self, variant: &dyn Variant) -> Option<&'static str> {
        if handoff::transfer(variant.id()).is_some() {
            let paid = self.parts.paid.as_ref()?;
            return (!paid.transport.destination().is_mock() || paid.connection.as_str() != "mock")
                .then_some("mock_required");
        }
        let renders = variant.renders();
        if !renders {
            variant.encoder()?;
        }
        let paid = self.parts.paid.as_ref()?;
        let at = self.parts.clock.now().ok()?;
        let refused = |model: Result<&str, &'static str>, unpriced| match model {
            Err(reason) => Some(reason),
            Ok(model) if !covered(paid, model, at.unix_ms) => Some(unpriced),
            Ok(_) => None,
        };
        let helper = variant
            .encoder()
            .and_then(|_| refused(helper_model(paid), "helper_unpriced"));
        helper.or_else(|| {
            renders
                .then(|| refused(renderer_model(paid), "renderer_unpriced"))
                .flatten()
        })
    }

    /// The price sheet a paid submission must name, if paid jobs can run.
    pub fn price_revision(&self) -> Option<&str> {
        let paid = self.parts.paid.as_ref();
        paid.map(|paid| paid.prices.version())
    }

    /// The approved suites that still load with their approved digest. A
    /// withdrawn or changed suite is left out.
    pub async fn suites(&self) -> Vec<Suite> {
        self.load(self.parts.suites.clone()).await
    }

    async fn load(&self, sources: Vec<SuiteSource>) -> Vec<Suite> {
        let load = move || {
            sources
                .iter()
                .filter_map(|source| {
                    let suite = Suite::load(&source.directory).ok()?;
                    (suite.digest() == source.digest).then_some(suite)
                })
                .collect()
        };
        tokio::task::spawn_blocking(load).await.unwrap_or_default()
    }

    async fn suite(&self, digest: &str) -> Option<Suite> {
        let named = self.parts.suites.iter().filter(|s| s.digest == digest);
        self.load(named.cloned().collect()).await.pop()
    }

    /// Stores a job once per project and submission key. The same input under
    /// the same key returns the same job.
    pub async fn create(
        &self,
        scope: &Scope,
        key: &IdempotencyKey,
        mut request: JobRequest,
    ) -> Result<Created, JobError> {
        if !scope.allows(Operation::Compare) || scope.project != self.parts.project {
            return Err(JobError::NotFound);
        }
        if request.mode == JobMode::Paid && !scope.allows(Operation::Run) {
            return invalid("mode", "paid_needs_run_permission");
        }
        request.variants.sort();
        request.cache.sort();
        request.cache.dedup();
        let count = request.variants.len();
        request.variants.dedup();
        if count != request.variants.len() || !(1..=MAX_VARIANTS).contains(&count) {
            return invalid("variants", "one_to_eight_distinct_names");
        }
        if !(1..=MAX_REPEATS).contains(&request.repeats) {
            return invalid("repeats", "one_to_twenty");
        }
        if request.cache.is_empty() {
            return invalid("cache", "empty");
        }
        let cap = match &request.cap {
            Some(text) => Some(Usd::parse(text).ok_or(JobError::Invalid {
                field: "cap",
                reason: "invalid_amount",
            })?),
            None => None,
        };
        // One spelling of one amount.
        request.cap = cap.map(|cap| cap.to_string());
        let input = serde_json::to_vec(&request).map_err(|_| JobError::Store)?;
        let digest = *Fingerprint::of(&[b"zipthink.job.1", &input]).as_bytes();
        let key = if scope.principal.as_str().starts_with("remote_") {
            *Fingerprint::of(&[scope.principal.as_str().as_bytes(), key.as_bytes()]).as_bytes()
        } else {
            *key.as_bytes()
        };
        let queue = &self.parts.queue;
        if let Some((job_id, stored)) = queue.submission(scope.project.clone(), key).await? {
            if stored != digest {
                return Err(JobError::KeyReused);
            }
            let job = queue.job(scope.project.clone(), job_id).await?;
            return Ok(self.created(job.job_id, job.cells.len(), job.mode));
        }

        let Some(suite) = self.suite(&request.suite_digest).await else {
            return invalid("suite_digest", "not_an_approved_suite");
        };
        let mut variants = Vec::new();
        for name in &request.variants {
            let Some(variant) = self.parts.variants.get(name) else {
                return invalid("variants", "unknown_variant");
            };
            if !variant.modes().contains(&request.mode) {
                return invalid("variants", "mode_not_supported");
            }
            if variant.group() == Group::ModelChange {
                match &self.models.cheap {
                    None => return invalid("variants", "cheap_model_not_configured"),
                    Some(cheap) if Some(cheap) == self.models.main.as_ref() => {
                        return invalid("variants", "cheap_model_is_main_model");
                    }
                    Some(_) => {}
                }
            }
            variants.push(variant);
        }
        let controls = Controls {
            model: self.models.main.clone().unwrap_or_else(|| NO_MODEL.into()),
            cheap_model: self.models.cheap.clone(),
            effort: request.effort,
            max_output_tokens: MAX_OUTPUT_TOKENS,
            helper: variants
                .iter()
                .find_map(|v| v.encoder())
                .map(|encoder| HelperSpec {
                    model: (request.mode == JobMode::Paid)
                        .then_some(self.parts.paid.as_ref())
                        .flatten()
                        .and_then(|paid| helper_model(paid).ok())
                        .map(str::to_owned),
                    encoder: encoder.to_owned(),
                }),
            renderer: (request.mode == JobMode::Paid && variants.iter().any(|v| v.renders()))
                .then_some(self.parts.paid.as_ref())
                .flatten()
                .and_then(|paid| renderer_model(paid).ok())
                .map(str::to_owned),
        };
        let transfers = variants
            .iter()
            .filter(|v| handoff::transfer(v.id()).is_some())
            .count();
        let cases = if transfers > 0 {
            if transfers != count {
                return invalid("variants", "separate_transfer_job");
            }
            let Some(case) = suite
                .case(handoff::CASE)
                .filter(|case| handoff::approved(case))
            else {
                return invalid("suite_digest", "transfer_case_unavailable");
            };
            std::slice::from_ref(case)
        } else {
            suite.cases()
        };
        let cells = u32::try_from(cases.len())
            .ok()
            .and_then(|n| n.checked_mul(u32::try_from(variants.len()).ok()?))
            .and_then(|n| n.checked_mul(request.repeats))
            .and_then(|n| n.checked_mul(u32::try_from(request.cache.len()).ok()?));
        if !cells.is_some_and(|n| (1..=MAX_CELLS).contains(&n)) {
            return invalid("repeats", "too_many_cells");
        }
        match request.mode {
            JobMode::Offline => {
                if cap.is_some() || request.price_revision.is_some() {
                    return invalid("cap", "offline_jobs_spend_nothing");
                }
            }
            JobMode::Paid => self.check_paid(&request, cap, cases, &variants)?,
        }

        let job_id = JobId::generate().map_err(|_| JobError::Store)?;
        // Before the job exists, so that no cell can run without its limit.
        if let (Some(cap), Some(paid)) = (cap, &self.parts.paid) {
            let scope_of = LimitScope::Job(job_id.clone());
            paid.ledger
                .set_limit(scope.project.clone(), scope_of, Limit::Cap(cap))
                .await
                .map_err(|_| JobError::Store)?;
        }
        let ids: Vec<&str> = cases.iter().map(Case::case_id).collect();
        let grid = schedule(
            request.seed,
            &ids,
            &request.variants,
            request.repeats,
            &request.cache,
        );
        let total = grid.len();
        let job = NewJob {
            id: job_id.clone(),
            project: scope.project.clone(),
            principal: scope.principal.clone(),
            key,
            digest,
            suite_digest: request.suite_digest,
            mode: request.mode,
            seed: request.seed,
            repeats: request.repeats,
            cap: cap.map(Usd::nanos),
            price_revision: request.price_revision,
            cells: grid,
            controls,
        };
        match queue.insert(job).await? {
            Inserted::Created => {
                self.changed();
                Ok(self.created(job_id, total, request.mode))
            }
            // A concurrent submission of the same input won.
            Inserted::Existing(job_id) => Ok(self.created(job_id, total, request.mode)),
            Inserted::KeyReused => Err(JobError::KeyReused),
            Inserted::TooManyWaiting => Err(JobError::TooManyWaiting),
        }
    }

    fn created(&self, job_id: JobId, cells: usize, mode: JobMode) -> Created {
        Created {
            job_id,
            cells: u32::try_from(cells).unwrap_or(u32::MAX),
            mode,
            durable: self.parts.queue.is_durable(),
            outbound_calls: mode == JobMode::Paid,
        }
    }

    /// The model a variant's paid calls ask for.
    fn paid_model<'a>(&'a self, variant: &'a dyn Variant) -> Option<&'a str> {
        variant.paid_model().or(match variant.group() {
            Group::Compression => self.models.main.as_deref(),
            Group::ModelChange => self.models.cheap.as_deref(),
        })
    }

    fn check_paid(
        &self,
        request: &JobRequest,
        cap: Option<Usd>,
        cases: &[Case],
        variants: &[&Arc<dyn Variant>],
    ) -> Result<(), JobError> {
        if cap.is_none() {
            return invalid("cap", "required_for_paid");
        }
        let Some(revision) = &request.price_revision else {
            return invalid("price_revision", "required_for_paid");
        };
        if !self.parts.queue.is_durable() {
            return invalid("mode", "paid_needs_durable_storage");
        }
        let Some(paid) = &self.parts.paid else {
            return invalid("mode", self.no_paid);
        };
        if paid.policy.storage == Storage::None {
            return invalid("mode", "paid_needs_durable_storage");
        }
        if revision != paid.prices.version() {
            return invalid("price_revision", "not_the_current_sheet");
        }
        let now = self.parts.clock.now().map_err(|_| JobError::Store)?;
        for variant in variants {
            let Some(model) = self.paid_model(variant.as_ref()) else {
                return invalid("variants", "model_not_configured");
            };
            if !covered(paid, model, now.unix_ms) {
                return invalid("price_revision", "model_not_priced");
            }
            match self.unavailable(variant.as_ref()) {
                Some("helper_unpriced" | "renderer_unpriced") => {
                    return invalid("price_revision", "model_not_priced");
                }
                Some(reason) => return invalid("variants", reason),
                None => {}
            }
        }
        let mode = ReplayMode::PaidReadOnly {
            connection: paid.connection.clone(),
        };
        if cases.iter().any(|c| admit(c.spec(), &mode).is_err()) {
            return invalid("suite_digest", "case_not_allowed_for_connection");
        }
        Ok(())
    }

    /// What each cell that got as far as a request sent and saw, by ordinal.
    /// Set it against the cells with [`crate::variants::pairings`].
    pub async fn trials(&self, project: &ProjectId, job: JobId) -> Result<Vec<Trial>, JobError> {
        Ok(self.parts.queue.trials(project.clone(), job).await?)
    }

    pub async fn status(&self, project: &ProjectId, job: JobId) -> Result<JobStatus, JobError> {
        let record = self.parts.queue.job(project.clone(), job.clone()).await?;
        let cost = match (&self.parts.paid, record.mode) {
            // An offline job reserves nothing.
            (_, JobMode::Offline) => Cost::default(),
            (Some(paid), JobMode::Paid) => {
                let scope = LimitScope::Job(job);
                let balance = paid.ledger.balance(project.clone(), scope).await?;
                Cost {
                    settled: balance.paid,
                    held: balance.held,
                    unresolved: balance.unresolved,
                }
            }
            // Without the ledger the totals are unknown, not zero.
            (None, JobMode::Paid) => return Err(JobError::Store),
        };
        let judge = self.judge_cost(project, &record.job_id).await?;
        let controls = self
            .parts
            .queue
            .controls(project.clone(), record.job_id.clone());
        Ok(JobStatus {
            helper: controls.await?.helper,
            judge,
            job: record,
            cost,
            durable: self.parts.queue.is_durable(),
        })
    }

    /// Stops admission at once and cancels active calls. Repeating it changes
    /// nothing.
    pub async fn cancel(&self, project: &ProjectId, job: JobId) -> Result<JobStatus, JobError> {
        self.parts
            .queue
            .cancel(project.clone(), job.clone())
            .await?;
        for ((of, _), token) in lock(&self.active).iter() {
            if *of == job {
                token.cancel();
            }
        }
        self.changed();
        self.status(project, job).await
    }

    /// Up to `limit` events after `after`, and whether the stream is complete.
    pub async fn events(
        &self,
        project: &ProjectId,
        job: JobId,
        after: u64,
        limit: u32,
    ) -> Result<(Vec<JobEvent>, bool), JobError> {
        let events = self.parts.queue.events(project.clone(), job, after, limit);
        Ok(events.await?)
    }

    /// Changes after every stored event. Subscribe before reading events, and
    /// nothing is missed.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    fn changed(&self) {
        self.changes.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Recovers the sent cells of an earlier process and starts the workers.
    pub async fn start(self: &Arc<Self>) -> Result<(), StoreError> {
        self.parts.queue.recover().await?;
        let mut workers = lock(&self.workers);
        for _ in 0..WORKERS {
            let jobs = self.clone();
            workers.push(tokio::spawn(async move { jobs.work().await }));
        }
        Ok(())
    }

    /// Takes no more cells and cancels the active ones.
    pub fn halt(&self) {
        self.stop.cancel();
        self.changed();
    }

    pub fn is_halted(&self) -> bool {
        self.stop.is_cancelled()
    }

    /// [`Jobs::halt`], then waits for the workers and their ledger writes. Call
    /// it before the store closes.
    pub async fn stop(&self) {
        self.halt();
        let workers = std::mem::take(&mut *lock(&self.workers));
        for worker in workers {
            let _ = worker.await;
        }
        if let Some(paid) = &self.parts.paid {
            paid.coordinator.drain().await;
        }
    }

    async fn work(self: Arc<Self>) {
        let mut changes = self.subscribe();
        while !self.is_halted() {
            changes.borrow_and_update();
            let jobs = self.clone();
            // Its own task: a panicking variant costs one cell, not a worker.
            let worked = tokio::spawn(async move { jobs.work_one().await }).await;
            if matches!(worked, Ok(Ok(true))) {
                continue;
            }
            let until = self.parts.clock.now().map(|now| now.monotonic + IDLE);
            let idle = async {
                match until {
                    Ok(until) => drop(self.parts.clock.sleep_until(until).await),
                    Err(_) => std::future::pending().await,
                }
            };
            tokio::select! {
                () = self.stop.cancelled() => {}
                _ = changes.changed() => {}
                () = idle => {}
            }
        }
    }

    fn lease_ms(&self, mode: JobMode) -> u64 {
        match (&self.parts.paid, mode) {
            (Some(paid), JobMode::Paid) => paid.policy.deadline_ms.saturating_add(LEASE_MARGIN_MS),
            _ => OFFLINE_LEASE_MS,
        }
    }

    /// Claims the next cell of this installation. A claim that records no
    /// dispatch intent can be taken over once its lease runs out.
    pub async fn claim(&self) -> Result<Option<Claim>, StoreError> {
        self.claim_of(None).await
    }

    async fn claim_of(&self, only: Option<JobId>) -> Result<Option<Claim>, StoreError> {
        // Long enough for either mode; the dispatch intent renews it.
        let lease = self.lease_ms(JobMode::Paid);
        let project = self.parts.project.clone();
        let (claim, changed) = self.parts.queue.claim(project, only, lease).await?;
        if changed {
            self.changed();
        }
        Ok(claim)
    }

    /// Claims one cell and runs it. `false` if there was none.
    pub async fn work_one(&self) -> Result<bool, StoreError> {
        match self.claim().await? {
            Some(claim) => self.run(claim).await.map(|()| true),
            None => Ok(false),
        }
    }

    /// Runs one job's cells one at a time, in their stored order, for a
    /// process that starts no workers. No other job's cell is touched.
    pub async fn run_job(&self, job: JobId) -> Result<(), StoreError> {
        while !self.is_halted() {
            match self.claim_of(Some(job.clone())).await? {
                Some(claim) => self.run(claim).await?,
                None => break,
            }
        }
        Ok(())
    }

    /// Runs a claimed cell and records how it ended.
    pub async fn run(&self, claim: Claim) -> Result<(), StoreError> {
        let token = self.stop.child_token();
        let id = (claim.job.clone(), claim.ordinal);
        lock(&self.active).insert(id.clone(), token.clone());
        let _active = Active(self, id);
        let (end, judging) = match self.trial(&claim, &token).await {
            Ok(done) => done,
            Err(reason) => (CellEnd::Failed(reason), None),
        };
        // A stopping process gives back what it never sent.
        if self.is_halted()
            && matches!(end, CellEnd::Failed(_))
            && self
                .parts
                .queue
                .finish(claim.clone(), CellEnd::Released)
                .await?
        {
            self.changed();
            return Ok(());
        }
        self.parts.queue.finish(claim.clone(), end).await?;
        self.changed();
        // After the cell is recorded, so a slow judge loses no lease.
        if let Some(judging) = judging
            && let Some(suite) = self.suite(&claim.suite_digest).await
            && let Some(case) = suite.case(&claim.case_id)
        {
            self.judge(&claim, case, judging, &token).await;
            self.changed();
        }
        Ok(())
    }

    async fn trial(
        &self,
        claim: &Claim,
        token: &CancellationToken,
    ) -> Result<(CellEnd, Option<Judging>), &'static str> {
        if !self.parts.queue.authorized(claim).await {
            return Err("access_revoked");
        }
        let suite = self.suite(&claim.suite_digest).await;
        let suite = suite.ok_or("suite_unavailable")?;
        let case = suite.case(&claim.case_id).ok_or("case_unavailable")?;
        let variant = self.parts.variants.get(&claim.variant_id);
        let variant = variant
            .filter(|v| v.modes().contains(&claim.mode))
            .ok_or("variant_unavailable")?;
        if handoff::transfer(&claim.variant_id).is_some()
            && claim.receiver_contract != Some(handoff::contract())
        {
            return Err("receiver_changed");
        }
        let trial = TrialKey {
            suite_digest: claim.suite_digest.clone(),
            case_id: claim.case_id.clone(),
            repeat: claim.repeat,
            cache_stratum: claim.stratum,
            variant_id: claim.variant_id.clone(),
        };
        let (request, note, checked) = self.prepare(claim, variant.as_ref(), case).await?;
        let rubric = suite.rubric_version();
        let (end, judging) = match claim.mode {
            JobMode::Offline => {
                let variant = variant.as_ref();
                self.offline_trial(claim, variant, (case, rubric), &trial, (request, checked))
                    .await
            }
            JobMode::Paid => {
                let variant = variant.as_ref();
                let sent = (request, checked);
                self.paid_trial(claim, variant, (case, rubric), &trial, sent, token)
                    .await
            }
        }?;
        let end = match end {
            CellEnd::Completed(helped) => CellEnd::Completed(note.or(helped)),
            other => other,
        };
        Ok((end, judging))
    }

    /// Materializes a cell's request from the job's frozen controls, stores its
    /// record, and refuses one that changes more than its group may.
    async fn prepare(
        &self,
        claim: &Claim,
        variant: &dyn Variant,
        case: &Case,
    ) -> Result<(NativeEnvelope, Option<&'static str>, bool), &'static str> {
        let queue = &self.parts.queue;
        let project = self.parts.project.clone();
        let controls = queue.controls(project, claim.job.clone()).await;
        let controls = controls.map_err(|_| "controls_missing")?;
        let input = case.provider_input();
        let original = original_request(&input, &controls);
        let arm = variant.arm_for(&original, &controls, case);
        let Armed {
            sent,
            note,
            contract,
        } = arm.map_err(|error| reason(&error))?;
        let checked = contract.is_some();
        let differences = differences(&original, &sent);
        let native = NativeEnvelope::parse(Protocol::AnthropicMessages, sent)
            .map_err(|_| "request_unreadable")?;
        let price_revision = claim.price_revision.as_deref().unwrap_or_default();
        let digest = Fingerprint::of(&[
            b"zipthink.spec.1",
            case.digest().as_bytes(),
            price_revision.as_bytes(),
            &original,
        ]);
        let spec = TrialSpec {
            digest: digest
                .as_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
            case_digest: case.digest().to_owned(),
            cache_intent: claim.stratum,
            model: native.view().model.clone().unwrap_or_default(),
            effort: controls.effort,
            tools: tool_names(&input),
            max_output_tokens: controls.max_output_tokens,
            price_revision: claim.price_revision.clone(),
            helper: variant.encoder().and(controls.helper.clone()),
        };
        let group = variant.group();
        let allowed = group.allows(&differences);
        let stages = variant.stages(&original);
        queue
            .record_trial(
                claim.clone(),
                group,
                spec,
                differences,
                stages,
                (native.bytes().len(), contract),
            )
            .await
            .map_err(|_| "store_unavailable")?;
        if !allowed {
            return Err("controls_changed");
        }
        // The installation may have withdrawn a model since the job was made.
        if claim.mode == JobMode::Paid && variant.paid_model().is_none() {
            let authorized = self.paid_model(variant);
            if authorized.is_none() || native.view().model.as_deref() != authorized {
                return Err("model_not_authorized");
            }
        }
        Ok((native, note, checked))
    }

    async fn transfer(
        &self,
        claim: &Claim,
        mut chain: handoff::Chain,
        base: &NativeEnvelope,
        mut paid: Option<&mut PaidCell<'_>>,
    ) -> Result<CellEnd, &'static str> {
        let queue = &self.parts.queue;
        while chain.next() <= chain.summary.depth {
            let request = native(chain.request(base.bytes())?)?;
            let start = std::time::Instant::now();
            let reply = if let Some(cell) = paid.as_deref_mut() {
                cell.call(Kind::Main, &request)
                    .await
                    .map_err(|e| reason(&e))?;
                if !cell.budget.is_settled() {
                    return Err("cost_unknown");
                }
                if cell.seen.model.as_ref() != Some(&chain.summary.receiver_revision) {
                    return Err("receiver_changed");
                }
                if cell.seen.stop != Some("finished") {
                    return Err("invalid_receipt");
                }
                cell.answer
                    .take()
                    .as_deref()
                    .and_then(variant::text_of)
                    .ok_or("invalid_receipt")?
            } else {
                queue
                    .record_sent(claim.clone(), self.lease_ms(JobMode::Offline))
                    .await
                    .map_err(|_| "lease_lost")?;
                chain.scripted(&request)?
            };
            let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
            chain.receive(&reply, elapsed, request.bytes().len())?;
            queue
                .record_transfer(claim.clone(), &chain.summary)
                .await
                .map_err(|_| "store_unavailable")?;
            self.changed();
        }
        Ok(CellEnd::Completed(None))
    }

    async fn offline_trial(
        &self,
        claim: &Claim,
        variant: &dyn Variant,
        (case, rubric): (&Case, &str),
        trial: &TrialKey,
        (request, checked): (NativeEnvelope, bool),
    ) -> Result<(CellEnd, Option<Judging>), &'static str> {
        let script = variant.script(case).ok_or("variant_unavailable")?;
        let mut replay = ReplayContext::new(case, ReplayMode::Offline(script), Arc::new(NoEvents))
            .map_err(|_| "case_denied")?;
        if let Some(arm) = handoff::transfer(variant.id()) {
            let mut chain = handoff::Chain::new(arm, case, claim.ordinal)?;
            chain.summary.receiver_revision = format!(
                "script-v1/{}",
                request.view().model.as_deref().unwrap_or(NO_MODEL)
            );
            return self
                .transfer(claim, chain, &request, None)
                .await
                .map(|end| (end, None));
        }
        // The scripted helper stands in for one: no model, and nothing sent.
        let helped = variant.encoder().map(|_| scripted(variant, &request));
        let (request, note, differences, stages) = match helped {
            Some(Ok(helped)) => (
                helped.request,
                helped.note,
                Some(helped.differences),
                helped.stages,
            ),
            Some(Err(reason)) => (request, Some(reason), None, None),
            None => (request, None, None, None),
        };
        let bytes = request.bytes().len();
        replay.set_request(request);
        let lease = self.lease_ms(JobMode::Offline);
        match self.parts.queue.record_sent(claim.clone(), lease).await {
            Ok(()) => {}
            // Cancelled or taken over: send nothing.
            Err(StoreError::Conflict) => return Err("lease_lost"),
            Err(_) => return Err("store_unavailable"),
        }
        if differences.is_some() {
            let queue = &self.parts.queue;
            let recorded =
                queue.record_helped(claim.clone(), differences, None, stages, Some(bytes));
            recorded.await.map_err(|_| "store_unavailable")?;
        }
        self.changed();
        let run = variant.run_offline(trial, &mut replay).await;
        run.map_err(|error| reason(&error))?;
        let answer = replay.take_answer();
        let mut note = match &answer {
            Some(body) if checked => variant.verdict(case, body.bytes())?,
            _ => note,
        };
        let rendered = match &answer {
            Some(body) if checked => variant.rendered(case, body.bytes()),
            _ => None,
        };
        let record = match &answer {
            Some(body) if checked => variant.record(case, body.bytes()),
            _ => None,
        };
        let mut answer = match record {
            Some(record) => Some(Answer::text(record)),
            None => answer.and_then(|body| Answer::from_message(body.bytes())),
        };
        let mut undeliverable = false;
        if let Some(decision) = rendered {
            let mut rendering = Rendering::of(&decision, variant.renders());
            let mut expansion = None;
            if variant.renders() {
                // The stand-in for a renderer: no model, and nothing sent.
                let request = ExpansionRequest::new(&decision, &Allowlist::all());
                expansion = request.ok().and_then(|r| expand::scripted(&r).ok());
                if let Some(expansion) = &expansion {
                    rendering.state = RenderState::Scripted;
                    rendering.expansion = Some(expansion.digest());
                }
            }
            let found = expand::verified(&decision, expansion.as_ref(), &mut rendering);
            self.record_rendering(claim, rendering).await?;
            let (text, check) = found.ok_or(expand::UNDELIVERABLE)?;
            note = check.note.or(note);
            undeliverable = text.is_none();
            answer = text.map(Answer::text);
        }
        let judging = match answer {
            // No offline runner makes a helper call.
            Some(answer) => {
                self.record_score(claim, case, rubric, answer, 0, None)
                    .await
            }
            None => None,
        };
        if undeliverable {
            return Err(expand::UNDELIVERABLE);
        }
        Ok((CellEnd::Completed(note), judging))
    }

    async fn paid_trial(
        &self,
        claim: &Claim,
        variant: &dyn Variant,
        (case, rubric): (&Case, &str),
        trial: &TrialKey,
        (request, checked): (NativeEnvelope, bool),
        token: &CancellationToken,
    ) -> Result<(CellEnd, Option<Judging>), &'static str> {
        let paid = self.parts.paid.as_ref().ok_or(self.no_paid)?;
        if claim.price_revision.as_deref() != Some(paid.prices.version()) {
            return Err("price_revision_changed");
        }
        let mode = ReplayMode::PaidReadOnly {
            connection: paid.connection.clone(),
        };
        admit(case.spec(), &mode).map_err(|_| "case_denied")?;
        let label = format!("{}/{}", claim.job.as_str(), claim.ordinal);
        let spec = self.admit_run(paid.runs.as_ref(), claim, &label).await;
        let (spec, admitted) = spec.map_err(|e| reason(&e))?;
        let run_id = spec.run.clone();
        let budget = paid
            .coordinator
            .budget(spec, paid.policy.clone(), token)
            .map_err(|e| reason(&e))?
            .with_request(admitted);
        let lease = self.lease_ms(JobMode::Paid);
        budget.gate_dispatch(self.parts.queue.dispatch_gate(claim.clone(), lease));
        let mut cell = PaidCell {
            deps: paid,
            clock: self.parts.clock.as_ref(),
            case,
            budget: budget.clone(),
            request,
            seen: Seen::default(),
            answer: None,
            helpers: 0,
        };
        if let Some(arm) = handoff::transfer(variant.id()) {
            if self.unavailable(variant).is_some() {
                return Err("mock_required");
            }
            let mut chain = handoff::Chain::new(arm, case, claim.ordinal)?;
            let request = cell.request.clone();
            chain.summary.receiver_revision =
                request.view().model.clone().ok_or("model_not_configured")?;
            let end = self.transfer(claim, chain, &request, Some(&mut cell)).await;
            self.parts
                .queue
                .observe(claim.clone(), cell.seen)
                .await
                .map_err(|_| "store_unavailable")?;
            if !budget.unresolved().is_empty() {
                return Ok((CellEnd::Unresolved("cost_unknown"), None));
            }
            return end.map(|end| (end, None));
        }
        // Whatever stops the helper, the main call sends the original.
        let note = match variant.encoder() {
            Some(_) => self
                .helped(claim, variant, &mut cell)
                .await
                .unwrap_or_else(Some),
            None => None,
        };
        let run = variant.run_paid(trial, &mut cell).await;
        let answer = cell.answer.take();
        let verdict = match &answer {
            Some(body) if checked => variant.verdict(case, body),
            _ => Ok(None),
        };
        // An answer that is not what was asked for is not scored.
        let answer = answer.filter(|_| verdict.is_ok());
        let rendered = match &answer {
            Some(body) if checked => variant.rendered(case, body),
            _ => None,
        };
        let record = match &answer {
            Some(body) if checked => variant.record(case, body),
            _ => None,
        };
        let mut answer = match record {
            Some(record) => Some(Answer::text(record)),
            None => answer.as_deref().and_then(Answer::from_message),
        };
        let mut explained = None;
        let mut undeliverable = false;
        if let Some(decision) = rendered {
            let mut rendering = Rendering::of(&decision, variant.renders());
            let mut expansion = None;
            // Never after a send whose own result or cost is unknown.
            if variant.renders() && run.is_ok() && budget.unresolved().is_empty() {
                let done = self.expand(claim, &mut cell, &decision, &mut rendering);
                match done.await {
                    Ok(made) => expansion = Some(made),
                    Err(reason) => explained = Some(reason),
                }
            }
            // The expansion's text is dropped here, whether it is used or not.
            let found = expand::verified(&decision, expansion.as_ref(), &mut rendering);
            self.record_rendering(claim, rendering).await?;
            match found {
                Some((text, check)) => {
                    explained = explained.or(check.note);
                    undeliverable = text.is_none();
                    answer = text.map(Answer::text);
                }
                None => {
                    undeliverable = true;
                    answer = None;
                }
            }
        }
        let judging = match answer {
            Some(answer) => {
                let run = Some(run_id);
                self.record_score(claim, case, rubric, answer, cell.helpers, run)
                    .await
            }
            None => None,
        };
        let observed = self.parts.queue.observe(claim.clone(), cell.seen).await;
        // Whatever the variant reports, an unsettled send is unresolved.
        if !budget.unresolved().is_empty() {
            return Ok((CellEnd::Unresolved("cost_unknown"), judging));
        }
        run.map_err(|error| reason(&error))?;
        observed.map_err(|_| "store_unavailable")?;
        let verdict = verdict?;
        if undeliverable {
            return Err(expand::UNDELIVERABLE);
        }
        let note = note.or(explained).or(verdict);
        Ok((CellEnd::Completed(note), judging))
    }

    /// The helper step of a cell: at most one call, decided before any send,
    /// paid from the job's cap and only once the main call's cost is held. On
    /// success the cell's request is the verified brief, with the reason if
    /// parts of it were restored.
    async fn helped(
        &self,
        claim: &Claim,
        variant: &dyn Variant,
        cell: &mut PaidCell<'_>,
    ) -> Result<Option<&'static str>, &'static str> {
        let paid = cell.deps;
        let project = self.parts.project.clone();
        let controls = self.parts.queue.controls(project, claim.job.clone()).await;
        let controls = controls.map_err(|_| "store_unavailable")?;
        let frozen = controls.helper.ok_or("helper_not_configured")?;
        if variant.encoder() != Some(frozen.encoder.as_str()) {
            return Err("encoder_changed");
        }
        // The installation may have withdrawn or replaced it since.
        let model = helper_model(paid)?;
        if frozen.model.as_deref() != Some(model) {
            return Err("helper_not_configured");
        }
        let allowed = &cell.case.spec().allowed_connections;
        let route = HelperRoute {
            connection: &paid.connection,
            destinations: paid
                .policy
                .allowed_connections
                .iter()
                .filter(|c| allowed.iter().any(|a| a == c.as_str()))
                .cloned()
                .collect(),
        };
        let original = cell.request.bytes().to_vec();
        let plan = match variant.helper(&original, &route) {
            Ok(plan) => plan,
            Err(reason) => {
                if let Some(accepted) = variant.unasked(&original, &route) {
                    self.apply(claim, variant, cell, &original, accepted)
                        .await?;
                }
                return Err(reason);
            }
        };
        let body = serde_json::json!({
            "model": model,
            "max_tokens": plan.max_tokens,
            "stream": false,
            "system": plan.system,
            "messages": [{"role": "user", "content": plan.user}],
        });
        let native = native(body.to_string().into_bytes())?;
        if cell.bound(&native).is_err() {
            return Err("helper_unpriced");
        }
        let main = cell.bound(&cell.request);
        if main.is_err() {
            return Err("main_not_reserved");
        }
        let coordinator = &paid.coordinator;
        let held = coordinator.hold_main(&cell.budget, &main).await;
        held.map_err(|_| "main_not_reserved")?;

        let (reply, snapshot) = cell.ask(&native).await?;
        let queue = &self.parts.queue;
        let stored = queue.record_helped(claim.clone(), None, snapshot, None, None);
        stored.await.map_err(|_| "store_unavailable")?;
        let accepted = (plan.accept)(&reply)?;
        self.apply(claim, variant, cell, &original, accepted).await
    }

    /// The one renderer call of a cell, after its main answer: at most one,
    /// to the paid connection, with only the fields it may be sent. The reply
    /// is stored only as a digest; an error says why there is no expansion.
    async fn expand(
        &self,
        claim: &Claim,
        cell: &mut PaidCell<'_>,
        decision: &ValidatedDecision,
        rendering: &mut Rendering,
    ) -> Result<ProvisionalExpansion, &'static str> {
        let paid = cell.deps;
        let project = self.parts.project.clone();
        let controls = self.parts.queue.controls(project, claim.job.clone()).await;
        let controls = controls.map_err(|_| "store_unavailable")?;
        // The installation may have withdrawn or replaced it since.
        let model = renderer_model(paid)?;
        if controls.renderer.as_deref() != Some(model) {
            return Err("renderer_not_configured");
        }
        let allowed = match paid.transport.destination().renderer_fields() {
            Some(fields) => Allowlist::only(fields.iter().map(Alias::as_str)),
            None => Allowlist::all(),
        };
        let request = ExpansionRequest::new(decision, &allowed).map_err(|_| {
            rendering.state = RenderState::Blocked;
            "renderer_fields_denied"
        })?;
        let native = native(renderer_body(model, &request))?;
        if cell.bound(&native).is_err() {
            return Err("renderer_unpriced");
        }

        let reply = cell.helper_reply(Kind::Renderer, &native).await;
        let reply = reply.map_err(|none| {
            let (state, reason) = match none {
                NoReply::NotSent => (RenderState::NotSent, "renderer_not_sent"),
                NoReply::TimedOut => (RenderState::TimedOut, "renderer_timeout"),
                NoReply::Failed => (RenderState::Failed, "renderer_failed"),
            };
            rendering.state = state;
            reason
        })?;
        rendering.state = RenderState::Failed;
        if let Some(usage) = reply.answer.usage.as_deref() {
            let measured = Measurement::anthropic_messages(usage);
            let count = |measure| match measure {
                Measure::Measured(tokens) => Some(tokens),
                _ => None,
            };
            rendering.input_tokens = count(measured.usage().input_tokens);
            rendering.output_tokens = count(measured.usage().output_tokens);
        }
        let queue = &self.parts.queue;
        let stored = queue.record_helped(claim.clone(), None, reply.model(), None, None);
        stored.await.map_err(|_| "store_unavailable")?;
        if !reply.ok() {
            return Err("renderer_failed");
        }
        match request.parse(&reply.body) {
            Ok(expansion) => {
                rendering.state = RenderState::Succeeded;
                rendering.expansion = Some(expansion.digest());
                Ok(expansion)
            }
            Err(rejected) => {
                rendering.state = RenderState::Rejected;
                rendering.rejection = Some(rejected);
                Err("renderer_rejected")
            }
        }
    }

    async fn record_rendering(
        &self,
        claim: &Claim,
        rendering: Rendering,
    ) -> Result<(), &'static str> {
        let stored = self.parts.queue.record_rendering(claim.clone(), rendering);
        stored.await.map_err(|_| "store_unavailable")
    }

    /// Makes a verified body the cell's request and records what it changed.
    async fn apply(
        &self,
        claim: &Claim,
        variant: &dyn Variant,
        cell: &mut PaidCell<'_>,
        original: &[u8],
        (verified, note, stages): Accepted,
    ) -> Result<Option<&'static str>, &'static str> {
        let sent = verified.body().to_vec();
        let differences = differences(original, &sent);
        if !variant.group().allows(&differences) {
            return Err("invariant_failed");
        }
        let bytes = Some(sent.len());
        let sent = self::native(sent)?;
        let queue = &self.parts.queue;
        let stored = queue.record_helped(claim.clone(), Some(differences), None, stages, bytes);
        stored.await.map_err(|_| "store_unavailable")?;
        cell.request = sent;
        Ok(note)
    }

    /// A run of the job's submitter, for a cell's attempts or captured answer.
    async fn admit_run(
        &self,
        runs: &dyn RunStore,
        claim: &Claim,
        label: &str,
    ) -> Result<(RunSpec, RunRequest), RunError> {
        let trace = TraceId::generate().map_err(|_| {
            let trace = TraceId::new("trc_00000000000000000000000000000000");
            RunError::new(ErrorCode::Internal, trace.expect("a valid ID"))
        })?;
        let internal = || RunError::new(ErrorCode::Internal, trace.clone());
        let scope = Scope {
            principal: claim.principal.clone(),
            project: self.parts.project.clone(),
            operations: [Operation::Run].into(),
        };
        let native = NativeEnvelope::opaque(Protocol::AnthropicMessages, &b"{}"[..]);
        let run = RunRequest::new(trace.clone(), scope, RunHeader::default(), native)?;
        let endpoint = EndpointId::new("v1.compare").map_err(|_| internal())?;
        let fingerprint = Fingerprint::of(&[label.as_bytes()]);
        runs.admit(Admission::new(&run, endpoint, None, fingerprint))
            .await
            .map_err(|error| error.into_run_error(trace.clone()))?;
        let spec = RunSpec {
            project: self.parts.project.clone(),
            run: run.run_id().clone(),
            job: Some(claim.job.clone()),
            trace,
        };
        Ok((spec, run))
    }
}

/// The policy's helper model, if it may be asked at the paid connection.
fn helper_model(paid: &PaidDeps) -> Result<&str, &'static str> {
    extra_model(paid, &paid.policy.compressor_model, "helper_not_configured")
}

/// The policy's renderer model, on the same terms.
fn renderer_model(paid: &PaidDeps) -> Result<&str, &'static str> {
    extra_model(paid, &paid.policy.renderer_model, "renderer_not_configured")
}

fn extra_model<'a>(
    paid: &PaidDeps,
    model: &'a Alias,
    missing: &'static str,
) -> Result<&'a str, &'static str> {
    let ask = Ask {
        protocol: Protocol::AnthropicMessages,
        model: Some(model.as_str()),
        data_class: DEFAULT_DATA_CLASS,
        origin: None,
    };
    if !model.is_model()
        || paid
            .transport
            .destination()
            .permit(ask, &paid.policy)
            .is_err()
    {
        return Err(missing);
    }
    // The coordinator gives an observing policy no extra call at all.
    if paid.policy.mode == Mode::Observe {
        return Err("policy_observes");
    }
    if paid.policy.max_extra_calls == 0 {
        return Err("no_extra_calls");
    }
    Ok(model.as_str())
}

fn native(body: Vec<u8>) -> Result<NativeEnvelope, &'static str> {
    NativeEnvelope::parse(Protocol::AnthropicMessages, body).map_err(|_| "request_unreadable")
}

/// An offline arm's request and what it changed.
struct Scripted {
    request: NativeEnvelope,
    note: Option<&'static str>,
    differences: Vec<String>,
    stages: Option<InputStages>,
}

fn scripted(variant: &dyn Variant, request: &NativeEnvelope) -> Result<Scripted, &'static str> {
    let connection = Alias::new("scripted").ok_or("unsupported_request")?;
    let route = HelperRoute {
        connection: &connection,
        destinations: [connection.clone()].into(),
    };
    let (verified, note, stages) = match variant.helper(request.bytes(), &route) {
        Ok(plan) => (plan.accept)(&plan.scripted)?,
        Err(reason) => {
            let (verified, _, stages) = variant.unasked(request.bytes(), &route).ok_or(reason)?;
            (verified, Some(reason), stages)
        }
    };
    let sent = verified.body().to_vec();
    let differences = differences(request.bytes(), &sent);
    if !variant.group().allows(&differences) {
        return Err("invariant_failed");
    }
    Ok(Scripted {
        request: native(sent)?,
        note,
        differences,
        stages,
    })
}

/// Whether the sheet prices `model` at this time.
fn covered(paid: &PaidDeps, model: &str, at_unix_ms: u64) -> bool {
    let one = Limits {
        max_input_tokens: 1,
        max_output_tokens: 1,
        tools: &[],
    };
    let asked = (model, "standard", None);
    variant::dearest(
        &paid.prices,
        &paid.price_connection,
        asked,
        &one,
        at_unix_ms,
    )
    .is_ok()
}

/// The public code of an error, such as `budget_exceeded`.
fn reason(error: &RunError) -> &'static str {
    match error.safe().code {
        ErrorCode::BudgetExceeded => "budget_exceeded",
        ErrorCode::Cancelled => "cancelled",
        ErrorCode::Deadline => "deadline",
        ErrorCode::Denied => "denied",
        ErrorCode::Unsupported => "unsupported",
        ErrorCode::StoreUnavailable => "store_unavailable",
        _ => "provider_failed",
    }
}
