//! The `/policies` routes over the workload policies of `zipthink-engine`.

use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Extension, Path, State},
    http::{HeaderMap, Uri, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zipthink_core::{
    ErrorCode, EvidenceRef, FieldError, RunError, TraceId, policy::POLICY_VERSION,
};
use zipthink_engine::{
    Controls, Policies, PolicyChange as Change, PolicyRefused as Refused, invalid, policy_id,
    reason_code,
};

use crate::{auth::Identity, error::LocalError};

const MAX_CHANGE_BYTES: usize = 4096;

pub(crate) fn routes() -> Router<Arc<Controls>> {
    Router::new()
        .route("/policies", get(list))
        .route("/policies/{id}", get(show))
        .route("/policies/{id}/validate", post(validate))
        .route("/policies/{id}/revisions", post(create))
        .route("/policies/{id}/export", get(export))
        .route("/policies/{id}/activate", post(activate))
        .route("/policies/{id}/rollback", post(rollback))
}

pub(crate) fn refusal(trace: &TraceId, refused: Refused) -> Response {
    match refused {
        Refused::Invalid(code, field) => {
            LocalError(RunError::new(code, trace.clone()).with_rejected(field)).into_response()
        }
        Refused::Stale(active) => {
            let error =
                LocalError::new(ErrorCode::Conflict, trace).with_field("expected_active", "stale");
            let status = error.0.http_status();
            let body = Json(json!({ "error": error.0.safe(), "active": active }));
            let mut response = body.into_response();
            if let Ok(status) = status.try_into() {
                *response.status_mut() = status;
            }
            response
        }
        Refused::NotFound => LocalError::new(ErrorCode::NotFound, trace).into_response(),
        Refused::Store => LocalError::new(ErrorCode::StoreUnavailable, trace).into_response(),
    }
}

fn answer(trace: &TraceId, result: Result<Value, Refused>) -> Response {
    match result {
        Ok(value) => ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response(),
        Err(refused) => refusal(trace, refused),
    }
}

fn parameter(uri: &Uri, name: &str) -> Option<String> {
    form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

async fn list(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity.caller(), &trace)?;
    let result = async {
        #[derive(Serialize)]
        struct Listed {
            id: String,
            active: Option<String>,
            problem: Option<FieldError>,
        }
        let ids = policies.store.policy_ids(&policies.project).await?;
        let listed: Vec<Listed> = ids
            .into_iter()
            .map(|(id, active)| Listed {
                problem: policies.problem(&id),
                id,
                active,
            })
            .collect();
        Ok(json!({
            "version": POLICY_VERSION,
            "installation": policies.base.sources(),
            "policies": listed,
        }))
    };
    Ok(answer(&trace, result.await))
}

async fn show(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity.caller(), &trace)?;
    let result = async {
        policy_id(&id)?;
        let (store, project) = (&policies.store, &policies.project);
        let revisions = store.policy_revisions(project, &id).await?;
        if revisions.is_empty() {
            return Err(Refused::NotFound);
        }
        let history = store.policy_history(project, &id).await?;
        Ok(json!({
            "version": POLICY_VERSION,
            "id": id,
            "active": history.first().map(|event| &event.revision),
            "problem": policies.problem(&id),
            "revisions": revisions,
            "history": history,
        }))
    };
    Ok(answer(&trace, result.await))
}

async fn validate(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity.caller(), &trace)?;
    let result = policy_id(&id).and_then(|()| {
        let (document, effective) = policies.read(&headers, &body)?;
        Ok(json!({
            "revision": document.revision(),
            "effective_revision": effective.revision(),
            "needs_approval": Policies::needs_approval(&effective),
            "effective": effective.sources(),
            // Canonical, so that an imported file becomes the draft as read here.
            "document": serde_json::from_str::<Value>(&document.export()).ok(),
        }))
    });
    Ok(answer(&trace, result))
}

/// Stores a revision without activating it: a draft, or an import. With
/// `?expected_active=` (empty for none), a caller whose draft started from
/// another active revision is told so before anything is stored.
async fn create(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity.caller(), &trace)?;
    let result = async {
        policy_id(&id)?;
        let reason = reason_code(parameter(&uri, "reason_code").as_deref())?;
        let (document, effective) = policies.read(&headers, &body)?;
        let _held = policies.changes.lock().await;
        if let Some(expected) = parameter(&uri, "expected_active") {
            let current = policies.refresh(&id).await?.map(|p| p.revision);
            if current.as_deref().unwrap_or_default() != expected {
                return Err(Refused::Stale(current));
            }
        }
        let created = policies
            .create(&id, &document, reason, identity.principal)
            .await?;
        Ok(json!({
            "revision": document.revision(),
            "created": created,
            "effective_revision": effective.revision(),
        }))
    };
    Ok(answer(&trace, result.await))
}

/// The canonical document of `?revision=`, or of the active one.
async fn export(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    uri: Uri,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity.caller(), &trace)?;
    let result = async {
        policy_id(&id)?;
        let revision = match parameter(&uri, "revision") {
            Some(revision) => revision,
            None => {
                let active = policies.store.settled_policy(&policies.project, &id);
                active.await?.ok_or(Refused::NotFound)?.revision
            }
        };
        policies.document(&id, &revision).await
    };
    Ok(match result.await {
        Ok(document) => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            document,
        )
            .into_response(),
        Err(refused) => refusal(&trace, refused),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asked {
    revision: String,
    /// `null` means that nothing is active yet.
    expected_active: Option<String>,
    evidence_id: Option<String>,
    reason_code: Option<String>,
}

async fn activate(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity.caller(), &trace)?;
    Ok(apply(policies, trace, identity, id, body, false).await)
}

async fn rollback(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity.caller(), &trace)?;
    Ok(apply(policies, trace, identity, id, body, true).await)
}

async fn apply(
    policies: Arc<Policies>,
    trace: TraceId,
    identity: Identity,
    id: String,
    body: Bytes,
    rollback: bool,
) -> Response {
    let result = async {
        policy_id(&id)?;
        let asked: Asked = Some(body)
            .filter(|body| body.len() <= MAX_CHANGE_BYTES)
            .and_then(|body| serde_json::from_slice(&body).ok())
            .ok_or_else(|| invalid("body", "not_an_activation"))?;
        // Only a reference is kept: nothing else passes as one.
        let evidence = match asked.evidence_id {
            None => None,
            Some(given) => Some(
                EvidenceRef::new(given)
                    .ok()
                    .filter(|e| e.as_str().starts_with("evd_"))
                    .ok_or_else(|| invalid("evidence_id", "invalid_id"))?,
            ),
        };
        let change = Change {
            rollback,
            reason: reason_code(asked.reason_code.as_deref())?,
            revision: asked.revision,
            expected: asked.expected_active,
            evidence,
            actor: identity.principal,
        };
        let revision = change.revision.clone();
        // Runs to its end even if the caller goes away, so that the snapshot
        // and the record stay together.
        let changed = tokio::spawn(async move { policies.change(&id, change).await });
        let audit_id = changed.await.unwrap_or(Err(Refused::Store))?;
        Ok(json!({ "active": revision, "audit_id": audit_id }))
    };
    let result = result.await;
    answer(&trace, result)
}
