//! Reads for the trace API and `zipthink inspect`, and the outcome write.
//!
//! Every query takes the project and never returns another project's row.
//! Content is never read: only whether it was captured.

use std::{collections::BTreeMap, fs, os::unix::fs::MetadataExt, path::Path, sync::Arc};

use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{
    ConnectOptions, Row, SqliteConnection, SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions, SqliteRow},
};
use zipthink_core::{
    AttemptId, AttemptState, ChangeRecord, Clock, EndpointId, Event, EvidenceRef, IdempotencyKey,
    PrincipalId, ProjectId, ReasonCode, RunId, SessionId, SourceRef, StoreError, TaskId,
    TaskOutcome, TraceId,
    changes::SentContext,
    config::{LOCAL_RATE_PREFIX, owned_by_current_user},
    events::{
        AttemptFacts, ChargeFacts, Costs, Fold, HoldFact, LocalAttempt, Outcome, OutcomeWrite,
        Route, RouteChoice, TaskResult, Timing, TransportState, fold,
    },
    policy::Usd,
};

use crate::{
    millis,
    sqlite::{
        DATABASE_FILE, MIGRATOR, SqliteStore, check_sqlite, id, label, maybe, maybe_id,
        store_error, text, time, unlabel,
    },
};

/// Newest first, by creation time then ID. The last item of the previous page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    pub created_at_unix_ms: u64,
    pub id: String,
}

/// One page. `next` is set when more items follow.
#[derive(Debug, Clone, PartialEq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<Position>,
}

/// Times are UTC milliseconds: `from` is included and `to` is not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TraceFilter {
    pub session: Option<SessionId>,
    pub task: Option<TaskId>,
    pub model: Option<String>,
    /// A policy revision.
    pub policy: Option<String>,
    pub outcome: Option<TaskOutcome>,
    /// `not_sent`, `unknown`, `incomplete` or `completed`.
    pub delivery: Option<zipthink_core::DeliveryState>,
    pub from: Option<u64>,
    pub to: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskFilter {
    pub session: Option<SessionId>,
    pub outcome: Option<TaskOutcome>,
    pub from: Option<u64>,
    pub to: Option<u64>,
}

/// A list row. It has no content and no field that could hold any.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TraceSummary {
    pub trace_id: TraceId,
    pub run_id: RunId,
    pub task_id: TaskId,
    pub session_id: Option<SessionId>,
    pub endpoint: EndpointId,
    pub created_at_unix_ms: u64,
    pub route: Option<RouteChoice>,
    pub transport: TransportState,
    /// The task's success, which no transport state implies.
    pub success: TaskOutcome,
    pub timing: Timing,
    pub attempt_count: u32,
    pub cost: Costs,
}

/// Whether content exists, from the content store's metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureState {
    Captured,
    Expired,
    Deleted,
    NotCaptured,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Capture {
    pub request: CaptureState,
    /// The request's state when the context was sent as it came.
    pub sent: CaptureState,
    pub decision: CaptureState,
    pub response: CaptureState,
}

/// One run in full: the API's trace detail and the output of `inspect`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TraceDetail {
    #[serde(flatten)]
    pub summary: TraceSummary,
    pub caller_outcome: Option<Outcome>,
    pub evaluator_result: Option<Outcome>,
    pub capture: Capture,
    /// `None` when nothing recorded what was sent.
    pub changes: Option<ChangeRecord>,
    pub attempts: Vec<zipthink_core::events::AttemptView>,
    pub timeline: Vec<zipthink_core::events::Step>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskSummary {
    pub task_id: TaskId,
    /// The session the task began in.
    pub session_id: Option<SessionId>,
    pub created_at_unix_ms: u64,
    #[serde(flatten)]
    pub result: TaskResult,
    pub run_count: u64,
    /// All charged work of every run of the task.
    pub cost: Costs,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionSummary {
    pub session_id: SessionId,
    pub created_at_unix_ms: u64,
    pub task_count: u64,
    pub run_count: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeError {
    /// The key was used before for another task or body.
    Conflict,
    Store(StoreError),
}

impl From<StoreError> for OutcomeError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// Why history could not be opened for reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenHistoryError {
    /// Nothing has been recorded in this directory.
    Missing,
    Insecure,
    /// Written by an older or newer build. Reading never upgrades it.
    Schema,
    Unavailable,
}

/// Read access to recorded runs.
#[derive(Clone)]
pub struct History {
    pool: SqlitePool,
}

/// The newest active result of a task `t`, as [`TaskResult::of`] has it.
macro_rules! success {
    () => {
        "COALESCE(\
         NULLIF((SELECT o.result FROM task_outcomes o WHERE o.project_id = t.project_id \
           AND o.task_id = t.id AND o.kind = 'caller' ORDER BY o.revision DESC LIMIT 1), \
           'unknown'), \
         NULLIF((SELECT o.result FROM task_outcomes o WHERE o.project_id = t.project_id \
           AND o.task_id = t.id AND o.kind = 'evaluator' ORDER BY o.revision DESC LIMIT 1), \
           'unknown'), \
         'unknown')"
    };
}

macro_rules! run_select {
    () => {
        "SELECT r.id, r.task_id, COALESCE(r.session_id, t.session_id) AS session_id, \
         r.trace_id, r.endpoint, r.created_at, p.model, p.policy_revision, p.policy_mode \
         FROM runs r JOIN tasks t ON t.project_id = r.project_id AND t.id = r.task_id \
         LEFT JOIN run_routes p ON p.project_id = r.project_id AND p.run_id = r.id "
    };
}

impl History {
    /// Reads through the running store's query-only connections.
    pub fn of(store: &SqliteStore) -> Self {
        Self {
            pool: store.reader().clone(),
        }
    }

    /// Opens the database in `directory` without taking the writer lock, so it
    /// works beside a running gateway. It creates no database, migrates nothing
    /// and cannot write.
    pub async fn open_read_only(directory: &Path) -> Result<Self, OpenHistoryError> {
        let private = |path: &Path, is_directory: bool| match fs::symlink_metadata(path) {
            Ok(m)
                if m.is_dir() == is_directory
                    && !m.is_symlink()
                    && owned_by_current_user(&m)
                    && m.mode() & 0o077 == 0 =>
            {
                Ok(())
            }
            Ok(_) => Err(OpenHistoryError::Insecure),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(OpenHistoryError::Missing),
            Err(_) => Err(OpenHistoryError::Unavailable),
        };
        let database = directory.join(DATABASE_FILE);
        private(directory, true)?;
        private(&database, false)?;
        let options = SqliteConnectOptions::new()
            .filename(&database)
            .read_only(true)
            .pragma("query_only", "ON")
            .disable_statement_logging();
        let unavailable = |_| OpenHistoryError::Unavailable;
        let mut connection = options.connect().await.map_err(unavailable)?;
        check_sqlite(&mut connection)
            .await
            .map_err(|_| OpenHistoryError::Unavailable)?;
        let applied: Vec<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT version, checksum FROM _sqlx_migrations WHERE success ORDER BY version",
        )
        .fetch_all(&mut connection)
        .await
        .map_err(|_| OpenHistoryError::Schema)?;
        let expected = MIGRATOR.iter().map(|m| (m.version, m.checksum.to_vec()));
        if !expected.eq(applied) {
            return Err(OpenHistoryError::Schema);
        }
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_lazy_with(options);
        Ok(Self { pool })
    }

    pub async fn close(self) {
        self.pool.close().await;
    }

    pub async fn traces(
        &self,
        project: &ProjectId,
        filter: &TraceFilter,
        after: Option<&Position>,
        limit: u32,
    ) -> Result<Page<TraceSummary>, StoreError> {
        const SQL: &str = concat!(
            run_select!(),
            "WHERE r.project_id = ?1 AND (r.created_at < ?2 OR (r.created_at = ?2 AND r.id < ?3)) \
             AND (?4 IS NULL OR COALESCE(r.session_id, t.session_id) = ?4) \
             AND (?5 IS NULL OR r.task_id = ?5) AND (?6 IS NULL OR p.model = ?6) \
             AND (?7 IS NULL OR p.policy_revision = ?7) \
             AND (?8 IS NULL OR r.created_at >= ?8) AND (?9 IS NULL OR r.created_at < ?9) \
             AND (?10 IS NULL OR ",
            success!(),
            " = ?10) AND (?11 IS NULL OR (SELECT e.delivery FROM events e \
             WHERE e.project_id = r.project_id AND e.run_id = r.id AND e.delivery IS NOT NULL \
             ORDER BY e.seq DESC LIMIT 1) = ?11) \
             ORDER BY r.created_at DESC, r.id DESC LIMIT ?12"
        );
        let (at, last) = bound(after)?;
        let mut snapshot = self.pool.begin().await.map_err(store_error)?;
        let rows = sqlx::query(SQL)
            .bind(project.as_str())
            .bind(at)
            .bind(last)
            .bind(filter.session.as_ref().map(SessionId::as_str))
            .bind(filter.task.as_ref().map(TaskId::as_str))
            .bind(filter.model.as_deref())
            .bind(filter.policy.as_deref())
            .bind(filter.from.map(millis).transpose()?)
            .bind(filter.to.map(millis).transpose()?)
            .bind(filter.outcome.as_ref().map(label).transpose()?)
            .bind(filter.delivery.as_ref().map(label).transpose()?)
            .bind(i64::from(limit) + 1)
            .fetch_all(&mut *snapshot)
            .await
            .map_err(store_error)?;
        let mut items = Vec::new();
        for row in rows.iter().take(limit as usize) {
            items.push(run(&mut snapshot, project, row).await?.0);
        }
        let next = (rows.len() > items.len())
            .then(|| items.last())
            .flatten()
            .map(|item| Position {
                created_at_unix_ms: item.created_at_unix_ms,
                id: item.run_id.as_str().into(),
            });
        Ok(Page { items, next })
    }

    /// The run with this trace ID. Another project's ID is `NotFound`. Content
    /// that expires by `at_unix_ms` reads as expired.
    pub async fn trace(
        &self,
        project: &ProjectId,
        trace: &TraceId,
        at_unix_ms: u64,
    ) -> Result<TraceDetail, StoreError> {
        self.trace_events(project, trace, at_unix_ms)
            .await
            .map(|(detail, _)| detail)
    }

    /// Original sequence numbers and ledger views from one read snapshot.
    pub async fn trace_events(
        &self,
        project: &ProjectId,
        trace: &TraceId,
        at_unix_ms: u64,
    ) -> Result<(TraceDetail, Vec<(u64, Event)>), StoreError> {
        const SQL: &str = concat!(
            run_select!(),
            "WHERE r.project_id = ?1 AND r.trace_id = ?2 ORDER BY r.created_at, r.id LIMIT 1"
        );
        let mut snapshot = self.pool.begin().await.map_err(store_error)?;
        let row = sqlx::query(SQL)
            .bind(project.as_str())
            .bind(trace.as_str())
            .fetch_optional(&mut *snapshot)
            .await
            .map_err(store_error)?
            .ok_or(StoreError::NotFound)?;
        let (summary, folded, result, events) = run(&mut snapshot, project, &row).await?;
        let mut capture = capture(&mut snapshot, project, &summary.run_id, at_unix_ms).await?;
        let record: Option<String> = sqlx::query_scalar(
            "SELECT record FROM run_changes WHERE project_id = ?1 AND run_id = ?2",
        )
        .bind(project.as_str())
        .bind(summary.run_id.as_str())
        .fetch_optional(&mut *snapshot)
        .await
        .map_err(store_error)?;
        let changes: Option<ChangeRecord> = record
            .map(|record| serde_json::from_str(&record).map_err(|_| StoreError::Unavailable))
            .transpose()?;
        if changes
            .as_ref()
            .is_some_and(|c| c.sent == SentContext::Original)
        {
            capture.sent = capture.request;
        }
        Ok((
            TraceDetail {
                summary,
                caller_outcome: result.caller_outcome,
                evaluator_result: result.evaluator_result,
                capture,
                changes,
                attempts: folded.attempts,
                timeline: folded.timeline,
            },
            events,
        ))
    }

    pub async fn tasks(
        &self,
        project: &ProjectId,
        filter: &TaskFilter,
        after: Option<&Position>,
        limit: u32,
    ) -> Result<Page<TaskSummary>, StoreError> {
        const SQL: &str = concat!(
            "SELECT t.id, t.session_id, t.created_at, (SELECT COUNT(*) FROM runs r \
             WHERE r.project_id = t.project_id AND r.task_id = t.id) AS runs FROM tasks t \
             WHERE t.project_id = ?1 AND (t.created_at < ?2 OR (t.created_at = ?2 AND t.id < ?3)) \
             AND (?4 IS NULL OR t.session_id = ?4) \
             AND (?5 IS NULL OR t.created_at >= ?5) AND (?6 IS NULL OR t.created_at < ?6) \
             AND (?7 IS NULL OR ",
            success!(),
            " = ?7) ORDER BY t.created_at DESC, t.id DESC LIMIT ?8"
        );
        let (at, last) = bound(after)?;
        let mut snapshot = self.pool.begin().await.map_err(store_error)?;
        let rows = sqlx::query(SQL)
            .bind(project.as_str())
            .bind(at)
            .bind(last)
            .bind(filter.session.as_ref().map(SessionId::as_str))
            .bind(filter.from.map(millis).transpose()?)
            .bind(filter.to.map(millis).transpose()?)
            .bind(filter.outcome.as_ref().map(label).transpose()?)
            .bind(i64::from(limit) + 1)
            .fetch_all(&mut *snapshot)
            .await
            .map_err(store_error)?;
        let mut items = Vec::new();
        for row in rows.iter().take(limit as usize) {
            let task = id(row, "id", TaskId::new)?;
            let attempts = attempts(&mut snapshot, project, Attempts::Task(&task)).await?;
            items.push(TaskSummary {
                session_id: maybe_id(row, "session_id", SessionId::new)?,
                created_at_unix_ms: time(row, "created_at")?,
                result: outcomes(&mut snapshot, project, &task).await?,
                run_count: time(row, "runs")?,
                cost: Costs::of(&attempts),
                task_id: task,
            });
        }
        let next = (rows.len() > items.len())
            .then(|| items.last())
            .flatten()
            .map(|item| Position {
                created_at_unix_ms: item.created_at_unix_ms,
                id: item.task_id.as_str().into(),
            });
        Ok(Page { items, next })
    }

    pub async fn sessions(
        &self,
        project: &ProjectId,
        from: Option<u64>,
        to: Option<u64>,
        after: Option<&Position>,
        limit: u32,
    ) -> Result<Page<SessionSummary>, StoreError> {
        let (at, last) = bound(after)?;
        let rows = sqlx::query(
            "SELECT s.id, s.created_at, \
             (SELECT COUNT(*) FROM tasks t WHERE t.project_id = s.project_id \
              AND t.session_id = s.id) AS tasks, \
             (SELECT COUNT(*) FROM runs r JOIN tasks t ON t.project_id = r.project_id \
              AND t.id = r.task_id WHERE r.project_id = s.project_id \
              AND COALESCE(r.session_id, t.session_id) = s.id) AS runs \
             FROM sessions s WHERE s.project_id = ?1 \
             AND (s.created_at < ?2 OR (s.created_at = ?2 AND s.id < ?3)) \
             AND (?4 IS NULL OR s.created_at >= ?4) AND (?5 IS NULL OR s.created_at < ?5) \
             ORDER BY s.created_at DESC, s.id DESC LIMIT ?6",
        )
        .bind(project.as_str())
        .bind(at)
        .bind(last)
        .bind(from.map(millis).transpose()?)
        .bind(to.map(millis).transpose()?)
        .bind(i64::from(limit) + 1)
        .fetch_all(&self.pool)
        .await
        .map_err(store_error)?;
        let items = rows
            .iter()
            .take(limit as usize)
            .map(|row| {
                Ok(SessionSummary {
                    session_id: id(row, "id", SessionId::new)?,
                    created_at_unix_ms: time(row, "created_at")?,
                    task_count: time(row, "tasks")?,
                    run_count: time(row, "runs")?,
                })
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        let next = (rows.len() > items.len())
            .then(|| items.last())
            .flatten()
            .map(|item| Position {
                created_at_unix_ms: item.created_at_unix_ms,
                id: item.session_id.as_str().into(),
            });
        Ok(Page { items, next })
    }
}

impl History {
    /// The tasks confirmed `succeeded` that completed in `[from, to)`, each
    /// once. A task completes at the last delivered or failed event of its
    /// runs, or at its last run's admission if none was recorded; the time an
    /// outcome was recorded does not move it.
    pub async fn completions(
        &self,
        project: &ProjectId,
        from: u64,
        to: u64,
    ) -> Result<Vec<Completion>, StoreError> {
        const SQL: &str = concat!(
            "SELECT id, started_at, completed_at, metered FROM (SELECT t.id, \
             (SELECT MIN(r.created_at) FROM runs r WHERE r.project_id = t.project_id \
              AND r.task_id = t.id) AS started_at, \
             COALESCE((SELECT MAX(e.at_unix_ms) FROM events e JOIN runs r \
              ON r.project_id = e.project_id AND r.id = e.run_id \
              WHERE r.project_id = t.project_id AND r.task_id = t.id \
              AND e.kind IN ('delivered', 'failed') AND e.stage <> 'storage'), \
             (SELECT MAX(r.created_at) FROM runs r WHERE r.project_id = t.project_id \
              AND r.task_id = t.id)) AS completed_at, \
             EXISTS (SELECT 1 FROM attempts a JOIN runs r \
              ON r.project_id = a.project_id AND r.id = a.run_id \
              JOIN reservations v ON v.project_id = a.project_id AND v.attempt_id = a.id \
              WHERE r.project_id = t.project_id AND r.task_id = t.id \
              AND a.dispatched_at IS NOT NULL AND v.amount > 0 \
              AND NOT EXISTS (SELECT 1 FROM helper_attempts h \
               WHERE h.project_id = a.project_id AND h.attempt_id = a.id)) AS metered \
             FROM tasks t WHERE t.project_id = ?1 AND ",
            success!(),
            " = 'succeeded') WHERE completed_at >= ?2 AND completed_at < ?3 \
             ORDER BY completed_at, id"
        );
        let rows = sqlx::query(SQL)
            .bind(project.as_str())
            .bind(millis(from)?)
            .bind(millis(to)?)
            .fetch_all(&self.pool)
            .await
            .map_err(store_error)?;
        rows.iter()
            .map(|row| {
                Ok(Completion {
                    task_id: id(row, "id", TaskId::new)?,
                    started_at_unix_ms: time(row, "started_at")?,
                    completed_at_unix_ms: time(row, "completed_at")?,
                    metered: row.try_get("metered").map_err(store_error)?,
                })
            })
            .collect()
    }

    /// What the helper attempts created in `[from, to)` cost.
    pub async fn helper_costs(
        &self,
        project: &ProjectId,
        from: u64,
        to: u64,
    ) -> Result<Costs, StoreError> {
        let mut snapshot = self.pool.begin().await.map_err(store_error)?;
        let among = Attempts::Helpers(millis(from)?, millis(to)?);
        Ok(Costs::of(&attempts(&mut snapshot, project, among).await?))
    }
}

/// A confirmed task and when its work ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub task_id: TaskId,
    /// Admission of its first run.
    pub started_at_unix_ms: u64,
    pub completed_at_unix_ms: u64,
    /// Whether a priced call answered any of it. Helper calls do not count.
    pub metered: bool,
}

impl SqliteStore {
    /// Adds a revision of a task's outcome, once per key: the same key and body
    /// return the first revision, another body or task is `Conflict`. A task
    /// that is not this project's is `NotFound`.
    pub async fn record_outcome(
        self: &Arc<Self>,
        clock: &dyn Clock,
        project: ProjectId,
        principal: PrincipalId,
        task: TaskId,
        key: IdempotencyKey,
        outcome: OutcomeWrite,
    ) -> Result<Outcome, OutcomeError> {
        let at = crate::now(clock)?;
        self.write(move |c| {
            Box::pin(async move { record(c, &project, &principal, &task, key, &outcome, at).await })
        })
        .await
    }
}

async fn record(
    c: &mut SqliteConnection,
    project: &ProjectId,
    principal: &PrincipalId,
    task: &TaskId,
    key: IdempotencyKey,
    outcome: &OutcomeWrite,
    at: i64,
) -> Result<Outcome, OutcomeError> {
    sqlx::query("SELECT 1 FROM tasks WHERE project_id = ?1 AND id = ?2")
        .bind(project.as_str())
        .bind(task.as_str())
        .fetch_optional(&mut *c)
        .await
        .map_err(store_error)?
        .ok_or(StoreError::NotFound)?;
    let result = label(&outcome.result)?;
    let mut hash = Sha256::new();
    for part in [
        task.as_str(),
        outcome.kind.as_str(),
        &result,
        outcome.source.as_str(),
        outcome.evidence.as_str(),
    ] {
        // No part can contain a zero byte.
        hash.update(part);
        hash.update([0]);
    }
    let fingerprint = hash.finalize().to_vec();
    let earlier = sqlx::query(
        "SELECT revision, kind, result, source, evidence, recorded_at, fingerprint \
         FROM task_outcomes WHERE project_id = ?1 AND principal_id = ?2 AND idempotency_key = ?3",
    )
    .bind(project.as_str())
    .bind(principal.as_str())
    .bind(key.as_bytes().as_slice())
    .fetch_optional(&mut *c)
    .await
    .map_err(store_error)?;
    if let Some(row) = earlier {
        let stored: Vec<u8> = row.try_get("fingerprint").map_err(store_error)?;
        if stored != fingerprint {
            return Err(OutcomeError::Conflict);
        }
        return Ok(outcome_row(&row)?);
    }
    let revision: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(revision), 0) + 1 FROM task_outcomes \
         WHERE project_id = ?1 AND task_id = ?2",
    )
    .bind(project.as_str())
    .bind(task.as_str())
    .fetch_one(&mut *c)
    .await
    .map_err(store_error)?;
    sqlx::query(
        "INSERT INTO task_outcomes (project_id, task_id, revision, kind, result, source, \
         evidence, principal_id, idempotency_key, fingerprint, recorded_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )
    .bind(project.as_str())
    .bind(task.as_str())
    .bind(revision)
    .bind(outcome.kind.as_str())
    .bind(result)
    .bind(outcome.source.as_str())
    .bind(outcome.evidence.as_str())
    .bind(principal.as_str())
    .bind(key.as_bytes().as_slice())
    .bind(fingerprint)
    .bind(at)
    .execute(c)
    .await
    .map_err(store_error)?;
    Ok(Outcome {
        revision: u64::try_from(revision).map_err(|_| StoreError::Unavailable)?,
        kind: outcome.kind,
        result: outcome.result,
        source: outcome.source.clone(),
        evidence: outcome.evidence.clone(),
        recorded_at_unix_ms: u64::try_from(at).map_err(|_| StoreError::Unavailable)?,
    })
}

fn outcome_row(row: &SqliteRow) -> Result<Outcome, StoreError> {
    Ok(Outcome {
        revision: time(row, "revision")?,
        kind: unlabel(text(row, "kind")?)?,
        result: unlabel(text(row, "result")?)?,
        source: id(row, "source", SourceRef::new)?,
        evidence: id(row, "evidence", EvidenceRef::new)?,
        recorded_at_unix_ms: time(row, "recorded_at")?,
    })
}

/// A bound above every row, without a position.
fn bound(after: Option<&Position>) -> Result<(i64, String), StoreError> {
    Ok(match after {
        Some(position) => (millis(position.created_at_unix_ms)?, position.id.clone()),
        None => (i64::MAX, "\u{10ffff}".into()),
    })
}

async fn outcomes(
    c: &mut SqliteConnection,
    project: &ProjectId,
    task: &TaskId,
) -> Result<TaskResult, StoreError> {
    let rows = sqlx::query(
        "SELECT revision, kind, result, source, evidence, recorded_at FROM task_outcomes \
         WHERE project_id = ?1 AND task_id = ?2",
    )
    .bind(project.as_str())
    .bind(task.as_str())
    .fetch_all(c)
    .await
    .map_err(store_error)?;
    let revisions = rows
        .iter()
        .map(outcome_row)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TaskResult::of(revisions))
}

/// One run's summary, from a row of `run_select!`.
async fn run(
    c: &mut SqliteConnection,
    project: &ProjectId,
    row: &SqliteRow,
) -> Result<(TraceSummary, Fold, TaskResult, Vec<(u64, Event)>), StoreError> {
    let run = id(row, "id", RunId::new)?;
    let task = id(row, "task_id", TaskId::new)?;
    let trace = id(row, "trace_id", TraceId::new)?;
    let created = time(row, "created_at")?;
    let route = match maybe(row, "model")? {
        Some(model) => Some(Route {
            model,
            policy_revision: text(row, "policy_revision")?,
            policy_mode: text(row, "policy_mode")?,
        }),
        None => None,
    };
    let rows = sqlx::query(
        "SELECT seq, version, attempt_id, at_unix_ms, stage, kind, reason_code, delivery, usage \
         FROM events WHERE project_id = ?1 AND run_id = ?2 ORDER BY seq",
    )
    .bind(project.as_str())
    .bind(run.as_str())
    .fetch_all(&mut *c)
    .await
    .map_err(store_error)?;
    let mut events = Vec::with_capacity(rows.len());
    for row in &rows {
        let usage = maybe(row, "usage")?
            .map(|json| serde_json::from_str(&json))
            .transpose()
            .map_err(|_| StoreError::Unavailable)?;
        let event = Event {
            version: text(row, "version")?,
            project_id: project.clone(),
            task_id: task.clone(),
            run_id: run.clone(),
            trace_id: trace.clone(),
            attempt_id: maybe_id(row, "attempt_id", AttemptId::new)?,
            at_unix_ms: time(row, "at_unix_ms")?,
            stage: unlabel(text(row, "stage")?)?,
            kind: unlabel(text(row, "kind")?)?,
            reason_code: maybe_id(row, "reason_code", ReasonCode::new)?,
            delivery: maybe(row, "delivery")?.map(unlabel).transpose()?,
            usage,
        };
        events.push((time(row, "seq")?, event));
    }
    let attempts = attempts(c, project, Attempts::Run(&run)).await?;
    let folded = fold(&run, created, route.as_ref(), &events, &attempts);
    let result = outcomes(c, project, &task).await?;
    let summary = TraceSummary {
        session_id: maybe_id(row, "session_id", SessionId::new)?,
        endpoint: id(row, "endpoint", EndpointId::new)?,
        created_at_unix_ms: created,
        route: route.map(Into::into),
        transport: folded.transport.clone(),
        success: result.success,
        timing: folded.timing.clone(),
        attempt_count: u32::try_from(folded.attempts.len()).unwrap_or(u32::MAX),
        cost: folded.cost.clone(),
        trace_id: trace,
        run_id: run,
        task_id: task,
    };
    Ok((summary, folded, result, events))
}

/// Which attempts to read.
enum Attempts<'a> {
    Run(&'a RunId),
    Task(&'a TaskId),
    /// Helper calls created from the first time up to the second.
    Helpers(i64, i64),
}

/// Attempts with what the ledger says of each.
async fn attempts(
    c: &mut SqliteConnection,
    project: &ProjectId,
    among: Attempts<'_>,
) -> Result<Vec<AttemptFacts>, StoreError> {
    let (run, task, window) = match among {
        Attempts::Run(run) => (Some(run), None, None),
        Attempts::Task(task) => (None, Some(task), None),
        Attempts::Helpers(from, to) => (None, None, Some((from, to))),
    };
    // Every scope of an attempt's reservation has the same amount and state.
    let rows = sqlx::query(
        "SELECT a.id, a.run_id, a.state, a.created_at, a.dispatched_at, \
         v.amount, v.currency, v.rate_version, v.state AS hold, \
         (SELECT SUM(j.spent_delta) FROM ledger_journal j \
          WHERE j.project_id = a.project_id AND j.attempt_id = a.id) AS spent, \
         (SELECT j.evidence FROM ledger_journal j WHERE j.project_id = a.project_id \
          AND j.attempt_id = a.id AND j.source_id IS NOT NULL ORDER BY j.seq DESC LIMIT 1) \
          AS evidence, \
         (SELECT j.usage FROM ledger_journal j WHERE j.project_id = a.project_id \
          AND j.attempt_id = a.id AND j.usage IS NOT NULL ORDER BY j.seq DESC LIMIT 1) AS usage, \
         (SELECT COUNT(*) FROM ledger_conflicts x \
          WHERE x.project_id = a.project_id AND x.attempt_id = a.id) AS conflicts \
         FROM attempts a \
         JOIN runs r ON r.project_id = a.project_id AND r.id = a.run_id \
         LEFT JOIN reservations v ON v.project_id = a.project_id AND v.attempt_id = a.id \
          AND v.scope_kind = 'project' \
         WHERE a.project_id = ?1 AND (?2 IS NULL OR a.run_id = ?2) \
         AND (?3 IS NULL OR r.task_id = ?3) \
         AND (?4 IS NULL OR (a.created_at >= ?4 AND a.created_at < ?5 AND EXISTS \
          (SELECT 1 FROM helper_attempts h WHERE h.project_id = a.project_id \
           AND h.attempt_id = a.id)))",
    )
    .bind(project.as_str())
    .bind(run.map(RunId::as_str))
    .bind(task.map(TaskId::as_str))
    .bind(window.map(|w| w.0))
    .bind(window.map(|w| w.1))
    .fetch_all(c)
    .await
    .map_err(store_error)?;
    rows.iter().map(attempt).collect()
}

fn attempt(row: &SqliteRow) -> Result<AttemptFacts, StoreError> {
    let number = |column: &str| -> Result<Option<i64>, StoreError> {
        row.try_get(column).map_err(store_error)
    };
    let usd = |nanos: i64| {
        u64::try_from(nanos)
            .ok()
            .and_then(Usd::from_nanos)
            .ok_or(StoreError::Unavailable)
    };
    let charge = match maybe(row, "hold")? {
        None => None,
        // The spending limits, and so every priced hold, are in US dollars. A
        // free call in another currency still costs nothing.
        Some(hold) => {
            let dollars = text(row, "currency")? == "USD";
            let spent = number("spent")?.unwrap_or(0);
            let usage: Option<serde_json::Value> = maybe(row, "usage")?
                .map(|json| serde_json::from_str(&json))
                .transpose()
                .map_err(|_| StoreError::Unavailable)?;
            let estimate = usage.as_ref().and_then(|usage| {
                (usage["total"]["state"] == "estimated")
                    .then(|| usage["total"]["value"].as_u64())
                    .flatten()
                    .and_then(Usd::from_nanos)
            });
            (dollars || spent == 0).then_some(ChargeFacts {
                hold: match hold.as_str() {
                    "held" => HoldFact::Held,
                    "released" => HoldFact::Released,
                    "settled" => HoldFact::Settled,
                    _ => return Err(StoreError::Unavailable),
                },
                bound: usd(number("amount")?.unwrap_or(0))?,
                spent: usd(spent)?,
                confirmed: maybe(row, "evidence")?.is_some_and(|e| e == "receipt"),
                estimate: estimate.filter(|_| dollars),
            })
        }
    };
    let dispatched = number("dispatched_at")?
        .map(u64::try_from)
        .transpose()
        .map_err(|_| StoreError::Unavailable)?;
    Ok(AttemptFacts {
        id: id(row, "id", AttemptId::new)?,
        run_id: id(row, "run_id", RunId::new)?,
        state: AttemptState::parse(&text(row, "state")?).ok_or(StoreError::Unavailable)?,
        created_at_unix_ms: time(row, "created_at")?,
        dispatched_at_unix_ms: dispatched,
        charge,
        conflicts: u32::try_from(number("conflicts")?.unwrap_or(0)).unwrap_or(u32::MAX),
        local: maybe(row, "rate_version")?.and_then(|version| {
            let (connection, model_digest) =
                version.strip_prefix(LOCAL_RATE_PREFIX)?.rsplit_once('@')?;
            Some(LocalAttempt {
                connection: connection.into(),
                model_digest: model_digest.into(),
                elapsed_ms: None,
            })
        }),
    })
}

async fn capture(
    c: &mut SqliteConnection,
    project: &ProjectId,
    run: &RunId,
    at_unix_ms: u64,
) -> Result<Capture, StoreError> {
    let revoked =
        sqlx::query("SELECT 1 FROM content_revocations WHERE project_id = ?1 AND run_id = ?2")
            .bind(project.as_str())
            .bind(run.as_str())
            .fetch_optional(&mut *c)
            .await
            .map_err(store_error)?
            .is_some();
    if revoked {
        return Ok(Capture {
            request: CaptureState::Deleted,
            sent: CaptureState::Deleted,
            decision: CaptureState::Deleted,
            response: CaptureState::Deleted,
        });
    }
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "SELECT stage, MAX(expires_at) > ?3 \
         FROM content WHERE project_id = ?1 AND run_id = ?2 GROUP BY stage \
         UNION ALL SELECT stage, 0 FROM content_removed WHERE project_id = ?1 AND run_id = ?2",
    )
    .bind(project.as_str())
    .bind(run.as_str())
    .bind(millis(at_unix_ms)?)
    .fetch_all(c)
    .await
    .map_err(store_error)?;
    let mut stages = BTreeMap::new();
    for (stage, live) in rows {
        *stages.entry(stage).or_insert(false) |= live;
    }
    let state = |stage| match stages.get(stage) {
        Some(true) => CaptureState::Captured,
        Some(false) => CaptureState::Expired,
        None => CaptureState::NotCaptured,
    };
    Ok(Capture {
        request: state("request"),
        sent: state("sent"),
        decision: state("decision"),
        response: state("response"),
    })
}
