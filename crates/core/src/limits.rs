//! Spending limits, the scopes they apply to and why paid work is refused.
//!
//! All limits are US dollars in [`Usd`] nanodollars. A project or job with no
//! configured limit permits no paid spend, as an unset `limits.max_spend_usd`
//! does. [`Limit::Unlimited`] must be chosen explicitly. A call whose bound is
//! zero is always permitted.

use std::fmt;

use crate::{
    error::{ErrorCode, RunError},
    id::{JobId, RunId, TraceId},
    policy::{Storage, Usd},
};

/// The currency of every limit. A charge in another one cannot be counted.
pub const LIMIT_CURRENCY: &str = "USD";

/// What a budget covers, always within one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimitScope {
    Project,
    Job(JobId),
    Run(RunId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// Paid and held amounts together stay at or below this.
    Cap(Usd),
    Unlimited,
}

impl Limit {
    /// The stricter of the two.
    #[must_use]
    pub fn tighter(self, other: Limit) -> Limit {
        match (self, other) {
            (Limit::Cap(a), Limit::Cap(b)) => Limit::Cap(a.min(b)),
            (Limit::Cap(a), Limit::Unlimited) => Limit::Cap(a),
            (Limit::Unlimited, other) => other,
        }
    }

    /// Whether a call bounded by `bound` may run where there is no durable
    /// ledger, as with `privacy.storage: none`. A cap above zero has to survive
    /// a restart, so paid work under it is refused there.
    pub fn without_ledger(self, bound: Usd) -> Result<(), Denial> {
        match self {
            _ if bound == Usd::default() => Ok(()),
            Limit::Unlimited => Ok(()),
            Limit::Cap(cap) if cap == Usd::default() => Err(Denial::OverCap(LimitScope::Project)),
            Limit::Cap(_) => Err(Denial::NoDurableLedger),
        }
    }

    /// Whether this limit can be enforced under the storage setting.
    pub fn enforceable(self, storage: Storage) -> bool {
        match self {
            Limit::Cap(cap) => storage != Storage::None || cap == Usd::default(),
            Limit::Unlimited => true,
        }
    }
}

/// Why paid work may not be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Denial {
    /// No safe upper bound exists for the call.
    Unbounded,
    /// The project or job has no limit configured.
    NotConfigured(LimitScope),
    /// The bound does not fit in what is left.
    OverCap(LimitScope),
    /// A charge contradicted its reservation; the scope waits for review.
    Frozen(LimitScope),
    /// The ledger could not record a charge, or does not match its journal.
    LedgerFrozen,
    /// The bound is not in [`LIMIT_CURRENCY`].
    Currency,
    /// The cap must survive a restart and there is no durable storage.
    NoDurableLedger,
}

impl Denial {
    fn reason(&self) -> &'static str {
        match self {
            Self::Unbounded => "unbounded_cost",
            Self::NotConfigured(_) => "limit_not_configured",
            Self::OverCap(_) => "over_cap",
            Self::Frozen(_) => "scope_frozen",
            Self::LedgerFrozen => "ledger_frozen",
            Self::Currency => "currency_mismatch",
            Self::NoDurableLedger => "no_durable_ledger",
        }
    }

    /// `budget_exceeded`, or `store_unavailable` for a frozen ledger. Nothing
    /// was sent.
    pub fn into_run_error(self, trace_id: TraceId) -> RunError {
        let code = match self {
            Self::LedgerFrozen => ErrorCode::StoreUnavailable,
            _ => ErrorCode::BudgetExceeded,
        };
        RunError::new(code, trace_id).with_field("budget", self.reason())
    }
}

impl fmt::Display for Denial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "paid work refused: {}", self.reason())
    }
}

impl std::error::Error for Denial {}

/// The totals of one scope. `paid`, `held` and `unresolved` never overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Balance {
    /// `None` when no limit is configured.
    pub limit: Option<Limit>,
    /// Settled charges.
    pub paid: Usd,
    /// Bounds of attempts still in progress.
    pub held: Usd,
    /// Bounds of attempts that may have been sent and have no known cost.
    pub unresolved: Usd,
    /// New paid sends are refused.
    pub frozen: bool,
}

impl Balance {
    /// `cap - paid - held - unresolved`, not below zero. Zero without a limit,
    /// `None` when unlimited.
    pub fn available(&self) -> Option<Usd> {
        let cap = match self.limit {
            Some(Limit::Unlimited) => return None,
            Some(Limit::Cap(cap)) => cap.nanos(),
            None => 0,
        };
        let used = [self.paid, self.held, self.unresolved]
            .iter()
            .fold(0u64, |sum, part| sum.saturating_add(part.nanos()));
        Usd::from_nanos(cap.saturating_sub(used))
    }
}
