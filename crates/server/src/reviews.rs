//! Blind review of comparison answers over the control API.
//!
//! These routes are for [`Gateway::control_routes`](crate::Gateway::control_routes).
//! The reviewer is the signed-in principal, never a name in a body or header.
//! Nothing sent back says which variant, model or job an answer came from.

use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Extension, Path, State},
    http::header,
    response::IntoResponse,
    routing::{get, post},
};
use zipthink_core::{ErrorCode, Scope, TraceId, run::Operation};
use zipthink_eval::jobs::{Jobs, ReviewError, ReviewSubmission, Reviewed};

use crate::{
    auth::{Client, Identity},
    error::LocalError,
};

const MAX_BODY_BYTES: usize = 32 * 1024;

/// `GET /reviews` and `POST /reviews/{id}`.
pub fn reviews_routes(jobs: Arc<Jobs>) -> Router {
    Router::new()
        .route("/reviews", get(list))
        .route("/reviews/{id}", post(submit))
        .with_state(jobs)
}

/// The signed-in browser reviews; the project API key does not.
fn scope(identity: Identity) -> Scope {
    let operations = match identity.client {
        Client::Browser { .. } => [Operation::Review].into(),
        Client::Native => Default::default(),
    };
    Scope {
        principal: identity.principal,
        project: identity.project,
        operations,
    }
}

fn refuse(error: ReviewError, request: &TraceId) -> LocalError {
    let local = |code| LocalError::new(code, request);
    match error {
        ReviewError::Denied => local(ErrorCode::Denied),
        ReviewError::NotFound => local(ErrorCode::NotFound),
        ReviewError::Conflict => local(ErrorCode::Conflict).with_field("version", "stale"),
        ReviewError::Invalid { field, reason } => {
            local(ErrorCode::Unsupported).with_field(field, reason)
        }
        ReviewError::Store => local(ErrorCode::StoreUnavailable),
    }
}

async fn list(
    State(jobs): State<Arc<Jobs>>,
    Extension(trace): Extension<TraceId>,
    Extension(identity): Extension<Identity>,
) -> Result<impl IntoResponse, LocalError> {
    let queue = jobs.review_queue(&scope(identity)).await;
    let queue = queue.map_err(|e| refuse(e, &trace))?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(queue)))
}

async fn submit(
    State(jobs): State<Arc<Jobs>>,
    Extension(trace): Extension<TraceId>,
    Extension(identity): Extension<Identity>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<Reviewed>, LocalError> {
    if body.len() > MAX_BODY_BYTES {
        return Err(LocalError::new(ErrorCode::TooLarge, &trace));
    }
    let submission: ReviewSubmission = serde_json::from_slice(&body).map_err(|_| {
        LocalError::new(ErrorCode::MalformedRequest, &trace).with_field("body", "not_a_review")
    })?;
    let done = jobs.submit_review(&scope(identity), &id, submission).await;
    Ok(Json(done.map_err(|e| refuse(e, &trace))?))
}
