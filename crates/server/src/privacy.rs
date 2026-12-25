//! What is kept, and deleting captured content, over the control API.

use std::{collections::BTreeSet, sync::Arc};

use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use zipthink_core::{
    ErrorCode, InstallationConfig, ProjectId, Scope, TraceId, policy::Storage, run::Operation,
};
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

/// `GET /zipthink/v1/privacy`, for
/// [`Gateway::control_routes`](crate::Gateway::control_routes). `content` is
/// `None` without storage. The settings come from the configuration file, so
/// there is nothing to write; no key name or path is in the answer.
pub fn privacy_routes(config: &InstallationConfig, content: Option<Arc<ContentStore>>) -> Router {
    let kept = Kept {
        project: config.project.clone(),
        storage: config.effective_policy().policy().storage,
        content,
    };
    Router::new()
        .route("/privacy", get(settings))
        .with_state(Arc::new(kept))
}

struct Kept {
    project: ProjectId,
    storage: Storage,
    content: Option<Arc<ContentStore>>,
}

async fn settings(
    State(kept): State<Arc<Kept>>,
    Extension(request): Extension<TraceId>,
    grant: Option<Extension<crate::access::Grant>>,
    identity: Identity,
) -> Result<Response, LocalError> {
    if identity.project != kept.project {
        return Err(LocalError::new(ErrorCode::NotFound, &request));
    }
    let ttl = kept.content.as_ref().and_then(|c| c.content_ttl());
    let pending = match &kept.content {
        None => 0,
        Some(content) => content
            .cleanup_pending(&kept.project)
            .await
            .map_err(|_| LocalError::new(ErrorCode::StoreUnavailable, &request))?,
    };
    let can_delete = kept.content.is_some()
        && grant.is_none_or(|Extension(g)| g.allows("DELETE", "/traces/{id}/content"))
        && scope(identity)
            .operations
            .contains(&Operation::DeleteContent);
    let body = serde_json::json!({
        "storage": match kept.storage {
            Storage::None => "none",
            Storage::Metadata => "metadata",
        },
        "capture": ttl.is_some(),
        "content_ttl_ms": ttl.map(|ttl| ttl.as_millis() as u64),
        "cleanup_pending": pending,
        "can_delete": can_delete,
    });
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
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
