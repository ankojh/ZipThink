//! The job tables. Every state change and its event are one transaction.
//!
//! Stored jobs live in the installation's database, so a dispatch intent, the
//! attempt link and the lease check commit with the ledger's mark. With nothing
//! stored, the same tables live in a private in-memory database.

use std::sync::Arc;

use sqlx::{Connection as _, Row as _, SqliteConnection, sqlite::SqliteRow};
use tokio::sync::Mutex;
use zipthink_accounting::DispatchGate;
use zipthink_core::{
    AttemptId, BoxFuture, Clock, JobId, PrincipalId, ProjectId, StoreError, TraceId,
};
use zipthink_decision::Binding;
use zipthink_store::{SqliteStore, store_error};

use super::{
    CellState, JobCell, JobEvent, JobMode, JobRecord, JobState, MAX_WAITING_JOBS, Stratum,
    variant::Seen,
};
use crate::{
    schedule::{ORDER_VERSION, Slot},
    variants::{
        BREVITY_VERSION, CacheSeen, Controls, Effort, Group, HelperSpec, Trial, TrialSpec,
        expand::Rendering, handoff, input::InputStages,
    },
};

const SCHEMA: [&str; 9] = [
    // A job's record names the traces of its attempts, so their tables must
    // exist, though nothing fills them here.
    include_str!("../../../../migrations/0001_core.sql"),
    include_str!("../../../../migrations/0006_jobs.sql"),
    include_str!("../../../../migrations/0007_job_trials.sql"),
    include_str!("../../../../migrations/0008_scores.sql"),
    include_str!("../../../../migrations/0010_job_helpers.sql"),
    include_str!("../../../../migrations/0011_job_input_stages.sql"),
    include_str!("../../../../migrations/0012_job_trial_contract.sql"),
    include_str!("../../../../migrations/0013_job_renderings.sql"),
    include_str!("../../../../migrations/0018_job_transfers.sql"),
];

type Write<'c, T> = BoxFuture<'c, Result<T, StoreError>>;

#[derive(Clone)]
enum Db {
    Durable(Arc<SqliteStore>),
    Memory(Arc<Mutex<SqliteConnection>>),
}

/// The persisted queue of jobs, their cells and their events.
#[derive(Clone)]
pub struct JobQueue {
    db: Db,
    clock: Arc<dyn Clock>,
}

/// A validated job that is not stored yet.
pub(super) struct NewJob {
    pub id: JobId,
    pub project: ProjectId,
    pub principal: PrincipalId,
    pub key: [u8; 32],
    pub digest: [u8; 32],
    pub suite_digest: String,
    pub mode: JobMode,
    pub seed: u64,
    pub repeats: u32,
    pub cap: Option<u64>,
    pub price_revision: Option<String>,
    /// Case, variant, repeat and cache stratum, in running order.
    pub cells: Vec<Slot>,
    pub controls: Controls,
}

pub(super) enum Inserted {
    Created,
    Existing(JobId),
    KeyReused,
    TooManyWaiting,
}

/// One cell held by one worker. A later claim of it has a higher generation,
/// and then this one can change nothing.
#[derive(Debug, Clone)]
pub struct Claim {
    pub job: JobId,
    pub ordinal: u32,
    pub generation: i64,
    pub receiver_contract: Option<Vec<u8>>,
    pub principal: PrincipalId,
    pub suite_digest: String,
    pub mode: JobMode,
    pub price_revision: Option<String>,
    pub case_id: String,
    pub variant_id: String,
    pub repeat: u32,
    pub stratum: Stratum,
}

/// How a worker's turn with a cell ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CellEnd {
    /// With why its arm sent the original, if it did so on purpose.
    Completed(Option<&'static str>),
    Failed(&'static str),
    /// It was sent and its result or cost is unknown.
    Unresolved(&'static str),
    /// Gives an unsent cell back.
    Released,
}

impl JobQueue {
    /// Jobs in the installation's database. They survive a restart.
    pub fn durable(store: Arc<SqliteStore>, clock: Arc<dyn Clock>) -> Self {
        Self {
            db: Db::Durable(store),
            clock,
        }
    }

    /// Jobs in memory only, for an installation that stores nothing.
    pub async fn memory(clock: Arc<dyn Clock>) -> Result<Self, StoreError> {
        let mut connection = SqliteConnection::connect("sqlite::memory:")
            .await
            .map_err(store_error)?;
        for schema in SCHEMA {
            sqlx::raw_sql(schema)
                .execute(&mut connection)
                .await
                .map_err(store_error)?;
        }
        Ok(Self {
            db: Db::Memory(Arc::new(Mutex::new(connection))),
            clock,
        })
    }

    pub fn is_durable(&self) -> bool {
        matches!(self.db, Db::Durable(_))
    }

    fn now(&self) -> Result<i64, StoreError> {
        now(self.clock.as_ref())
    }

    /// One transaction that runs to its end even if the caller goes away.
    pub(super) async fn write<T, F>(&self, work: F) -> Result<T, StoreError>
    where
        F: for<'c> FnOnce(&'c mut SqliteConnection) -> Write<'c, T> + Send + 'static,
        T: Send + 'static,
    {
        match &self.db {
            Db::Durable(store) => store.write(work).await,
            Db::Memory(connection) => {
                let connection = connection.clone();
                tokio::spawn(async move { transaction(&mut *connection.lock().await, work).await })
                    .await
                    .map_err(|_| StoreError::Unavailable)?
            }
        }
    }

    /// Reads of one moment.
    pub(super) async fn read<T, F>(&self, work: F) -> Result<T, StoreError>
    where
        F: for<'c> FnOnce(&'c mut SqliteConnection) -> Write<'c, T> + Send + 'static,
        T: Send + 'static,
    {
        match &self.db {
            Db::Durable(store) => {
                let mut connection = store.reader().acquire().await.map_err(store_error)?;
                transaction(&mut connection, work).await
            }
            Db::Memory(_) => self.write(work).await,
        }
    }

    /// The job of a submission key and the digest of its input.
    pub(super) async fn submission(
        &self,
        project: ProjectId,
        key: [u8; 32],
    ) -> Result<Option<(JobId, Vec<u8>)>, StoreError> {
        self.read(move |c| Box::pin(async move { submission(c, &project, &key).await }))
            .await
    }

    pub(super) async fn insert(&self, job: NewJob) -> Result<Inserted, StoreError> {
        let at = self.now()?;
        self.write(move |c| Box::pin(insert(c, job, at))).await
    }

    /// What the job holds still.
    pub(super) async fn controls(
        &self,
        project: ProjectId,
        job: JobId,
    ) -> Result<Controls, StoreError> {
        self.read(move |c| Box::pin(controls(c, project, job)))
            .await
    }

    /// Stores what a claimed cell is about to send. A claim that was taken
    /// over writes nothing.
    pub(super) async fn record_trial(
        &self,
        claim: Claim,
        group: Group,
        spec: TrialSpec,
        differences: Vec<String>,
        input: Option<InputStages>,
        request: (usize, Option<Binding>),
    ) -> Result<(), StoreError> {
        self.write(move |c| {
            Box::pin(record_trial(
                c,
                claim,
                group,
                spec,
                differences,
                input,
                request,
            ))
        })
        .await
    }

    pub(super) async fn record_helped(
        &self,
        claim: Claim,
        differences: Option<Vec<String>>,
        snapshot: Option<String>,
        input: Option<InputStages>,
        bytes: Option<usize>,
    ) -> Result<(), StoreError> {
        self.write(move |c| Box::pin(record_helped(c, claim, differences, snapshot, input, bytes)))
            .await
    }

    /// Stores how a claimed cell's final text was made.
    pub(super) async fn record_rendering(
        &self,
        claim: Claim,
        rendering: Rendering,
    ) -> Result<(), StoreError> {
        self.write(move |c| Box::pin(record_rendering(c, claim, rendering)))
            .await
    }

    pub(super) async fn record_transfer(
        &self,
        claim: Claim,
        summary: &crate::variants::handoff::Summary,
    ) -> Result<(), StoreError> {
        let data = serde_json::to_string(summary).map_err(|_| StoreError::Unavailable)?;
        self.write(move |c| {
            Box::pin(async move {
                let update = sqlx::query(
                    "UPDATE job_trials SET transfer = ?4 WHERE job_id = ?1 AND ordinal = ?2 \
                     AND EXISTS (SELECT 1 FROM job_cells WHERE job_id = ?1 AND ordinal = ?2 \
                     AND generation = ?3 AND state = 'sent')",
                )
                .bind(claim.job.as_str())
                .bind(claim.ordinal)
                .bind(claim.generation)
                .bind(data)
                .execute(c)
                .await
                .map_err(store_error)?;
                if update.rows_affected() != 1 {
                    return Err(StoreError::Conflict);
                }
                Ok(())
            })
        })
        .await
    }

    /// Stores what the response of a claimed cell reported.
    pub(super) async fn observe(&self, claim: Claim, seen: Seen) -> Result<(), StoreError> {
        self.write(move |c| Box::pin(observe(c, claim, seen))).await
    }

    /// The trial records of a job's cells, by ordinal.
    pub(super) async fn trials(
        &self,
        project: ProjectId,
        job: JobId,
    ) -> Result<Vec<Trial>, StoreError> {
        self.read(move |c| Box::pin(trials(c, project, job))).await
    }

    /// Takes the next queued cell of the oldest open job, or a cell whose lease
    /// ran out before a dispatch intent was recorded. A sent cell whose lease
    /// ran out becomes unresolved and is never claimed again.
    pub(super) async fn claim(
        &self,
        project: ProjectId,
        only: Option<JobId>,
        lease_ms: u64,
    ) -> Result<(Option<Claim>, bool), StoreError> {
        let at = self.now()?;
        self.write(move |c| Box::pin(claim(c, project, only, at, lease_ms)))
            .await
    }

    pub(super) async fn authorized(&self, claim: &Claim) -> bool {
        if !claim.principal.as_str().starts_with("remote_") {
            return true;
        }
        let claim = claim.clone();
        self.read(move |c| Box::pin(async move { authorize_job(c, &claim).await }))
            .await
            .is_ok()
    }

    pub(super) fn judge_gate(&self, claim: Claim) -> DispatchGate {
        gate(move |c, _| {
            let claim = claim.clone();
            Box::pin(async move { authorize_job(c, &claim).await })
        })
    }

    /// Records the dispatch intent of a call that the ledger does not see.
    /// `Conflict` if the lease is no longer this one: then send nothing.
    pub(super) async fn record_sent(&self, claim: Claim, lease_ms: u64) -> Result<(), StoreError> {
        let at = self.now()?;
        self.write(move |c| Box::pin(async move { mark_sent(c, &claim, None, at, lease_ms).await }))
            .await
    }

    /// The same check and record, for the ledger to run with its own mark.
    pub(super) fn dispatch_gate(&self, claim: Claim, lease_ms: u64) -> DispatchGate {
        let clock = self.clock.clone();
        gate(move |c, attempt| {
            let (claim, clock) = (claim.clone(), clock.clone());
            Box::pin(async move {
                let at = now(clock.as_ref())?;
                mark_sent(c, &claim, Some(attempt), at, lease_ms).await
            })
        })
    }

    /// Ends a claim. A claim that lost its lease, or whose cell was cancelled
    /// before anything was sent, changes nothing.
    pub(super) async fn finish(&self, claim: Claim, end: CellEnd) -> Result<bool, StoreError> {
        let at = self.now()?;
        self.write(move |c| Box::pin(finish(c, claim, end, at)))
            .await
    }

    /// Stops admission: every cell without a dispatch intent is cancelled.
    pub(super) async fn cancel(&self, project: ProjectId, job: JobId) -> Result<(), StoreError> {
        let at = self.now()?;
        self.write(move |c| Box::pin(cancel(c, project, job, at)))
            .await
    }

    /// Call once before the workers of a new process start: a sent cell of an
    /// earlier process has no worker left, so it becomes unresolved.
    pub(super) async fn recover(&self) -> Result<(), StoreError> {
        let at = self.now()?;
        self.write(move |c| Box::pin(unresolve(c, i64::MAX, at)))
            .await
    }

    /// Another project's job is `NotFound`, like a missing one.
    pub(super) async fn job(
        &self,
        project: ProjectId,
        job: JobId,
    ) -> Result<JobRecord, StoreError> {
        self.read(move |c| Box::pin(record(c, project, job))).await
    }

    /// Up to `limit` events after `after`, in order, and whether the job had
    /// ended and no later event exists.
    pub(super) async fn events(
        &self,
        project: ProjectId,
        job: JobId,
        after: u64,
        limit: u32,
    ) -> Result<(Vec<JobEvent>, bool), StoreError> {
        self.read(move |c| Box::pin(events(c, project, job, after, limit)))
            .await
    }
}

/// Coerces a closure to the gate's signature.
fn gate<F>(work: F) -> DispatchGate
where
    F: for<'c> Fn(&'c mut SqliteConnection, AttemptId) -> Write<'c, ()> + Send + Sync + 'static,
{
    Arc::new(work)
}

fn now(clock: &dyn Clock) -> Result<i64, StoreError> {
    let at = clock.now().map_err(|_| StoreError::Unavailable)?;
    i64::try_from(at.unix_ms).map_err(|_| StoreError::Unavailable)
}

fn later(at: i64, ms: u64) -> i64 {
    at.saturating_add(i64::try_from(ms).unwrap_or(i64::MAX))
}

async fn transaction<T, F>(connection: &mut SqliteConnection, work: F) -> Result<T, StoreError>
where
    F: for<'c> FnOnce(&'c mut SqliteConnection) -> Write<'c, T>,
{
    let mut transaction = connection.begin().await.map_err(store_error)?;
    let value = work(&mut transaction).await?;
    transaction.commit().await.map_err(store_error)?;
    Ok(value)
}

async fn event(
    c: &mut SqliteConnection,
    job: &str,
    kind: &str,
    cell: Option<u32>,
    at: i64,
) -> Result<(), StoreError> {
    let seq: i64 = sqlx::query_scalar(
        "UPDATE jobs SET last_seq = last_seq + 1 WHERE id = ?1 RETURNING last_seq",
    )
    .bind(job)
    .fetch_one(&mut *c)
    .await
    .map_err(store_error)?;
    sqlx::query(
        "INSERT INTO job_events (job_id, seq, kind, cell, at_unix_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
    )
    .bind(job)
    .bind(seq)
    .bind(kind)
    .bind(cell)
    .bind(at)
    .execute(c)
    .await
    .map_err(store_error)?;
    Ok(())
}

/// Ends a job once every cell is terminal or unresolved.
async fn close(c: &mut SqliteConnection, job: &str, at: i64) -> Result<(), StoreError> {
    let ended: Option<String> = sqlx::query_scalar(
        "UPDATE jobs SET state = IIF(state = 'cancelling', 'cancelled', 'completed') \
         WHERE id = ?1 AND state IN ('queued', 'running', 'cancelling') AND NOT EXISTS \
         (SELECT 1 FROM job_cells WHERE job_id = ?1 AND state IN ('queued', 'leased', 'sent')) \
         RETURNING state",
    )
    .bind(job)
    .fetch_optional(&mut *c)
    .await
    .map_err(store_error)?;
    match ended {
        Some(state) => event(c, job, &format!("job_{state}"), None, at).await,
        None => Ok(()),
    }
}

/// Makes every sent cell whose lease ran out before `before` unresolved.
async fn unresolve(c: &mut SqliteConnection, before: i64, at: i64) -> Result<(), StoreError> {
    let rows = sqlx::query(
        "UPDATE job_cells SET state = 'unresolved', reason = 'worker_lost', \
         lease_expires_unix_ms = NULL \
         WHERE state = 'sent' AND lease_expires_unix_ms < ?1 RETURNING job_id, ordinal",
    )
    .bind(before)
    .fetch_all(&mut *c)
    .await
    .map_err(store_error)?;
    for row in rows {
        let job: String = get(&row, "job_id")?;
        event(
            c,
            &job,
            "cell_unresolved",
            Some(small(&row, "ordinal")?),
            at,
        )
        .await?;
        close(c, &job, at).await?;
    }
    Ok(())
}

async fn submission(
    c: &mut SqliteConnection,
    project: &ProjectId,
    key: &[u8; 32],
) -> Result<Option<(JobId, Vec<u8>)>, StoreError> {
    let row = sqlx::query(
        "SELECT id, input_digest FROM jobs WHERE project_id = ?1 AND submission_key = ?2",
    )
    .bind(project.as_str())
    .bind(&key[..])
    .fetch_optional(c)
    .await
    .map_err(store_error)?;
    row.map(|row| {
        let id = JobId::new(get::<String>(&row, "id")?).map_err(|_| StoreError::Unavailable)?;
        Ok((id, get(&row, "input_digest")?))
    })
    .transpose()
}

async fn insert(c: &mut SqliteConnection, job: NewJob, at: i64) -> Result<Inserted, StoreError> {
    if let Some((id, digest)) = submission(c, &job.project, &job.key).await? {
        return Ok(if digest == job.digest {
            Inserted::Existing(id)
        } else {
            Inserted::KeyReused
        });
    }
    let waiting: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM jobs WHERE project_id = ?1 \
         AND state IN ('queued', 'running', 'cancelling')",
    )
    .bind(job.project.as_str())
    .fetch_one(&mut *c)
    .await
    .map_err(store_error)?;
    if waiting >= MAX_WAITING_JOBS {
        return Ok(Inserted::TooManyWaiting);
    }
    let cap = job.cap.map(i64::try_from).transpose();
    sqlx::query(
        "INSERT INTO jobs (id, project_id, principal_id, submission_key, input_digest, \
         suite_digest, mode, seed, repeats, cap, price_revision, state, created_at_unix_ms, receiver_contract) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'queued', ?12, ?13)",
    )
    .bind(job.id.as_str())
    .bind(job.project.as_str())
    .bind(job.principal.as_str())
    .bind(&job.key[..])
    .bind(&job.digest[..])
    .bind(&job.suite_digest)
    .bind(job.mode.as_str())
    // The same 64 bits, read back the same way.
    .bind(job.seed.cast_signed())
    .bind(job.repeats)
    .bind(cap.map_err(|_| StoreError::Unavailable)?)
    .bind(&job.price_revision)
    .bind(at)
    .bind(job.cells.iter().any(|s|handoff::transfer(&s.variant_id).is_some()).then(handoff::contract))
    .execute(&mut *c)
    .await
    .map_err(store_error)?;
    let controls = &job.controls;
    sqlx::query(
        "INSERT INTO job_controls (job_id, model, cheap_model, effort, max_output_tokens, \
         brevity_version, order_version, helper_model, brief_version, renderer_model) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )
    .bind(job.id.as_str())
    .bind(&controls.model)
    .bind(&controls.cheap_model)
    .bind(controls.effort.map(Effort::as_str))
    .bind(i64::try_from(controls.max_output_tokens).map_err(|_| StoreError::Unavailable)?)
    .bind(BREVITY_VERSION)
    .bind(ORDER_VERSION)
    .bind(controls.helper.as_ref().and_then(|h| h.model.as_deref()))
    .bind(controls.helper.as_ref().map(|h| h.encoder.as_str()))
    .bind(&controls.renderer)
    .execute(&mut *c)
    .await
    .map_err(store_error)?;
    for (ordinal, slot) in (0u32..).zip(&job.cells) {
        sqlx::query(
            "INSERT INTO job_cells (job_id, ordinal, case_id, variant_id, repeat, cache_stratum, \
             state) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued')",
        )
        .bind(job.id.as_str())
        .bind(ordinal)
        .bind(&slot.case_id)
        .bind(&slot.variant_id)
        .bind(slot.repeat)
        .bind(slot.cache_stratum.as_str())
        .execute(&mut *c)
        .await
        .map_err(store_error)?;
    }
    event(c, job.id.as_str(), "job_queued", None, at).await?;
    Ok(Inserted::Created)
}

async fn controls(
    c: &mut SqliteConnection,
    project: ProjectId,
    job: JobId,
) -> Result<Controls, StoreError> {
    let row = sqlx::query(
        "SELECT k.model, k.cheap_model, k.effort, k.max_output_tokens, k.helper_model, \
         k.brief_version, k.renderer_model FROM job_controls k \
         JOIN jobs j ON j.id = k.job_id WHERE j.id = ?1 AND j.project_id = ?2",
    )
    .bind(job.as_str())
    .bind(project.as_str())
    .fetch_optional(c)
    .await
    .map_err(store_error)?
    .ok_or(StoreError::NotFound)?;
    Ok(Controls {
        model: get(&row, "model")?,
        cheap_model: get(&row, "cheap_model")?,
        effort: get::<Option<String>>(&row, "effort")?
            .map(|text| Effort::parse(&text).ok_or(StoreError::Unavailable))
            .transpose()?,
        max_output_tokens: u64::try_from(get::<i64>(&row, "max_output_tokens")?)
            .map_err(|_| StoreError::Unavailable)?,
        helper: helper(&row, "brief_version")?,
        renderer: get(&row, "renderer_model")?,
    })
}

/// The frozen helper of a row, if its encoder column is set.
fn helper(row: &SqliteRow, encoder: &str) -> Result<Option<HelperSpec>, StoreError> {
    Ok(match get::<Option<String>>(row, encoder)? {
        Some(encoder) => Some(HelperSpec {
            model: get(row, "helper_model")?,
            encoder,
        }),
        None => None,
    })
}

async fn record_trial(
    c: &mut SqliteConnection,
    claim: Claim,
    group: Group,
    spec: TrialSpec,
    differences: Vec<String>,
    input: Option<InputStages>,
    (bytes, contract): (usize, Option<Binding>),
) -> Result<(), StoreError> {
    let contract = contract
        .map(|binding| serde_json::to_string(&binding))
        .transpose()
        .map_err(|_| StoreError::Unavailable)?;
    let json = |list: &[String]| serde_json::to_string(list).map_err(|_| StoreError::Unavailable);
    sqlx::query(
        "INSERT OR REPLACE INTO job_trials (job_id, ordinal, variant_group, spec_digest, \
         case_digest, model, tools, differences, helper_model, helper_encoder, input_stages, \
         request_bytes, answer_contract) \
         SELECT job_id, ordinal, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14 FROM job_cells \
         WHERE job_id = ?1 AND ordinal = ?2 AND generation = ?3 AND state = 'leased'",
    )
    .bind(claim.job.as_str())
    .bind(claim.ordinal)
    .bind(claim.generation)
    .bind(group.as_str())
    .bind(&spec.digest)
    .bind(&spec.case_digest)
    .bind(&spec.model)
    .bind(json(&spec.tools)?)
    .bind(json(&differences)?)
    .bind(spec.helper.as_ref().and_then(|h| h.model.as_deref()))
    .bind(spec.helper.as_ref().map(|h| h.encoder.as_str()))
    .bind(stages_json(input)?)
    .bind(i64::try_from(bytes).map_err(|_| StoreError::Unavailable)?)
    .bind(contract)
    .execute(c)
    .await
    .map_err(store_error)?;
    Ok(())
}

fn stages_json(input: Option<InputStages>) -> Result<Option<String>, StoreError> {
    input
        .map(|stages| serde_json::to_string(&stages))
        .transpose()
        .map_err(|_| StoreError::Unavailable)
}

/// What an arm's helper changed, recorded before the main call. `snapshot` is
/// the model the helper's reply named.
async fn record_helped(
    c: &mut SqliteConnection,
    claim: Claim,
    differences: Option<Vec<String>>,
    snapshot: Option<String>,
    input: Option<InputStages>,
    bytes: Option<usize>,
) -> Result<(), StoreError> {
    let bytes = bytes
        .map(i64::try_from)
        .transpose()
        .map_err(|_| StoreError::Unavailable)?;
    // What a helper changed adds to what the arm had already changed.
    let differences = match differences {
        Some(mut list) => {
            let stored: Option<String> = sqlx::query_scalar(
                "SELECT differences FROM job_trials WHERE job_id = ?1 AND ordinal = ?2",
            )
            .bind(claim.job.as_str())
            .bind(claim.ordinal)
            .fetch_optional(&mut *c)
            .await
            .map_err(store_error)?
            .flatten();
            if let Some(stored) = stored {
                let stored: Vec<String> =
                    serde_json::from_str(&stored).map_err(|_| StoreError::Unavailable)?;
                list.extend(stored);
                list.sort();
                list.dedup();
            }
            Some(serde_json::to_string(&list).map_err(|_| StoreError::Unavailable)?)
        }
        None => None,
    };
    sqlx::query(
        "UPDATE job_trials SET differences = COALESCE(?4, differences), \
         helper_snapshot = COALESCE(?5, helper_snapshot), \
         input_stages = COALESCE(?6, input_stages), \
         request_bytes = COALESCE(?7, request_bytes) \
         WHERE job_id = ?1 AND ordinal = ?2 AND EXISTS (SELECT 1 FROM job_cells \
         WHERE job_id = ?1 AND ordinal = ?2 AND generation = ?3)",
    )
    .bind(claim.job.as_str())
    .bind(claim.ordinal)
    .bind(claim.generation)
    .bind(differences)
    .bind(snapshot)
    .bind(stages_json(input)?)
    .bind(bytes)
    .execute(c)
    .await
    .map_err(store_error)?;
    Ok(())
}

async fn record_rendering(
    c: &mut SqliteConnection,
    claim: Claim,
    rendering: Rendering,
) -> Result<(), StoreError> {
    let rendering = serde_json::to_string(&rendering).map_err(|_| StoreError::Unavailable)?;
    sqlx::query(
        "UPDATE job_trials SET rendering = ?4 WHERE job_id = ?1 AND ordinal = ?2 AND EXISTS \
         (SELECT 1 FROM job_cells WHERE job_id = ?1 AND ordinal = ?2 AND generation = ?3)",
    )
    .bind(claim.job.as_str())
    .bind(claim.ordinal)
    .bind(claim.generation)
    .bind(rendering)
    .execute(c)
    .await
    .map_err(store_error)?;
    Ok(())
}

async fn observe(c: &mut SqliteConnection, claim: Claim, seen: Seen) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE job_trials SET observed_model = ?4, observed_cache = ?5, stop = ?6 \
         WHERE job_id = ?1 AND ordinal = ?2 AND EXISTS (SELECT 1 FROM job_cells \
         WHERE job_id = ?1 AND ordinal = ?2 AND generation = ?3)",
    )
    .bind(claim.job.as_str())
    .bind(claim.ordinal)
    .bind(claim.generation)
    .bind(seen.model)
    .bind(seen.cache.as_str())
    .bind(seen.stop)
    .execute(c)
    .await
    .map_err(store_error)?;
    Ok(())
}

async fn trials(
    c: &mut SqliteConnection,
    project: ProjectId,
    job: JobId,
) -> Result<Vec<Trial>, StoreError> {
    let controls = controls(c, project, job.clone()).await?;
    let revision: Option<String> =
        sqlx::query_scalar("SELECT price_revision FROM jobs WHERE id = ?1")
            .bind(job.as_str())
            .fetch_one(&mut *c)
            .await
            .map_err(store_error)?;
    let rows = sqlx::query(
        "SELECT t.ordinal, t.variant_group, t.spec_digest, t.case_digest, t.model, t.tools, \
         t.differences, t.observed_model, t.observed_cache, t.stop, c.cache_stratum, \
         t.helper_model, t.helper_encoder, t.helper_snapshot, \
         t.input_stages, t.request_bytes, t.answer_contract, t.rendering, t.transfer \
         FROM job_trials t JOIN job_cells c ON c.job_id = t.job_id AND c.ordinal = t.ordinal \
         WHERE t.job_id = ?1 ORDER BY t.ordinal",
    )
    .bind(job.as_str())
    .fetch_all(c)
    .await
    .map_err(store_error)?;
    let list = |row: &SqliteRow, name| {
        serde_json::from_str::<Vec<String>>(&get::<String>(row, name)?)
            .map_err(|_| StoreError::Unavailable)
    };
    let mut trials = Vec::with_capacity(rows.len());
    for row in rows {
        trials.push(Trial {
            ordinal: small(&row, "ordinal")?,
            group: match get::<String>(&row, "variant_group")?.as_str() {
                "compression" => Group::Compression,
                "model_change" => Group::ModelChange,
                _ => return Err(StoreError::Unavailable),
            },
            spec: TrialSpec {
                digest: get(&row, "spec_digest")?,
                case_digest: get(&row, "case_digest")?,
                cache_intent: Stratum::parse(&get::<String>(&row, "cache_stratum")?)?,
                model: get(&row, "model")?,
                effort: controls.effort,
                tools: list(&row, "tools")?,
                max_output_tokens: controls.max_output_tokens,
                price_revision: revision.clone(),
                helper: helper(&row, "helper_encoder")?,
            },
            input: get::<Option<String>>(&row, "input_stages")?
                .map(|text| serde_json::from_str(&text))
                .transpose()
                .map_err(|_| StoreError::Unavailable)?,
            helper_snapshot: get(&row, "helper_snapshot")?,
            differences: list(&row, "differences")?,
            observed_model: get(&row, "observed_model")?,
            observed_cache: match get::<String>(&row, "observed_cache")?.as_str() {
                "cold" => CacheSeen::Cold,
                "warm" => CacheSeen::Warm,
                "unknown" => CacheSeen::Unknown,
                _ => return Err(StoreError::Unavailable),
            },
            stop: get(&row, "stop")?,
            request_bytes: get::<Option<i64>>(&row, "request_bytes")?
                .map(u64::try_from)
                .transpose()
                .map_err(|_| StoreError::Unavailable)?,
            contract: get::<Option<String>>(&row, "answer_contract")?
                .map(|text| serde_json::from_str(&text))
                .transpose()
                .map_err(|_| StoreError::Unavailable)?,
            transfer: get::<Option<String>>(&row, "transfer")?
                .map(|text| serde_json::from_str(&text))
                .transpose()
                .map_err(|_| StoreError::Unavailable)?,
            rendering: get::<Option<String>>(&row, "rendering")?
                .map(|text| serde_json::from_str(&text))
                .transpose()
                .map_err(|_| StoreError::Unavailable)?,
        });
    }
    Ok(trials)
}

/// Also says whether it changed anything.
async fn claim(
    c: &mut SqliteConnection,
    project: ProjectId,
    only: Option<JobId>,
    at: i64,
    lease_ms: u64,
) -> Result<(Option<Claim>, bool), StoreError> {
    let before: i64 = sqlx::query_scalar("SELECT total_changes()")
        .fetch_one(&mut *c)
        .await
        .map_err(store_error)?;
    unresolve(c, at, at).await?;
    let row = sqlx::query(
        "UPDATE job_cells SET state = 'leased', generation = generation + 1, \
         lease_expires_unix_ms = ?3 \
         WHERE (job_id, ordinal) = (SELECT c.job_id, c.ordinal FROM job_cells c \
           JOIN jobs j ON j.id = c.job_id \
           WHERE j.project_id = ?1 AND (?4 IS NULL OR j.id = ?4) \
           AND j.state IN ('queued', 'running') AND (c.state = 'queued' \
             OR (c.state = 'leased' AND c.lease_expires_unix_ms < ?2)) \
           ORDER BY j.created_at_unix_ms, j.id, c.ordinal LIMIT 1) \
         RETURNING job_id, ordinal, generation, case_id, variant_id, repeat, cache_stratum",
    )
    .bind(project.as_str())
    .bind(at)
    .bind(later(at, lease_ms))
    .bind(only.as_ref().map(JobId::as_str))
    .fetch_optional(&mut *c)
    .await
    .map_err(store_error)?;
    let Some(row) = row else {
        let after: i64 = sqlx::query_scalar("SELECT total_changes()")
            .fetch_one(&mut *c)
            .await
            .map_err(store_error)?;
        return Ok((None, after != before));
    };
    let job: String = get(&row, "job_id")?;
    let ordinal = small(&row, "ordinal")?;
    let started =
        sqlx::query("UPDATE jobs SET state = 'running' WHERE id = ?1 AND state = 'queued'")
            .bind(&job)
            .execute(&mut *c)
            .await
            .map_err(store_error)?
            .rows_affected();
    if started == 1 {
        event(c, &job, "job_running", None, at).await?;
    }
    event(c, &job, "cell_started", Some(ordinal), at).await?;
    let of = sqlx::query(
        "SELECT principal_id, suite_digest, mode, price_revision, receiver_contract FROM jobs WHERE id = ?1",
    )
    .bind(&job)
    .fetch_one(c)
    .await
    .map_err(store_error)?;
    let claim = Claim {
        job: JobId::new(job).map_err(|_| StoreError::Unavailable)?,
        ordinal,
        generation: get(&row, "generation")?,
        receiver_contract: get(&of, "receiver_contract")?,
        principal: PrincipalId::new(get::<String>(&of, "principal_id")?)
            .map_err(|_| StoreError::Unavailable)?,
        suite_digest: get(&of, "suite_digest")?,
        mode: JobMode::parse(&get::<String>(&of, "mode")?)?,
        price_revision: get(&of, "price_revision")?,
        case_id: get(&row, "case_id")?,
        variant_id: get(&row, "variant_id")?,
        repeat: small(&row, "repeat")?,
        stratum: Stratum::parse(&get::<String>(&row, "cache_stratum")?)?,
    };
    Ok((Some(claim), true))
}

// Remote principals are never reused. Compare under the same write lock
// as the lease and ledger mark, including retries and helper dispatches.
async fn authorize_job(c: &mut SqliteConnection, claim: &Claim) -> Result<(), StoreError> {
    if claim.principal.as_str().starts_with("remote_") {
        sqlx::query(
            "SELECT 1 FROM jobs j JOIN workspace_access a ON a.project=j.project_id AND \
             a.principal=j.principal_id WHERE j.id=? AND a.principal=? AND \
             a.expires>unixepoch() AND a.role IN ('operator','admin')",
        )
        .bind(claim.job.as_str())
        .bind(claim.principal.as_str())
        .fetch_optional(c)
        .await
        .map_err(store_error)?
        .ok_or(StoreError::Conflict)?;
    }
    Ok(())
}

/// The lease check and the dispatch intent. It refuses a cancelled cell, one
/// claimed again since, and any further send of a job being cancelled.
async fn mark_sent(
    c: &mut SqliteConnection,
    claim: &Claim,
    attempt: Option<AttemptId>,
    at: i64,
    lease_ms: u64,
) -> Result<(), StoreError> {
    authorize_job(c, claim).await?;
    let held = sqlx::query(
        "UPDATE job_cells SET state = 'sent', lease_expires_unix_ms = ?4 \
         WHERE job_id = ?1 AND ordinal = ?2 AND generation = ?3 AND state IN ('leased', 'sent') \
         AND EXISTS (SELECT 1 FROM jobs WHERE id = ?1 AND state = 'running')",
    )
    .bind(claim.job.as_str())
    .bind(claim.ordinal)
    .bind(claim.generation)
    .bind(later(at, lease_ms))
    .execute(&mut *c)
    .await
    .map_err(store_error)?
    .rows_affected();
    if held != 1 {
        return Err(StoreError::Conflict);
    }
    if let Some(attempt) = attempt {
        sqlx::query(
            "INSERT INTO job_attempts (job_id, ordinal, attempt_id, generation) \
             VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(claim.job.as_str())
        .bind(claim.ordinal)
        .bind(attempt.as_str())
        .bind(claim.generation)
        .execute(&mut *c)
        .await
        .map_err(store_error)?;
    }
    event(c, claim.job.as_str(), "cell_sent", Some(claim.ordinal), at).await
}

async fn finish(
    c: &mut SqliteConnection,
    claim: Claim,
    end: CellEnd,
    at: i64,
) -> Result<bool, StoreError> {
    let (state, reason, from) = match end {
        CellEnd::Completed(note) => ("completed", note, "leased,sent,unresolved"),
        CellEnd::Failed(reason) => ("failed", Some(reason), "leased,sent,unresolved"),
        CellEnd::Unresolved(reason) => ("unresolved", Some(reason), "leased,sent,unresolved"),
        CellEnd::Released => ("queued", None, "leased"),
    };
    let changed = sqlx::query(
        "UPDATE job_cells SET state = ?4, reason = ?5, lease_expires_unix_ms = NULL \
         WHERE job_id = ?1 AND ordinal = ?2 AND generation = ?3 AND instr(?6, state) > 0",
    )
    .bind(claim.job.as_str())
    .bind(claim.ordinal)
    .bind(claim.generation)
    .bind(state)
    .bind(reason)
    .bind(from)
    .execute(&mut *c)
    .await
    .map_err(store_error)?
    .rows_affected();
    if changed != 1 {
        return Ok(false);
    }
    let kind = format!("cell_{state}");
    event(c, claim.job.as_str(), &kind, Some(claim.ordinal), at).await?;
    close(c, claim.job.as_str(), at).await?;
    Ok(true)
}

async fn cancel(
    c: &mut SqliteConnection,
    project: ProjectId,
    job: JobId,
    at: i64,
) -> Result<(), StoreError> {
    let state: String =
        sqlx::query_scalar("SELECT state FROM jobs WHERE id = ?1 AND project_id = ?2")
            .bind(job.as_str())
            .bind(project.as_str())
            .fetch_optional(&mut *c)
            .await
            .map_err(store_error)?
            .ok_or(StoreError::NotFound)?;
    if !matches!(state.as_str(), "queued" | "running") {
        return Ok(());
    }
    sqlx::query("UPDATE jobs SET state = 'cancelling' WHERE id = ?1")
        .bind(job.as_str())
        .execute(&mut *c)
        .await
        .map_err(store_error)?;
    event(c, job.as_str(), "job_cancelling", None, at).await?;
    let mut cells: Vec<u32> = sqlx::query_scalar(
        "UPDATE job_cells SET state = 'cancelled', lease_expires_unix_ms = NULL \
         WHERE job_id = ?1 AND state IN ('queued', 'leased') RETURNING ordinal",
    )
    .bind(job.as_str())
    .fetch_all(&mut *c)
    .await
    .map_err(store_error)?;
    cells.sort_unstable();
    for cell in cells {
        event(c, job.as_str(), "cell_cancelled", Some(cell), at).await?;
    }
    close(c, job.as_str(), at).await
}

async fn record(
    c: &mut SqliteConnection,
    project: ProjectId,
    job: JobId,
) -> Result<JobRecord, StoreError> {
    let row = sqlx::query(
        "SELECT suite_digest, mode, seed, repeats, cap, price_revision, state, last_seq \
         FROM jobs WHERE id = ?1 AND project_id = ?2",
    )
    .bind(job.as_str())
    .bind(project.as_str())
    .fetch_optional(&mut *c)
    .await
    .map_err(store_error)?
    .ok_or(StoreError::NotFound)?;
    let attempts = sqlx::query(
        "SELECT j.ordinal, j.attempt_id, r.trace_id FROM job_attempts j \
         LEFT JOIN attempts a ON a.project_id = ?2 AND a.id = j.attempt_id \
         LEFT JOIN runs r ON r.project_id = a.project_id AND r.id = a.run_id \
         WHERE j.job_id = ?1 ORDER BY j.ordinal, j.rowid",
    )
    .bind(job.as_str())
    .bind(project.as_str())
    .fetch_all(&mut *c)
    .await
    .map_err(store_error)?;
    let rows = sqlx::query(
        "SELECT ordinal, case_id, variant_id, repeat, cache_stratum, state, reason \
         FROM job_cells WHERE job_id = ?1 ORDER BY ordinal",
    )
    .bind(job.as_str())
    .fetch_all(c)
    .await
    .map_err(store_error)?;
    let mut cells = Vec::with_capacity(rows.len());
    for row in rows {
        cells.push(JobCell {
            ordinal: small(&row, "ordinal")?,
            case_id: get(&row, "case_id")?,
            variant_id: get(&row, "variant_id")?,
            repeat: small(&row, "repeat")?,
            cache_stratum: Stratum::parse(&get::<String>(&row, "cache_stratum")?)?,
            state: CellState::parse(&get::<String>(&row, "state")?)?,
            reason: get(&row, "reason")?,
            attempts: Vec::new(),
            trace_id: None,
        });
    }
    for attempt in attempts {
        let ordinal = small(&attempt, "ordinal")? as usize;
        let id = AttemptId::new(get::<String>(&attempt, "attempt_id")?)
            .map_err(|_| StoreError::Unavailable)?;
        let cell = cells.get_mut(ordinal).ok_or(StoreError::Unavailable)?;
        cell.attempts.push(id);
        if let Some(trace) = get::<Option<String>>(&attempt, "trace_id")? {
            cell.trace_id = Some(TraceId::new(trace).map_err(|_| StoreError::Unavailable)?);
        }
    }
    let cap: Option<i64> = get(&row, "cap")?;
    Ok(JobRecord {
        job_id: job,
        state: JobState::parse(&get::<String>(&row, "state")?)?,
        mode: JobMode::parse(&get::<String>(&row, "mode")?)?,
        suite_digest: get(&row, "suite_digest")?,
        seed: get::<i64>(&row, "seed")?.cast_unsigned(),
        repeats: small(&row, "repeats")?,
        cap: cap
            .map(|cap| u64::try_from(cap).map_err(|_| StoreError::Unavailable))
            .transpose()?,
        price_revision: get(&row, "price_revision")?,
        last_event_id: u64::try_from(get::<i64>(&row, "last_seq")?)
            .map_err(|_| StoreError::Unavailable)?,
        cells,
    })
}

async fn events(
    c: &mut SqliteConnection,
    project: ProjectId,
    job: JobId,
    after: u64,
    limit: u32,
) -> Result<(Vec<JobEvent>, bool), StoreError> {
    let row = sqlx::query("SELECT state, last_seq FROM jobs WHERE id = ?1 AND project_id = ?2")
        .bind(job.as_str())
        .bind(project.as_str())
        .fetch_optional(&mut *c)
        .await
        .map_err(store_error)?
        .ok_or(StoreError::NotFound)?;
    let ended = JobState::parse(&get::<String>(&row, "state")?)?.is_terminal();
    let last: i64 = get(&row, "last_seq")?;
    let rows = sqlx::query(
        "SELECT seq, kind, cell, at_unix_ms FROM job_events \
         WHERE job_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
    )
    .bind(job.as_str())
    .bind(i64::try_from(after).unwrap_or(i64::MAX))
    .bind(limit)
    .fetch_all(c)
    .await
    .map_err(store_error)?;
    let number = |row: &SqliteRow, name| {
        u64::try_from(get::<i64>(row, name)?).map_err(|_| StoreError::Unavailable)
    };
    let mut events = Vec::with_capacity(rows.len());
    for row in rows {
        events.push(JobEvent {
            seq: number(&row, "seq")?,
            kind: get(&row, "kind")?,
            cell: get::<Option<i64>>(&row, "cell")?
                .map(|cell| u32::try_from(cell).map_err(|_| StoreError::Unavailable))
                .transpose()?,
            at_unix_ms: number(&row, "at_unix_ms")?,
        });
    }
    let seen = events.last().map_or(after, |event| event.seq);
    let last = u64::try_from(last).map_err(|_| StoreError::Unavailable)?;
    Ok((events, ended && seen >= last))
}

pub(super) fn get<'r, T>(row: &'r SqliteRow, name: &str) -> Result<T, StoreError>
where
    T: sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite>,
{
    row.try_get(name).map_err(store_error)
}

pub(super) fn small(row: &SqliteRow, name: &str) -> Result<u32, StoreError> {
    u32::try_from(get::<i64>(row, name)?).map_err(|_| StoreError::Unavailable)
}
