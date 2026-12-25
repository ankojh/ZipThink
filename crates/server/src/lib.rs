//! The loopback gateway: listener, request checks and authentication.
//!
//! Build a [`Gateway`] from an [`Authenticator`], add routes, [`bind`] a
//! loopback address and [`Gateway::serve`] until [`Shutdown`] is triggered.
//! Every request passes these checks before a handler runs: trace ID, exact
//! `Host` and `Origin`, one identity, and the body size limit.

mod allowances;
mod assets;
mod auth;
mod changes;
mod chat;
mod compare;
mod connections;
mod controls;
mod dialect;
mod error;
mod listener;
mod messages;
mod playground;
mod policies;
mod preview;
mod privacy;
mod relay;
mod reports;
mod responses;
mod reviews;
mod router;
mod traces;

pub use allowances::allowance_routes;
pub use assets::asset_routes;
pub use auth::{
    Authenticator, CSRF_HEADER, Client, Identity, LoginCode, ProjectKeyError, SESSION_TTL,
};
pub use chat::{CHAT_PATH, chat_routes};
pub use compare::compare_routes;
pub use connections::connection_routes;
pub use controls::{Bypass, Controls, ControlsParts, control_api};
pub use error::LocalError;
pub use listener::{Listener, Shutdown, SystemClock, bind};
pub use messages::{
    MAX_CONCURRENT_CALLS, MESSAGES_BODY_LIMIT, MESSAGES_PATH, Messages, MessagesParts,
    SESSION_HEADER, TASK_HEADER, messages_routes,
};
pub use playground::{Playground, PlaygroundParts, SelectedTarget, playground_routes};
pub use policies::{DenyAll, Gate, GateAsk, Policies};
pub use preview::{
    AllowableChanges, CandidateRoute, Change, MAX_PLANNED_BYTES, Plan, PlanInput, Planner,
    Projection, ProtectedCounts, Revisions, Span,
};
pub use privacy::{content_routes, privacy_routes};
pub use reports::reports_routes;
pub use responses::{RESPONSES_PATH, responses_routes};
pub use reviews::reviews_routes;
pub use router::{Access, Gateway, MAX_REQUEST_BYTES, TRACE_HEADER};
pub use traces::{MAX_PAGE_LIMIT, trace_routes};
