//! The loopback gateway: listener, request checks and authentication.
//!
//! Build a [`Gateway`] from an [`Authenticator`], add routes, [`bind`] a
//! loopback address and [`Gateway::serve`] until [`Shutdown`] is triggered.
//! Every request passes these checks before a handler runs: trace ID, exact
//! `Host` and `Origin`, one identity, and the body size limit.

mod access;
mod accounts;
mod identity;
pub use identity::Remote;
mod allowances;
mod assets;
mod auth;
mod changes;
mod chat;
mod compare;
mod connections;
mod controls;
mod error;
mod listener;
mod metrics;
mod native;
mod playground;
mod policies;
mod promotions;
pub use promotions::promotion_routes;
mod preview;
mod privacy;
mod relay;
mod reports;
mod responses;
mod reviews;
mod router;
mod think;
mod traces;

pub use accounts::accounts_routes;
pub use allowances::allowance_routes;
pub use assets::{asset_digest, asset_routes, embedded_asset_routes};
pub use auth::{
    Authenticator, CSRF_HEADER, Client, Identity, LoginCode, ProjectKeyError, SESSION_TTL,
};
pub use chat::{CHAT_PATH, chat_routes};
pub use compare::compare_routes;
pub use connections::connection_routes;
pub use controls::control_api;
pub use error::LocalError;
pub use listener::{Listener, Shutdown, SystemClock, bind};
pub use metrics::{
    Alert, AlertChange, OperationSnapshot, Operations, OperationsParts, metrics_routes,
    operations_routes,
};
pub use native::NATIVE_BODY_LIMIT;
pub use playground::{Playground, PlaygroundParts, SelectedTarget, playground_routes};
pub use privacy::{content_routes, privacy_routes};
pub use reports::reports_routes;
pub use responses::responses_routes;
pub use reviews::reviews_routes;
pub use router::{Access, Gateway, MAX_REQUEST_BYTES, TRACE_HEADER};
pub use think::{
    EXPAND_INSTRUCTIONS, MAX_CONCURRENT_RUNS, MAX_PROMPT_BYTES, SHORTEN_INSTRUCTIONS,
    THINK_INSTRUCTIONS, think_routes,
};
pub use traces::{MAX_PAGE_LIMIT, trace_routes};
/// The service behind these routes, which `zipthink-engine` holds.
pub use zipthink_engine::{
    AllowableChanges, Bypass, CandidateRoute, Change, Controls, ControlsParts, LiveRoute,
    MAX_PLANNED_BYTES, NativeRoute, Plan, PlanInput, Planner, Policies, Projection, Promotions,
    ProtectedCounts, RESPONSES_PATH, Revisions, RouteParts, SESSION_HEADER, Span, TASK_HEADER,
};
