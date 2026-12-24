//! What each provider call used and what it cost. This crate has no HTTP, SQL
//! or runtime dependency: callers pass in usage bytes, rate sheet text and the
//! time.
//!
//! [`usage`] reads provider counters into a [`Measurement`]. [`pricing`] turns
//! one into a [`UsageV1`] charge under a pinned [`RateSheet`], or into an upper
//! bound to reserve before a dispatch. No money value is ever a float, and an
//! unknown price or counter is never zero.

pub mod pricing;
pub mod usage;

pub use pricing::{
    Category, Gap, Item, Limits, Query, RateRef, RateSheet, Receipt, Reconciliation, Reservation,
    SheetError, Subtotal, Sum, Unbounded, UsageV1, reconcile, sum,
};
pub use usage::{Attempts, Basis, Counters, Measurement, Problem, Tool};
