//! What each provider call used and what it cost, and what may still be spent.
//! This crate has no HTTP dependency. Pricing does no I/O: callers pass in usage
//! bytes, rate sheet text and the time.
//!
//! [`usage`] reads provider counters into a [`Measurement`]. [`pricing`] turns
//! one into a [`UsageV1`] charge under a pinned [`RateSheet`], or into an upper
//! bound to reserve before a dispatch. No money value is ever a float, and an
//! unknown price or counter is never zero.
//!
//! [`ledger`] holds those bounds against spending limits in SQLite and settles
//! them.
//!
//! [`allowance`] records what a subscription or local connection was observed
//! to use. It is never priced and never reaches the ledger.

pub mod allowance;
pub mod ledger;
pub mod pricing;
pub mod usage;

pub use allowance::{AccountBasis, Allowances, ImportError, Window, WindowId, WindowReport};
pub use ledger::{
    Charge, DispatchGate, Evidence, HoldState, Ledger, LedgerError, Reserve, Settlement,
};
pub use pricing::{
    Category, Gap, Item, Limits, Query, RateRef, RateSheet, Receipt, Reconciliation, Reservation,
    SheetError, Subtotal, Sum, Unbounded, UsageV1, reconcile, sum,
};
pub use usage::{Attempts, Basis, Counters, Measurement, Problem, Tool};
