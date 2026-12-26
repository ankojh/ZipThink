//! The control routes: `POST /preview`, the emergency switch and the policies.

use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Extension, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use zipthink_core::{ErrorCode, ReasonCode, TraceId};
use zipthink_engine::{Bypass, Controls};

use crate::{auth::Identity, error::LocalError, policies, preview::preview};

const MAX_CHANGE_BYTES: usize = 4096;

/// `POST /preview`, `GET` and `PUT /bypass` and the `/policies` routes, for
/// [`Gateway::local_routes`](crate::Gateway::local_routes).
pub fn control_api(controls: Arc<Controls>) -> Router {
    Router::new()
        .route("/preview", post(preview))
        .route("/bypass", get(read).put(write))
        .merge(policies::routes())
        .with_state(controls)
}

fn answer(state: Bypass) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(state)).into_response()
}

async fn read(State(controls): State<Arc<Controls>>) -> Response {
    answer(controls.current().await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    enabled: bool,
    reason_code: String,
    /// The revision being replaced.
    revision: u64,
}

async fn write(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    body: Bytes,
) -> Result<Response, LocalError> {
    let refuse = |code, field, reason| LocalError::new(code, &trace).with_field(field, reason);
    if !controls.permits_bypass(&identity.caller()) {
        return Err(refuse(ErrorCode::Denied, "operation", "bypass_not_allowed"));
    }
    let change: Change = Some(body)
        .filter(|body| body.len() <= MAX_CHANGE_BYTES)
        .and_then(|body| serde_json::from_slice(&body).ok())
        .ok_or_else(|| refuse(ErrorCode::MalformedRequest, "body", "not_a_change"))?;
    let reason = ReasonCode::new(change.reason_code)
        .map_err(|_| refuse(ErrorCode::MalformedRequest, "reason_code", "invalid_value"))?;
    // Runs to its end even if the caller goes away, so that the switch and
    // the record stay together.
    let owned = controls.clone();
    let changed = tokio::spawn(async move {
        owned
            .change(change.revision, change.enabled, reason, identity.principal)
            .await
    });
    match changed.await.unwrap_or(Err(ErrorCode::Internal)) {
        Ok(state) => Ok(answer(state)),
        Err(ErrorCode::Conflict) => Err(refuse(ErrorCode::Conflict, "revision", "stale")),
        Err(code) => Err(LocalError::new(code, &trace)),
    }
}
