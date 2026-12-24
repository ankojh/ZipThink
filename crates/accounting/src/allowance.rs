//! Allowance windows of subscription and local connections.
//!
//! An observation is what an operator or a provider signal said about one
//! window `[start, end)`: units allowed and used, the reported reset and limit,
//! and local compute time. It is never priced, never becomes money except
//! through a rate the operator supplied with it, and never reaches the ledger,
//! so it cannot authorize a paid call. What was not observed stays `None`.
//!
//! A window is named by [`WindowId`]. A correction is a higher revision; every
//! revision is kept and the highest is active. Active windows of one connection,
//! source and unit never overlap.

use std::{collections::BTreeSet, num::NonZeroU64, sync::Arc};

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqliteConnection};
use zipthink_core::{
    Clock, PrincipalId, ProjectId, SourceRef, StoreError, TaskId, events::Costs, policy::Usd,
};
use zipthink_store::{Completion, Page, Position, SqliteStore, store_error};

pub use zipthink_core::config::AccountBasis;

/// The most revisions of one window that are kept.
pub const MAX_REVISIONS: u64 = 100;
/// The most task IDs listed for one window. The count is always exact.
const MAX_FLAGGED_IDS: usize = 100;
const MS_PER_HOUR: u128 = 3_600_000;

/// What the allowed and observed amounts count. Units are never converted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Requests,
    Messages,
    Tokens,
    /// Points of a percentage the provider shows.
    Percent,
    Credits,
}

impl Unit {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Requests => "requests",
            Self::Messages => "messages",
            Self::Tokens => "tokens",
            Self::Percent => "percent",
            Self::Credits => "credits",
        }
    }

    /// For reports.
    pub fn label(self) -> &'static str {
        match self {
            Self::Percent => "percent of allowance",
            unit => unit.as_str(),
        }
    }
}

/// Where an observation came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// A signal the provider gave.
    ProviderSignal,
    /// Typed or read by a person.
    Manual,
}

/// The name of one window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowId {
    pub connection: String,
    /// One series of windows, such as a weekly limit.
    pub source_id: String,
    pub window_id: String,
}

/// One revision of an observed window, as submitted. Times are UTC
/// milliseconds and amounts are whole units.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    pub connection: String,
    pub source_id: String,
    pub window_id: String,
    pub revision: u64,
    pub unit: Unit,
    pub origin: Origin,
    /// The source date: how fresh the observation is.
    pub observed_at_unix_ms: u64,
    pub start_unix_ms: u64,
    /// Not part of the window.
    pub end_unix_ms: u64,
    #[serde(default)]
    pub allowance: Option<u64>,
    /// Units used from the start until the source date.
    #[serde(default)]
    pub observed: Option<u64>,
    /// When the provider said the allowance resets.
    #[serde(default)]
    pub reset_at_unix_ms: Option<u64>,
    /// When the limit was reported as reached.
    #[serde(default)]
    pub exhausted_at_unix_ms: Option<u64>,
    /// Local compute time. Not money.
    #[serde(default)]
    pub compute_ms: Option<u64>,
    /// The operator's own rate for that time, in nanodollars.
    #[serde(default)]
    pub local_rate_nanousd_per_hour: Option<Usd>,
}

/// A refused field and why.
pub type Refusal = (&'static str, &'static str);

impl Window {
    pub fn id(&self) -> WindowId {
        WindowId {
            connection: self.connection.clone(),
            source_id: self.source_id.clone(),
            window_id: self.window_id.clone(),
        }
    }

    /// Whether `at` is in `[start, end)`.
    pub fn contains(&self, at: u64) -> bool {
        self.start_unix_ms <= at && at < self.end_unix_ms
    }

    /// Whether the source date is before the window ended.
    pub fn partial(&self) -> bool {
        self.observed_at_unix_ms < self.end_unix_ms
    }

    /// The end of what the observation covers, which is where tasks stop being
    /// counted: a partial window's amount says nothing about later work.
    pub fn covered_until(&self) -> u64 {
        self.end_unix_ms.min(self.observed_at_unix_ms)
    }

    pub fn validate(&self, basis: AccountBasis) -> Result<(), Refusal> {
        for (field, value) in [
            ("connection", &self.connection),
            ("source_id", &self.source_id),
            ("window_id", &self.window_id),
        ] {
            // The character set of every identifier.
            if SourceRef::new(value.as_str()).is_err() {
                return Err((field, "invalid_id"));
            }
        }
        let numbers = [
            Some(self.revision),
            Some(self.observed_at_unix_ms),
            Some(self.start_unix_ms),
            Some(self.end_unix_ms),
            self.allowance,
            self.observed,
            self.reset_at_unix_ms,
            self.compute_ms,
        ];
        if numbers.into_iter().flatten().any(|n| n > i64::MAX as u64) {
            return Err(("body", "number_too_large"));
        }
        let refuse = |bad: bool, field, reason| {
            if bad { Err((field, reason)) } else { Ok(()) }
        };
        refuse(self.revision == 0, "revision", "starts_at_1")?;
        refuse(
            self.end_unix_ms <= self.start_unix_ms,
            "end_unix_ms",
            "not_after_start",
        )?;
        refuse(
            self.observed_at_unix_ms < self.start_unix_ms,
            "observed_at_unix_ms",
            "before_start",
        )?;
        refuse(
            self.reset_at_unix_ms
                .is_some_and(|at| at <= self.start_unix_ms),
            "reset_at_unix_ms",
            "not_after_start",
        )?;
        refuse(
            self.exhausted_at_unix_ms
                .is_some_and(|at| !self.contains(at) || at > self.observed_at_unix_ms),
            "exhausted_at_unix_ms",
            "outside_window_or_after_source_date",
        )?;
        let local = basis == AccountBasis::Local;
        refuse(
            !local && self.compute_ms.is_some(),
            "compute_ms",
            "local_connections_only",
        )?;
        refuse(
            !local && self.local_rate_nanousd_per_hour.is_some(),
            "local_rate_nanousd_per_hour",
            "local_connections_only",
        )
    }
}

/// An exact ratio. `value` is derived from the two whole numbers.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Ratio {
    pub numerator: u64,
    pub denominator: NonZeroU64,
    pub value: f64,
}

impl Ratio {
    /// `None` when either number is unknown or the denominator is zero.
    pub fn of(numerator: Option<u64>, denominator: Option<u64>) -> Option<Self> {
        let numerator = numerator?;
        let denominator = NonZeroU64::new(denominator?)?;
        Some(Self {
            numerator,
            denominator,
            value: numerator as f64 / denominator.get() as f64,
        })
    }
}

/// Money from the operator's rate, not from any provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SuppliedRate {
    /// Always `operator_supplied_rate`.
    pub basis: &'static str,
    pub rate_nanousd_per_hour: Usd,
    /// Rounded up to a nanodollar. `None` without a compute time.
    pub cost_nanousd: Option<Usd>,
}

/// Local time, and apart from it what the operator says it costs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalCompute {
    pub compute_ms: Option<u64>,
    pub operator_supplied: Option<SuppliedRate>,
}

impl LocalCompute {
    fn of(window: &Window) -> Self {
        let operator_supplied = window.local_rate_nanousd_per_hour.map(|rate| SuppliedRate {
            basis: "operator_supplied_rate",
            rate_nanousd_per_hour: rate,
            cost_nanousd: window.compute_ms.and_then(|ms| {
                let nanos = (u128::from(ms) * u128::from(rate.nanos())).div_ceil(MS_PER_HOUR);
                u64::try_from(nanos).ok().and_then(Usd::from_nanos)
            }),
        });
        Self {
            compute_ms: window.compute_ms,
            operator_supplied,
        }
    }
}

/// One accepted revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Revision {
    pub recorded_at_unix_ms: u64,
    pub recorded_by: String,
    #[serde(flatten)]
    pub window: Window,
}

/// The active revision of a window with its history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub basis: AccountBasis,
    pub active: Revision,
    /// Oldest revision first.
    pub earlier: Vec<Revision>,
    /// Reported resets of every active window of this connection and source.
    pub resets: BTreeSet<u64>,
}

/// A window joined with the project's confirmed tasks. It has no price of a
/// subscription and no saving.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WindowReport {
    #[serde(flatten)]
    pub active: Revision,
    pub unit_label: &'static str,
    pub partial: bool,
    /// Observed over allowance.
    pub utilization: Option<Ratio>,
    /// Confirmed tasks that completed in the covered part of the window and that
    /// no metered call answered.
    pub completed_tasks: u64,
    /// Confirmed tasks left out of that count: a metered call answered at least
    /// part of them, so the observed units did not buy them.
    pub metered_tasks: u64,
    /// Completed tasks over observed units.
    pub tasks_per_unit: Option<Ratio>,
    /// How many of them ran across a reported reset.
    pub tasks_spanning_reset: u64,
    pub spanning_reset_task_ids: Vec<TaskId>,
    /// From the window's start to the reported limit.
    pub time_to_limit_ms: Option<u64>,
    /// Only for a local connection.
    pub local: Option<LocalCompute>,
    /// Metered compressor and renderer charges in the covered part, never mixed
    /// with the units above. Windows of other sources can repeat them: do not
    /// add them across windows that overlap.
    pub metered_helpers: Costs,
    pub earlier_revisions: Vec<Revision>,
}

impl WindowReport {
    /// `completions` and `helpers` are those of `[start, covered_until)`.
    /// Completions outside it are left out.
    pub fn new(stored: Stored, completions: &[Completion], helpers: Costs) -> Self {
        let window = &stored.active.window;
        let counted = window.start_unix_ms..window.covered_until();
        let mut seen = BTreeSet::new();
        let mut metered = 0;
        let mut spanning = Vec::new();
        let mut flagged = 0;
        for task in completions {
            if !counted.contains(&task.completed_at_unix_ms) || !seen.insert(&task.task_id) {
                continue;
            }
            if task.metered {
                metered += 1;
                continue;
            }
            // A reset at the very start of a task did not interrupt it.
            let spans = stored.resets.iter().any(|reset| {
                task.started_at_unix_ms < *reset && *reset <= task.completed_at_unix_ms
            });
            if spans {
                flagged += 1;
                if spanning.len() < MAX_FLAGGED_IDS {
                    spanning.push(task.task_id.clone());
                }
            }
        }
        let completed = seen.len() as u64 - metered;
        Self {
            unit_label: window.unit.label(),
            partial: window.partial(),
            utilization: Ratio::of(window.observed, window.allowance),
            completed_tasks: completed,
            metered_tasks: metered,
            tasks_per_unit: Ratio::of(Some(completed), window.observed),
            tasks_spanning_reset: flagged,
            spanning_reset_task_ids: spanning,
            time_to_limit_ms: window
                .exhausted_at_unix_ms
                .map(|at| at.saturating_sub(window.start_unix_ms)),
            local: (stored.basis == AccountBasis::Local).then(|| LocalCompute::of(window)),
            metered_helpers: helpers,
            active: stored.active,
            earlier_revisions: stored.earlier,
        }
    }
}

/// What an accepted submission did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Imported {
    /// False for a repeat of a stored revision, which changes nothing.
    pub stored: bool,
    /// Higher than the submitted revision when that one arrived late.
    pub active_revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportError {
    /// The revision was used for another body.
    Revision,
    TooManyRevisions,
    /// Another window of this connection, source and unit covers some of it.
    Overlap,
    Store(StoreError),
}

impl From<StoreError> for ImportError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowFilter {
    pub connection: Option<String>,
    pub source_id: Option<String>,
    pub unit: Option<String>,
    /// Window starts from `from` up to, not including, `to`.
    pub from: Option<u64>,
    pub to: Option<u64>,
}

/// The stored windows. Every read and write names the project.
#[derive(Clone)]
pub struct Allowances {
    store: Arc<SqliteStore>,
}

impl Allowances {
    pub fn new(store: Arc<SqliteStore>) -> Self {
        Self { store }
    }

    /// Stores a revision once. The caller has checked that the connection is
    /// the project's and that [`Window::validate`] passes for `basis`.
    pub async fn import(
        &self,
        clock: &dyn Clock,
        project: ProjectId,
        principal: PrincipalId,
        basis: AccountBasis,
        window: Window,
    ) -> Result<Imported, ImportError> {
        let at = clock.now().map_err(|_| StoreError::Unavailable)?.unix_ms;
        let at = i64::try_from(at).map_err(|_| StoreError::Unavailable)?;
        self.store
            .write(move |c| {
                Box::pin(async move { import(c, &project, &principal, basis, &window, at).await })
            })
            .await
    }

    /// Active windows, latest start first.
    pub async fn page(
        &self,
        project: &ProjectId,
        filter: &WindowFilter,
        after: Option<&Position>,
        limit: u32,
    ) -> Result<Page<Stored>, StoreError> {
        let number = |n: u64| i64::try_from(n).map_err(|_| StoreError::Conflict);
        let (at, last) = match after {
            Some(position) => (number(position.created_at_unix_ms)?, position.id.clone()),
            None => (i64::MAX, "\u{10ffff}".into()),
        };
        let mut snapshot = self.store.reader().begin().await.map_err(store_error)?;
        let rows = sqlx::query(
            "SELECT connection, source_id, window_id, basis, starts_at, \
             connection || '/' || source_id || '/' || window_id AS name \
             FROM allowance_active WHERE project_id = ?1 \
             AND (starts_at < ?2 OR (starts_at = ?2 AND name < ?3)) \
             AND (?4 IS NULL OR connection = ?4) AND (?5 IS NULL OR source_id = ?5) \
             AND (?6 IS NULL OR unit = ?6) \
             AND (?7 IS NULL OR starts_at >= ?7) AND (?8 IS NULL OR starts_at < ?8) \
             ORDER BY starts_at DESC, name DESC LIMIT ?9",
        )
        .bind(project.as_str())
        .bind(at)
        .bind(last)
        .bind(filter.connection.as_deref())
        .bind(filter.source_id.as_deref())
        .bind(filter.unit.as_deref())
        .bind(filter.from.map(number).transpose()?)
        .bind(filter.to.map(number).transpose()?)
        .bind(i64::from(limit) + 1)
        .fetch_all(&mut *snapshot)
        .await
        .map_err(store_error)?;

        let mut items = Vec::new();
        let mut next = None;
        for row in rows.iter().take(limit as usize) {
            let text =
                |column| -> Result<String, StoreError> { row.try_get(column).map_err(store_error) };
            let id = WindowId {
                connection: text("connection")?,
                source_id: text("source_id")?,
                window_id: text("window_id")?,
            };
            let basis = match text("basis")?.as_str() {
                "subscription" => AccountBasis::Subscription,
                "local" => AccountBasis::Local,
                _ => return Err(StoreError::Unavailable),
            };
            let mut earlier = revisions(&mut snapshot, project, &id).await?;
            let active = earlier.pop().ok_or(StoreError::Unavailable)?;
            let resets = resets(&mut snapshot, project, &id).await?;
            let start: i64 = row.try_get("starts_at").map_err(store_error)?;
            next = Some(Position {
                created_at_unix_ms: u64::try_from(start).map_err(|_| StoreError::Unavailable)?,
                id: text("name")?,
            });
            items.push(Stored {
                basis,
                active,
                earlier,
                resets,
            });
        }
        let next = next.filter(|_| rows.len() > items.len());
        Ok(Page { items, next })
    }
}

fn parse(body: &str) -> Result<Window, StoreError> {
    serde_json::from_str(body).map_err(|_| StoreError::Unavailable)
}

/// Every revision of a window, oldest first.
async fn revisions(
    c: &mut SqliteConnection,
    project: &ProjectId,
    id: &WindowId,
) -> Result<Vec<Revision>, StoreError> {
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT body, principal_id, recorded_at FROM allowance_windows WHERE project_id = ?1 \
         AND connection = ?2 AND source_id = ?3 AND window_id = ?4 ORDER BY revision",
    )
    .bind(project.as_str())
    .bind(&id.connection)
    .bind(&id.source_id)
    .bind(&id.window_id)
    .fetch_all(c)
    .await
    .map_err(store_error)?;
    rows.into_iter()
        .map(|(body, recorded_by, at)| {
            Ok(Revision {
                recorded_at_unix_ms: u64::try_from(at).map_err(|_| StoreError::Unavailable)?,
                recorded_by,
                window: parse(&body)?,
            })
        })
        .collect()
}

async fn resets(
    c: &mut SqliteConnection,
    project: &ProjectId,
    id: &WindowId,
) -> Result<BTreeSet<u64>, StoreError> {
    let bodies: Vec<String> = sqlx::query_scalar(
        "SELECT body FROM allowance_active \
         WHERE project_id = ?1 AND connection = ?2 AND source_id = ?3",
    )
    .bind(project.as_str())
    .bind(&id.connection)
    .bind(&id.source_id)
    .fetch_all(c)
    .await
    .map_err(store_error)?;
    let windows = bodies
        .iter()
        .map(|body| parse(body))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(windows.iter().filter_map(|w| w.reset_at_unix_ms).collect())
}

async fn import(
    c: &mut SqliteConnection,
    project: &ProjectId,
    principal: &PrincipalId,
    basis: AccountBasis,
    window: &Window,
    at: i64,
) -> Result<Imported, ImportError> {
    let number = |n: u64| i64::try_from(n).map_err(|_| StoreError::Conflict);
    let earlier = revisions(c, project, &window.id()).await?;
    let active = earlier.last().map_or(0, |r| r.window.revision);
    if let Some(same) = earlier
        .iter()
        .find(|r| r.window.revision == window.revision)
    {
        return if same.window == *window {
            Ok(Imported {
                stored: false,
                active_revision: active,
            })
        } else {
            Err(ImportError::Revision)
        };
    }
    if earlier.len() as u64 >= MAX_REVISIONS {
        return Err(ImportError::TooManyRevisions);
    }
    // A late older revision is kept for its provenance and covers nothing.
    if window.revision > active {
        let overlapping = sqlx::query(
            "SELECT 1 FROM allowance_active WHERE project_id = ?1 AND connection = ?2 \
             AND source_id = ?3 AND unit = ?4 AND window_id <> ?5 \
             AND starts_at < ?7 AND ends_at > ?6 LIMIT 1",
        )
        .bind(project.as_str())
        .bind(&window.connection)
        .bind(&window.source_id)
        .bind(window.unit.as_str())
        .bind(&window.window_id)
        .bind(number(window.start_unix_ms)?)
        .bind(number(window.end_unix_ms)?)
        .fetch_optional(&mut *c)
        .await
        .map_err(store_error)?;
        if overlapping.is_some() {
            return Err(ImportError::Overlap);
        }
    }
    let basis = match basis {
        AccountBasis::Subscription => "subscription",
        AccountBasis::Local => "local",
        // Refused by the table: metered use is the ledger's.
        AccountBasis::Metered => "metered",
    };
    sqlx::query(
        "INSERT INTO allowance_windows (project_id, connection, source_id, window_id, revision, \
         basis, unit, starts_at, ends_at, body, principal_id, recorded_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )
    .bind(project.as_str())
    .bind(&window.connection)
    .bind(&window.source_id)
    .bind(&window.window_id)
    .bind(number(window.revision)?)
    .bind(basis)
    .bind(window.unit.as_str())
    .bind(number(window.start_unix_ms)?)
    .bind(number(window.end_unix_ms)?)
    .bind(serde_json::to_string(window).map_err(|_| StoreError::Unavailable)?)
    .bind(principal.as_str())
    .bind(at)
    .execute(c)
    .await
    .map_err(store_error)?;
    Ok(Imported {
        stored: true,
        active_revision: active.max(window.revision),
    })
}
