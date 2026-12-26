//! The service behind ZipThink's native routes, without a protocol server: the
//! one send path, its dialects, the request controls, the planner and the
//! workload policies. `zipthink-server` puts it behind HTTP and `zipthink-sdk`
//! calls it in process.
//!
//! Who is calling is the front end's to establish. It passes a [`Caller`] it
//! has authenticated.

mod changes;
mod chat;
mod controls;
mod dialect;
mod messages;
mod policies;
mod preview;
mod promotion;
mod relay;
mod responses;

use zipthink_core::{PrincipalId, ProjectId};

pub use changes::block_path;
pub use controls::{Bypass, Controls, ControlsParts, Name, Overrides, POLICY};
pub use messages::{
    Accepted, BROWSER_PRINCIPAL, Keyed, MESSAGES_PATH, Messages, MessagesParts, SESSION_HEADER,
    TASK_HEADER, Unsent,
};
pub use policies::{
    Change as PolicyChange, Policies, Refused as PolicyRefused, invalid, policy_id, reason_code,
};
pub use preview::{
    AllowableChanges, CandidateRoute, Change, MAX_PLANNED_BYTES, Plan, PlanInput, Planner,
    Projection, ProtectedCounts, Revisions, Span,
};
pub use promotion::{
    Admitted as PromotionAdmitted, Ask as PromotionAsk, Cohort, Declined, LiveRoute, Promotion,
    Promotions, Sample, adapter_revision,
};
pub use relay::{Body, Cut, Reply};
pub use zipthink_providers::CancellationToken;

/// The authenticated principal and project that a call is made for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub principal: PrincipalId,
    pub project: ProjectId,
}
