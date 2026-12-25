//! What a strategy would likely cost and take, the most it could cost, and
//! which one may run.
//!
//! Pure: callers pass in request bytes, the rate sheet, history and the time.
//! Nothing here opens a connection, reads a clock or writes a store, so a
//! preview cannot send anything.
//!
//! Three things are kept apart by type:
//! - [`ExpectedCost`] is a predicted range. It approves nothing.
//! - [`Exposure`] is the sum of the enforceable upper bounds of every stage
//!   that may run. Only it can be compared with a spend cap.
//! - Provider-reported usage stays in [`zipthink_accounting`]; nothing here
//!   returns it.

pub mod cache;
pub mod estimate;
pub mod select;

pub use cache::{CacheState, Original, PrefixMatch, WriteTtl};
pub use estimate::{
    Body, Calibration, Candidate, Confidence, CountCache, CountKey, Estimate, EstimateInput,
    ExpectedCost, Exposure, History, Probability, Range, Reason, Stage, StageEstimate, StageRole,
    Target, TokenCount, TokenMethod, estimate,
};
pub use select::{
    Approval, Benefit, Delivery, NoRoute, NoRouteKind, OutputContract, PrimaryReason, Purpose,
    Rejected, RequestFacts, Route, RouteCall, RoutePlan, RouteReason, RouteReasonKind,
    SelectedRoute, Snapshot, select,
};
