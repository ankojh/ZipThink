//! Deleting captured content over the control API.

use std::{collections::BTreeSet, sync::Arc};

use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    http::header,
    response::{IntoResponse, Response},
    routing::delete,
};
use zipthink_core::{ErrorCode, Scope, TraceId, run::Operation};
use zipthink_store::{ContentError, ContentStore};

use crate::{
    auth::{Client, Identity},
    changes,
    error::LocalError,
};

/// `DELETE` and `GET /zipthink/v1/traces/{id}/content`, for
/// [`Gateway::control_routes`](crate::Gateway::control_routes), which
/// authenticates them. `{id}` is a trace ID.
pub fn content_routes(content: Arc<ContentStore>) -> Router {
    let view = changes::view_routes(content.clone()).unwrap_or_default();
    Router::new()
        .route("/traces/{id}/content", delete(delete_content))
        .with_state(content)
        .merge(view)
}

/// Only the signed-in browser manages content.
fn scope(identity: Identity) -> Scope {
    let operations = match identity.client {
        Client::Browser { .. } => BTreeSet::from([Operation::DeleteContent]),
        Client::Native => BTreeSet::new(),
    };
    Scope {
        principal: identity.principal,
        project: identity.project,
        operations,
    }
}

async fn delete_content(
    State(content): State<Arc<ContentStore>>,
    Extension(request): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
) -> Result<Response, LocalError> {
    let missing = || LocalError::new(ErrorCode::NotFound, &request);
    let trace = TraceId::new(id).map_err(|_| missing())?;
    let pending = content
        .delete_trace(&scope(identity), &trace)
        .await
        .map_err(|error| match error {
            ContentError::NotFound => missing(),
            _ => LocalError::new(ErrorCode::StoreUnavailable, &request),
        })?;
    // Backups are the operator's: this removes nothing from them.
    let body = serde_json::json!({
        "access": "denied",
        "cleanup_pending": pending,
        "backups": "not_purged",
    });
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}
