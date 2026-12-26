//! The spending ledger: hold a bound against every limit, mark the send, then
//! settle once.
//!
//! Every change is one [`SqliteStore::write`], so balances are read and holds
//! are inserted by the only writer, all scopes or none. The append-only journal
//! is the record; [`Ledger::verify`] replays it against the running totals.
//!
//! Open one [`Ledger`] per store and clone it: the freeze after a failed
//! settlement lives in the handle.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, MutexGuard},
};

use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use zipthink_core::{
    AttemptId, AttemptState, Balance, BoxFuture, Clock, DeliveryState, Denial, JobId, Limit,
    LimitScope, ProjectId, RunError, RunId, Stage, StoreError, limits::LIMIT_CURRENCY, policy::Usd,
};
use zipthink_store::{SqliteStore, store_error};

use crate::pricing::{Receipt, Reservation, Unbounded, UsageV1};

/// A caller's own check and records, written with a dispatch intent.
pub type DispatchGate = Arc<
    dyn for<'c> Fn(&'c mut SqliteConnection, AttemptId) -> BoxFuture<'c, Result<(), StoreError>>
        + Send
        + Sync,
>;

/// Longest evidence source ID.
const MAX_SOURCE: usize = 200;

/// What to hold for one dispatch.
#[derive(Debug, Clone)]
pub struct Reserve {
    pub project: ProjectId,
    /// An admitted run of the project.
    pub run: RunId,
    pub job: Option<JobId>,
    /// A new ID; the attempt is created with the hold.
    pub attempt: AttemptId,
    /// The run's limit, normally `Limit::Cap(policy.max_spend)`. It covers all
    /// attempts of the run, and a later call can only tighten it.
    pub run_limit: Limit,
    /// From [`RateSheet::upper_bound`](crate::RateSheet::upper_bound). A call
    /// that costs nothing passes a zero amount.
    pub bound: Result<Reservation, Unbounded>,
}

/// What is known about an attempt's cost. Source IDs are unique per project.
#[derive(Debug, Clone)]
pub enum Evidence {
    /// The provider's confirmed cost of the whole attempt. It may correct an
    /// earlier settlement.
    Receipt(Receipt),
    /// A charge priced from usage counters. It settles only if its total is
    /// `Measured`, and never changes an earlier settlement.
    Usage {
        source_id: String,
        charge: Box<UsageV1>,
    },
}

/// What [`Ledger::settle`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settlement {
    /// The hold was replaced by the charge.
    Charged,
    /// A receipt corrected a settled attempt by the difference.
    Adjusted,
    /// Already applied. Nothing changed.
    Duplicate,
    /// The evidence is not trusted. The hold stays and the attempt is
    /// unresolved.
    Held,
    /// The evidence disagrees with the record. Nothing was charged; it is kept
    /// for review.
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldState {
    Held,
    Released,
    Settled,
}

/// The accounting record of one attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Charge {
    pub bound: Usd,
    pub currency: String,
    pub rate_version: String,
    pub state: HoldState,
    /// `None` until settled.
    pub paid: Option<Usd>,
    /// Where `paid` came from: the latest applied source ID, and whether the
    /// provider confirmed it.
    pub source: Option<(String, bool)>,
    /// The latest priced usage seen, trusted or not.
    pub usage: Option<UsageV1>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LedgerError {
    /// Nothing changed and nothing may be sent.
    Denied(Denial),
    /// `Unavailable` leaves the outcome of the write unknown: do not send.
    Store(StoreError),
}

impl From<StoreError> for LedgerError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<Denial> for LedgerError {
    fn from(denial: Denial) -> Self {
        Self::Denied(denial)
    }
}

impl std::fmt::Display for LedgerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Denied(denial) => denial.fmt(f),
            Self::Store(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for LedgerError {}

/// Settlements whose write failed, so their charge may be missing.
type Failed = Arc<Mutex<HashSet<(ProjectId, String)>>>;

fn lock(failed: &Failed) -> MutexGuard<'_, HashSet<(ProjectId, String)>> {
    failed.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
pub struct Ledger {
    store: Arc<SqliteStore>,
    clock: Arc<dyn Clock>,
    failed: Failed,
}

impl Ledger {
    /// Replays the journal, freezing paid sends on a mismatch, then releases
    /// the holds of attempts that were never marked for dispatch. Holds of
    /// possibly sent attempts stay. Nothing is sent.
    pub async fn open(store: Arc<SqliteStore>, clock: Arc<dyn Clock>) -> Result<Self, StoreError> {
        let ledger = Self {
            store,
            clock,
            failed: Failed::default(),
        };
        if ledger.verify().await? {
            let at = ledger.now()?;
            ledger
                .store
                .write(move |c| Box::pin(release_orphans(c, at)))
                .await?;
        }
        Ok(ledger)
    }

    /// Sets or changes a configured limit.
    pub async fn set_limit(
        &self,
        project: ProjectId,
        scope: LimitScope,
        limit: Limit,
    ) -> Result<(), StoreError> {
        self.store
            .write(move |c| {
                Box::pin(async move { put_limit(c, project.as_str(), &scope, limit).await })
            })
            .await
    }

    /// Creates the attempt and holds its bound against the project, the job and
    /// the run, in one transaction. A denial leaves no attempt and no change.
    pub async fn reserve(&self, request: Reserve) -> Result<(), LedgerError> {
        let at = self.now()?;
        let failed = self.failed.clone();
        // A cost that could not be settled later is not taken on.
        let paid = request
            .bound
            .as_ref()
            .is_ok_and(|bound| bound.amount != Usd::default());
        if paid && !self.store.can_record() {
            return Err(StoreError::Unavailable.into());
        }
        self.store
            .write(move |c| Box::pin(reserve(c, request, failed, at)))
            .await
    }

    /// Marks a reserved attempt as a helper call, so that reports can subtotal
    /// its charges apart. It changes no hold or limit.
    pub async fn note_helper(
        &self,
        project: ProjectId,
        attempt: AttemptId,
    ) -> Result<(), StoreError> {
        self.store
            .write(move |c| {
                Box::pin(async move {
                    sqlx::query(
                        "INSERT OR IGNORE INTO helper_attempts (project_id, attempt_id) \
                         VALUES (?1, ?2)",
                    )
                    .bind(project.as_str())
                    .bind(attempt.as_str())
                    .execute(c)
                    .await
                    .map(drop)
                    .map_err(store_error)
                })
            })
            .await
    }

    /// Records, durably and in one step, that the attempt is about to be sent.
    /// Send only after `Ok`.
    pub async fn mark_dispatch(
        &self,
        project: ProjectId,
        attempt: AttemptId,
    ) -> Result<(), LedgerError> {
        self.mark_dispatch_gated(project, attempt, None).await
    }

    /// [`Ledger::mark_dispatch`] with `gate` run in the same transaction. If
    /// the gate fails, the attempt stays unmarked and nothing may be sent.
    pub async fn mark_dispatch_gated(
        &self,
        project: ProjectId,
        attempt: AttemptId,
        gate: Option<DispatchGate>,
    ) -> Result<(), LedgerError> {
        let at = self.now()?;
        let failed = self.failed.clone();
        self.store
            .write(move |c| {
                Box::pin(async move {
                    mark_dispatch(c, project, attempt.clone(), failed, at).await?;
                    if let Some(gate) = gate {
                        gate(c, attempt).await?;
                    }
                    Ok(())
                })
            })
            .await
    }

    /// Releases a hold that was provably not sent: the attempt was never marked,
    /// or `not_sent` is the error that this attempt's `send_once` returned with
    /// [`DeliveryState::NotSent`]. Otherwise `Conflict`, and the hold stays.
    /// Releasing twice changes nothing.
    pub async fn release_unsent(
        &self,
        project: ProjectId,
        attempt: AttemptId,
        not_sent: Option<&RunError>,
    ) -> Result<(), StoreError> {
        let at = self.now()?;
        // A storage error says nothing about what the transport did.
        let proof = not_sent
            .map(RunError::safe)
            .filter(|e| e.delivery == DeliveryState::NotSent && e.stage != Stage::Storage)
            .map(|e| e.trace_id.as_str().to_owned());
        self.store
            .write(move |c| Box::pin(release(c, project, attempt, proof, at)))
            .await
    }

    /// Records that a sent attempt has no known result. The whole hold stays,
    /// counted as unresolved. An attempt in any other state is unchanged.
    pub async fn mark_unresolved(
        &self,
        project: ProjectId,
        attempt: AttemptId,
    ) -> Result<(), StoreError> {
        let at = u64::try_from(self.now()?).map_err(|_| StoreError::Unavailable)?;
        self.store
            .write(move |c| {
                Box::pin(async move {
                    let held = hold(c, project.as_str(), attempt.as_str()).await?;
                    if held.attempt != AttemptState::DispatchIntent {
                        return Ok(());
                    }
                    let to = AttemptState::Unresolved;
                    SqliteStore::transition_attempt_in(c, &project, &attempt, to, at).await
                })
            })
            .await
    }

    /// Applies evidence of an attempt's cost. Repeating it changes nothing. A
    /// charge above the bound, or for an attempt recorded as unsent, is kept in
    /// full and freezes its scopes. If the write fails, paid sends stay frozen
    /// until the same evidence is applied.
    pub async fn settle(
        &self,
        project: ProjectId,
        attempt: AttemptId,
        evidence: Evidence,
    ) -> Result<Settlement, StoreError> {
        let stated = Stated::read(evidence)?;
        let key = (project.clone(), stated.source.clone());
        let known = stated.amount.is_some();
        let result = match self.now() {
            Ok(at) => {
                self.store
                    .write(move |c| Box::pin(settle(c, project, attempt, stated, at)))
                    .await
            }
            Err(error) => Err(error),
        };
        match result {
            Ok(_) => {
                lock(&self.failed).remove(&key);
            }
            Err(StoreError::Unavailable) if known => {
                lock(&self.failed).insert(key);
            }
            Err(_) => {}
        }
        result
    }

    /// Whether a settlement failed to be written since this ledger was opened.
    pub fn has_unrecorded_charge(&self) -> bool {
        !lock(&self.failed).is_empty()
    }

    /// Replays the journal against every total. On a mismatch, returns `false`
    /// and freezes all paid sends.
    pub async fn verify(&self) -> Result<bool, StoreError> {
        self.store
            .write(|c| {
                Box::pin(async move {
                    let matches = replay_matches(c).await?;
                    if !matches {
                        run(c, "UPDATE ledger_state SET frozen = 1").await?;
                    }
                    Ok(matches)
                })
            })
            .await
    }

    /// Lifts the freezes of a project and of the ledger after review. `Conflict`
    /// while the totals do not match the journal.
    pub async fn unfreeze(&self, project: ProjectId) -> Result<(), StoreError> {
        self.store
            .write(move |c| {
                Box::pin(async move {
                    if !replay_matches(c).await? {
                        return Err(StoreError::Conflict);
                    }
                    run(c, "UPDATE ledger_state SET frozen = 0").await?;
                    sqlx::query("UPDATE budgets SET frozen = 0 WHERE project_id = ?1")
                        .bind(project.as_str())
                        .execute(c)
                        .await
                        .map_err(store_error)?;
                    Ok(())
                })
            })
            .await
    }

    /// The totals of one scope of a project.
    pub async fn balance(
        &self,
        project: ProjectId,
        scope: LimitScope,
    ) -> Result<Balance, StoreError> {
        let (kind, id) = parts(&scope);
        // One statement, so every number is from the same moment.
        let row = sqlx::query(
            "SELECT s.frozen AS stopped, b.limit_kind, b.cap, b.spent, b.held, b.frozen, \
             (SELECT COALESCE(SUM(r.amount), 0) FROM reservations r \
              JOIN attempts a ON a.project_id = r.project_id AND a.id = r.attempt_id \
              WHERE r.project_id = ?1 AND r.scope_kind = ?2 AND r.scope_id = ?3 \
              AND r.state = 'held' AND a.state = 'unresolved') AS unresolved \
             FROM ledger_state s LEFT JOIN budgets b \
             ON b.project_id = ?1 AND b.scope_kind = ?2 AND b.scope_id = ?3",
        )
        .bind(project.as_str())
        .bind(kind)
        .bind(id)
        .fetch_one(self.store.reader())
        .await
        .map_err(store_error)?;
        let held = maybe_int(&row, "held")?.unwrap_or(0);
        let unresolved = int(&row, "unresolved")?;
        Ok(Balance {
            limit: limit_of(&row)?,
            paid: usd(maybe_int(&row, "spent")?.unwrap_or(0))?,
            held: usd((held - unresolved).max(0))?,
            unresolved: usd(unresolved)?,
            frozen: int(&row, "stopped")? != 0
                || maybe_int(&row, "frozen")?.unwrap_or(0) != 0
                || self.has_unrecorded_charge(),
        })
    }

    /// Attempts of a project that were sent and have no known cost.
    pub async fn unresolved_attempts(&self, project: ProjectId) -> Result<u64, StoreError> {
        let row = sqlx::query(
            "SELECT COUNT(*) AS n FROM attempts WHERE project_id = ?1 AND state = 'unresolved'",
        )
        .bind(project.as_str())
        .fetch_one(self.store.reader())
        .await
        .map_err(store_error)?;
        let count = int(&row, "n")?;
        u64::try_from(count).map_err(|_| StoreError::Unavailable)
    }

    /// One attempt's record. Another project's attempt is `NotFound`.
    pub async fn charge(
        &self,
        project: ProjectId,
        attempt: AttemptId,
    ) -> Result<Charge, StoreError> {
        let row = sqlx::query(
            "SELECT r.amount, r.currency, r.rate_version, r.state, \
             (SELECT SUM(spent_delta) FROM ledger_journal j \
              WHERE j.project_id = ?1 AND j.attempt_id = ?2) AS paid, \
             (SELECT source_id FROM ledger_journal j WHERE j.project_id = ?1 \
              AND j.attempt_id = ?2 AND source_id IS NOT NULL ORDER BY seq DESC LIMIT 1) AS source, \
             (SELECT evidence FROM ledger_journal j WHERE j.project_id = ?1 \
              AND j.attempt_id = ?2 AND source_id IS NOT NULL ORDER BY seq DESC LIMIT 1) \
              AS evidence, \
             (SELECT usage FROM ledger_journal j WHERE j.project_id = ?1 \
              AND j.attempt_id = ?2 AND usage IS NOT NULL ORDER BY seq DESC LIMIT 1) AS usage \
             FROM reservations r WHERE r.project_id = ?1 AND r.attempt_id = ?2 LIMIT 1",
        )
        .bind(project.as_str())
        .bind(attempt.as_str())
        .fetch_optional(self.store.reader())
        .await
        .map_err(store_error)?
        .ok_or(StoreError::NotFound)?;
        let state = match text(&row, "state")?.as_str() {
            "held" => HoldState::Held,
            "released" => HoldState::Released,
            "settled" => HoldState::Settled,
            _ => return Err(StoreError::Unavailable),
        };
        let confirmed = maybe_text(&row, "evidence")?.is_some_and(|e| e == "receipt");
        Ok(Charge {
            bound: usd(int(&row, "amount")?)?,
            currency: text(&row, "currency")?,
            rate_version: text(&row, "rate_version")?,
            state,
            paid: (state == HoldState::Settled)
                .then(|| usd(maybe_int(&row, "paid")?.unwrap_or(0)))
                .transpose()?,
            source: maybe_text(&row, "source")?.map(|source| (source, confirmed)),
            usage: maybe_text(&row, "usage")?
                .map(|json| serde_json::from_str(&json))
                .transpose()
                .map_err(|_| StoreError::Unavailable)?,
        })
    }

    fn now(&self) -> Result<i64, StoreError> {
        let at = self.clock.now().map_err(|_| StoreError::Unavailable)?;
        i64::try_from(at.unix_ms).map_err(|_| StoreError::Unavailable)
    }
}

/// Evidence reduced to what the ledger records.
struct Stated {
    source: String,
    currency: String,
    /// `None` when the evidence is not trusted.
    amount: Option<i64>,
    /// A lower bound, for untrusted usage.
    at_least: i64,
    confirmed: bool,
    usage: Option<String>,
}

impl Stated {
    fn read(evidence: Evidence) -> Result<Self, StoreError> {
        let stated = match evidence {
            Evidence::Receipt(receipt) => Self {
                amount: Some(nanos(receipt.amount)),
                at_least: nanos(receipt.amount),
                source: receipt.source_id,
                currency: receipt.currency,
                confirmed: true,
                usage: None,
            },
            Evidence::Usage { source_id, charge } => Self {
                source: source_id,
                currency: charge.currency.clone(),
                amount: match charge.total {
                    zipthink_core::Measure::Measured(amount) => Some(nanos(amount)),
                    _ => None,
                },
                at_least: nanos(charge.known_amount),
                confirmed: false,
                usage: Some(serde_json::to_string(&charge).map_err(|_| StoreError::Unavailable)?),
            },
        };
        // Neither would fit its column, however often it was retried.
        if !(1..=MAX_SOURCE).contains(&stated.source.len()) || stated.currency.len() != 3 {
            return Err(StoreError::Conflict);
        }
        Ok(stated)
    }
}

/// [`Usd`] is at most `i64::MAX` nanodollars.
fn nanos(amount: Usd) -> i64 {
    i64::try_from(amount.nanos()).unwrap_or(i64::MAX)
}

fn usd(value: i64) -> Result<Usd, StoreError> {
    u64::try_from(value)
        .ok()
        .and_then(Usd::from_nanos)
        .ok_or(StoreError::Unavailable)
}

fn int(row: &SqliteRow, column: &str) -> Result<i64, StoreError> {
    row.try_get(column).map_err(store_error)
}

fn maybe_int(row: &SqliteRow, column: &str) -> Result<Option<i64>, StoreError> {
    row.try_get(column).map_err(store_error)
}

fn text(row: &SqliteRow, column: &str) -> Result<String, StoreError> {
    row.try_get(column).map_err(store_error)
}

fn maybe_text(row: &SqliteRow, column: &str) -> Result<Option<String>, StoreError> {
    row.try_get(column).map_err(store_error)
}

fn parts(scope: &LimitScope) -> (&'static str, &str) {
    match scope {
        LimitScope::Project => ("project", ""),
        LimitScope::Job(job) => ("job", job.as_str()),
        LimitScope::Run(run) => ("run", run.as_str()),
    }
}

fn scope_of(kind: &str, id: String) -> Result<LimitScope, StoreError> {
    let invalid = |_| StoreError::Unavailable;
    match kind {
        "project" => Ok(LimitScope::Project),
        "job" => JobId::new(id).map(LimitScope::Job).map_err(invalid),
        "run" => RunId::new(id).map(LimitScope::Run).map_err(invalid),
        _ => Err(StoreError::Unavailable),
    }
}

/// `None` for a missing row or an unconfigured one.
fn limit_of(row: &SqliteRow) -> Result<Option<Limit>, StoreError> {
    Ok(match maybe_text(row, "limit_kind")?.as_deref() {
        Some("cap") => Some(Limit::Cap(usd(int(row, "cap")?)?)),
        Some("unlimited") => Some(Limit::Unlimited),
        _ => None,
    })
}

async fn run(connection: &mut SqliteConnection, sql: &'static str) -> Result<(), StoreError> {
    sqlx::query(sql)
        .execute(connection)
        .await
        .map(drop)
        .map_err(store_error)
}

async fn put_limit(
    connection: &mut SqliteConnection,
    project: &str,
    scope: &LimitScope,
    limit: Limit,
) -> Result<(), StoreError> {
    let (kind, id) = parts(scope);
    let (limit_kind, cap) = match limit {
        Limit::Cap(cap) => ("cap", Some(nanos(cap))),
        Limit::Unlimited => ("unlimited", None),
    };
    sqlx::query(
        "INSERT INTO budgets (project_id, scope_kind, scope_id, limit_kind, cap) \
         VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO UPDATE SET limit_kind = ?4, cap = ?5",
    )
    .bind(project)
    .bind(kind)
    .bind(id)
    .bind(limit_kind)
    .bind(cap)
    .execute(connection)
    .await
    .map(drop)
    .map_err(store_error)
}

struct Budget {
    limit: Option<Limit>,
    spent: i64,
    held: i64,
    frozen: bool,
}

/// Adds the row, unconfigured, if it is missing.
async fn budget(
    connection: &mut SqliteConnection,
    project: &str,
    scope: &LimitScope,
) -> Result<Budget, StoreError> {
    let (kind, id) = parts(scope);
    sqlx::query(
        "INSERT OR IGNORE INTO budgets (project_id, scope_kind, scope_id, limit_kind) \
         VALUES (?1, ?2, ?3, 'unset')",
    )
    .bind(project)
    .bind(kind)
    .bind(id)
    .execute(&mut *connection)
    .await
    .map_err(store_error)?;
    let row = sqlx::query(
        "SELECT limit_kind, cap, spent, held, frozen FROM budgets \
         WHERE project_id = ?1 AND scope_kind = ?2 AND scope_id = ?3",
    )
    .bind(project)
    .bind(kind)
    .bind(id)
    .fetch_one(connection)
    .await
    .map_err(store_error)?;
    Ok(Budget {
        limit: limit_of(&row)?,
        spent: int(&row, "spent")?,
        held: int(&row, "held")?,
        frozen: int(&row, "frozen")? != 0,
    })
}

/// Refuses paid work after a failed settlement or a journal mismatch.
async fn ledger_open(
    connection: &mut SqliteConnection,
    failed: &Failed,
) -> Result<(), LedgerError> {
    let frozen: i64 = sqlx::query_scalar("SELECT frozen FROM ledger_state")
        .fetch_one(connection)
        .await
        .map_err(store_error)?;
    if frozen != 0 || !lock(failed).is_empty() {
        return Err(Denial::LedgerFrozen.into());
    }
    Ok(())
}

/// Whether `extra` more fits beside what is spent and held.
fn admits(scope: &LimitScope, budget: &Budget, extra: i64) -> Result<(), Denial> {
    if budget.frozen {
        return Err(Denial::Frozen(scope.clone()));
    }
    let total = budget
        .spent
        .checked_add(budget.held)
        .and_then(|used| used.checked_add(extra));
    match (budget.limit, total) {
        (None, _) => Err(Denial::NotConfigured(scope.clone())),
        (Some(Limit::Unlimited), Some(_)) => Ok(()),
        (Some(Limit::Cap(cap)), Some(total)) if total <= nanos(cap) => Ok(()),
        _ => Err(Denial::OverCap(scope.clone())),
    }
}

async fn reserve(
    connection: &mut SqliteConnection,
    request: Reserve,
    failed: Failed,
    at: i64,
) -> Result<(), LedgerError> {
    let bound = request.bound.map_err(|_| Denial::Unbounded)?;
    let amount = nanos(bound.amount);
    if amount > 0 {
        if bound.currency != LIMIT_CURRENCY {
            return Err(Denial::Currency.into());
        }
        ledger_open(connection, &failed).await?;
    }
    let project = request.project.as_str();
    SqliteStore::create_attempt_in(
        connection,
        &request.project,
        &request.run,
        &request.attempt,
        u64::try_from(at).map_err(|_| StoreError::Unavailable)?,
    )
    .await?;

    let run_scope = LimitScope::Run(request.run.clone());
    let earlier = budget(connection, project, &run_scope).await?.limit;
    let run_limit = earlier.map_or(request.run_limit, |l| l.tighter(request.run_limit));
    put_limit(connection, project, &run_scope, run_limit).await?;

    let mut scopes = vec![LimitScope::Project];
    scopes.extend(request.job.map(LimitScope::Job));
    scopes.push(run_scope);
    for scope in &scopes {
        let current = budget(connection, project, scope).await?;
        // A free call takes nothing from any limit.
        if amount > 0 {
            admits(scope, &current, amount)?;
        }
        let (kind, id) = parts(scope);
        sqlx::query(
            "INSERT INTO reservations (project_id, attempt_id, scope_kind, scope_id, amount, \
             currency, rate_version, state) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'held')",
        )
        .bind(project)
        .bind(request.attempt.as_str())
        .bind(kind)
        .bind(id)
        .bind(amount)
        .bind(bound.currency.as_str())
        .bind(bound.rate_version.as_str())
        .execute(&mut *connection)
        .await
        .map_err(store_error)?;
    }
    let entry = Entry {
        kind: "hold",
        held: amount,
        spent: 0,
        currency: &bound.currency,
    };
    apply(
        connection,
        project,
        request.attempt.as_str(),
        entry,
        None,
        at,
    )
    .await?;
    Ok(())
}

/// One attempt's reservation.
struct Hold {
    scopes: Vec<LimitScope>,
    amount: i64,
    currency: String,
    state: String,
    attempt: AttemptState,
    dispatched: bool,
    trace: String,
}

async fn hold(
    connection: &mut SqliteConnection,
    project: &str,
    attempt: &str,
) -> Result<Hold, StoreError> {
    let rows = sqlx::query(
        "SELECT r.scope_kind, r.scope_id, r.amount, r.currency, r.state, a.state AS attempt, \
         a.dispatched_at, u.trace_id FROM reservations r \
         JOIN attempts a ON a.project_id = r.project_id AND a.id = r.attempt_id \
         JOIN runs u ON u.project_id = a.project_id AND u.id = a.run_id \
         WHERE r.project_id = ?1 AND r.attempt_id = ?2",
    )
    .bind(project)
    .bind(attempt)
    .fetch_all(connection)
    .await
    .map_err(store_error)?;
    let first = rows.first().ok_or(StoreError::NotFound)?;
    Ok(Hold {
        amount: int(first, "amount")?,
        currency: text(first, "currency")?,
        state: text(first, "state")?,
        attempt: AttemptState::parse(&text(first, "attempt")?).ok_or(StoreError::Unavailable)?,
        dispatched: maybe_int(first, "dispatched_at")?.is_some(),
        trace: text(first, "trace_id")?,
        scopes: rows
            .iter()
            .map(|row| scope_of(&text(row, "scope_kind")?, text(row, "scope_id")?))
            .collect::<Result<_, _>>()?,
    })
}

async fn mark_dispatch(
    connection: &mut SqliteConnection,
    project: ProjectId,
    attempt: AttemptId,
    failed: Failed,
    at: i64,
) -> Result<(), LedgerError> {
    let held = hold(connection, project.as_str(), attempt.as_str()).await?;
    if held.state != "held" {
        return Err(StoreError::Conflict.into());
    }
    if held.amount > 0 {
        // A limit may have been lowered or frozen since the hold.
        ledger_open(connection, &failed).await?;
        for scope in &held.scopes {
            let current = budget(connection, project.as_str(), scope).await?;
            admits(scope, &current, 0)?;
        }
    }
    let at = u64::try_from(at).map_err(|_| StoreError::Unavailable)?;
    let to = AttemptState::DispatchIntent;
    SqliteStore::transition_attempt_in(connection, &project, &attempt, to, at).await?;
    Ok(())
}

/// A journal entry's effect.
struct Entry<'a> {
    kind: &'static str,
    held: i64,
    spent: i64,
    currency: &'a str,
}

/// Appends to the journal and moves the totals of every scope of the attempt.
async fn apply(
    connection: &mut SqliteConnection,
    project: &str,
    attempt: &str,
    entry: Entry<'_>,
    stated: Option<&Stated>,
    at: i64,
) -> Result<(), StoreError> {
    // Observed usage claims no source ID, so trusted evidence can follow.
    let claimed = stated.filter(|_| entry.kind != "observed");
    sqlx::query(
        "INSERT INTO ledger_journal (project_id, attempt_id, kind, held_delta, spent_delta, \
         charge, currency, source_id, evidence, usage, at_unix_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )
    .bind(project)
    .bind(attempt)
    .bind(entry.kind)
    .bind(entry.held)
    .bind(entry.spent)
    .bind(claimed.and_then(|s| s.amount))
    .bind(entry.currency)
    .bind(claimed.map(|s| s.source.as_str()))
    .bind(claimed.map(|s| if s.confirmed { "receipt" } else { "usage" }))
    .bind(stated.and_then(|s| s.usage.as_deref()))
    .bind(at)
    .execute(&mut *connection)
    .await
    .map_err(store_error)?;
    sqlx::query(
        "UPDATE budgets SET held = held + ?3, spent = spent + ?4 \
         WHERE project_id = ?1 AND (scope_kind, scope_id) IN \
         (SELECT scope_kind, scope_id FROM reservations \
          WHERE project_id = ?1 AND attempt_id = ?2)",
    )
    .bind(project)
    .bind(attempt)
    .bind(entry.held)
    .bind(entry.spent)
    .execute(connection)
    .await
    .map_err(store_error)?;
    Ok(())
}

async fn set_state(
    connection: &mut SqliteConnection,
    project: &str,
    attempt: &str,
    state: &'static str,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE reservations SET state = ?3 WHERE project_id = ?1 AND attempt_id = ?2")
        .bind(project)
        .bind(attempt)
        .bind(state)
        .execute(connection)
        .await
        .map(drop)
        .map_err(store_error)
}

async fn freeze(
    connection: &mut SqliteConnection,
    project: &str,
    attempt: &str,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE budgets SET frozen = 1 WHERE project_id = ?1 AND (scope_kind, scope_id) IN \
         (SELECT scope_kind, scope_id FROM reservations \
          WHERE project_id = ?1 AND attempt_id = ?2)",
    )
    .bind(project)
    .bind(attempt)
    .execute(connection)
    .await
    .map(drop)
    .map_err(store_error)
}

/// Drops a hold that was not sent and ends its attempt.
async fn drop_hold(
    connection: &mut SqliteConnection,
    project: &ProjectId,
    attempt: &AttemptId,
    held: &Hold,
    at: i64,
) -> Result<(), StoreError> {
    let entry = Entry {
        kind: "release",
        held: -held.amount,
        spent: 0,
        currency: &held.currency,
    };
    apply(
        connection,
        project.as_str(),
        attempt.as_str(),
        entry,
        None,
        at,
    )
    .await?;
    set_state(connection, project.as_str(), attempt.as_str(), "released").await?;
    complete(connection, project, attempt, held.attempt, at).await
}

async fn complete(
    connection: &mut SqliteConnection,
    project: &ProjectId,
    attempt: &AttemptId,
    from: AttemptState,
    at: i64,
) -> Result<(), StoreError> {
    if from == AttemptState::Completed {
        return Ok(());
    }
    let at = u64::try_from(at).map_err(|_| StoreError::Unavailable)?;
    let to = AttemptState::Completed;
    SqliteStore::transition_attempt_in(connection, project, attempt, to, at).await
}

async fn release(
    connection: &mut SqliteConnection,
    project: ProjectId,
    attempt: AttemptId,
    proof: Option<String>,
    at: i64,
) -> Result<(), StoreError> {
    let held = hold(connection, project.as_str(), attempt.as_str()).await?;
    match held.state.as_str() {
        "released" => return Ok(()),
        "held" => {}
        _ => return Err(StoreError::Conflict),
    }
    // After a restart the attempt is unresolved and no old error is proof.
    let refused = held.attempt == AttemptState::DispatchIntent && proof == Some(held.trace.clone());
    if held.dispatched && !refused {
        return Err(StoreError::Conflict);
    }
    drop_hold(connection, &project, &attempt, &held, at).await
}

async fn release_orphans(connection: &mut SqliteConnection, at: i64) -> Result<(), StoreError> {
    let rows = sqlx::query(
        "SELECT DISTINCT r.project_id, r.attempt_id FROM reservations r \
         JOIN attempts a ON a.project_id = r.project_id AND a.id = r.attempt_id \
         WHERE r.state = 'held' AND a.dispatched_at IS NULL",
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(store_error)?;
    for row in rows {
        let invalid = |_| StoreError::Unavailable;
        let project = ProjectId::new(text(&row, "project_id")?).map_err(invalid)?;
        let attempt = AttemptId::new(text(&row, "attempt_id")?).map_err(invalid)?;
        let held = hold(connection, project.as_str(), attempt.as_str()).await?;
        drop_hold(connection, &project, &attempt, &held, at).await?;
    }
    Ok(())
}

async fn settle(
    connection: &mut SqliteConnection,
    project: ProjectId,
    attempt: AttemptId,
    stated: Stated,
    at: i64,
) -> Result<Settlement, StoreError> {
    let (in_project, id) = (project.as_str(), attempt.as_str());
    let held = hold(connection, in_project, id).await?;
    let Some(amount) = stated.amount else {
        if held.state != "held" {
            return Ok(Settlement::Held);
        }
        let entry = Entry {
            kind: "observed",
            held: 0,
            spent: 0,
            currency: &held.currency,
        };
        apply(connection, in_project, id, entry, Some(&stated), at).await?;
        if held.attempt == AttemptState::DispatchIntent {
            let at = u64::try_from(at).map_err(|_| StoreError::Unavailable)?;
            let to = AttemptState::Unresolved;
            SqliteStore::transition_attempt_in(connection, &project, &attempt, to, at).await?;
        }
        // Even a partial price can show that the bound was wrong.
        if stated.at_least > held.amount {
            freeze(connection, in_project, id).await?;
        }
        return Ok(Settlement::Held);
    };

    let earlier = sqlx::query(
        "SELECT attempt_id, charge, currency FROM ledger_journal \
         WHERE project_id = ?1 AND source_id = ?2",
    )
    .bind(in_project)
    .bind(stated.source.as_str())
    .fetch_optional(&mut *connection)
    .await
    .map_err(store_error)?;
    if let Some(row) = earlier {
        let same = text(&row, "attempt_id")? == id
            && int(&row, "charge")? == amount
            && text(&row, "currency")? == stated.currency;
        return if same {
            Ok(Settlement::Duplicate)
        } else {
            conflict(connection, in_project, id, &stated, amount, at).await
        };
    }
    // A charge that cannot be added to a limit keeps the hold and stops more.
    if amount > 0 && stated.currency != LIMIT_CURRENCY {
        freeze(connection, in_project, id).await?;
        return conflict(connection, in_project, id, &stated, amount, at).await;
    }

    let (kind, outcome, held_delta, before) = if held.state == "settled" {
        let paid: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(spent_delta), 0) FROM ledger_journal \
             WHERE project_id = ?1 AND attempt_id = ?2",
        )
        .bind(in_project)
        .bind(id)
        .fetch_one(&mut *connection)
        .await
        .map_err(store_error)?;
        // Only the provider can revise a settled cost.
        if !stated.confirmed {
            if amount == paid {
                return Ok(Settlement::Duplicate);
            }
            if amount > held.amount {
                freeze(connection, in_project, id).await?;
            }
            return conflict(connection, in_project, id, &stated, amount, at).await;
        }
        ("adjustment", Settlement::Adjusted, 0, paid)
    } else {
        let held_delta = if held.state == "held" {
            -held.amount
        } else {
            0
        };
        ("charge", Settlement::Charged, held_delta, 0)
    };
    let entry = Entry {
        kind,
        held: held_delta,
        spent: amount - before,
        // US dollars, unless nothing was charged.
        currency: &stated.currency,
    };
    apply(connection, in_project, id, entry, Some(&stated), at).await?;
    set_state(connection, in_project, id, "settled").await?;
    // A charge for an unsent call means the record of what was sent is wrong.
    let unsent = !held.dispatched || held.state == "released";
    if amount > held.amount || (unsent && amount > 0) {
        freeze(connection, in_project, id).await?;
    }
    complete(connection, &project, &attempt, held.attempt, at).await?;
    Ok(outcome)
}

async fn conflict(
    connection: &mut SqliteConnection,
    project: &str,
    attempt: &str,
    stated: &Stated,
    amount: i64,
    at: i64,
) -> Result<Settlement, StoreError> {
    sqlx::query(
        "INSERT OR IGNORE INTO ledger_conflicts \
         (project_id, attempt_id, source_id, currency, amount, at_unix_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )
    .bind(project)
    .bind(attempt)
    .bind(stated.source.as_str())
    .bind(stated.currency.as_str())
    .bind(amount)
    .bind(at)
    .execute(connection)
    .await
    .map_err(store_error)?;
    Ok(Settlement::Conflict)
}

/// Every total equals the sum of its journal entries.
async fn replay_matches(connection: &mut SqliteConnection) -> Result<bool, StoreError> {
    let wrong: i64 = sqlx::query_scalar(
        "SELECT \
         (SELECT COUNT(*) FROM budgets b WHERE (b.held, b.spent) IS NOT \
          (SELECT COALESCE(SUM(j.held_delta), 0), COALESCE(SUM(j.spent_delta), 0) \
           FROM reservations r JOIN ledger_journal j \
           ON j.project_id = r.project_id AND j.attempt_id = r.attempt_id \
           WHERE r.project_id = b.project_id AND r.scope_kind = b.scope_kind \
           AND r.scope_id = b.scope_id)) \
         + (SELECT COUNT(*) FROM reservations r WHERE \
            r.amount * (r.state = 'held') IS NOT \
            (SELECT COALESCE(SUM(j.held_delta), 0) FROM ledger_journal j \
             WHERE j.project_id = r.project_id AND j.attempt_id = r.attempt_id)) \
         + (SELECT COUNT(*) FROM ledger_journal j WHERE NOT EXISTS \
            (SELECT 1 FROM reservations r \
             WHERE r.project_id = j.project_id AND r.attempt_id = j.attempt_id))",
    )
    .fetch_one(connection)
    .await
    .map_err(store_error)?;
    Ok(wrong == 0)
}
