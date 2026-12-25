//! `POST /preview`: the planner of `zipthink-engine` over HTTP.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Extension, State},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{json, value::RawValue};
use zipthink_core::{ErrorCode, NativeEnvelope, Protocol, TraceId};
use zipthink_engine::{Controls, Overrides, POLICY};

use crate::{auth::Identity, error::LocalError, policies::refusal};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asked<'a> {
    /// The native body, kept byte for byte.
    #[serde(borrow)]
    request: &'a RawValue,
    #[serde(default)]
    options: Overrides,
}

/// `POST /preview`. An error names the field and never holds its value.
/// `options.policy_revision` plans with a stored revision of `options.policy`,
/// for a caller who may manage policies.
pub(crate) async fn preview(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    body: Bytes,
) -> Result<Response, LocalError> {
    let malformed = |field: &str, reason| {
        LocalError::new(ErrorCode::MalformedRequest, &trace).with_field(field, reason)
    };
    let asked: Asked<'_> =
        serde_json::from_slice(&body).map_err(|_| malformed("body", "not_a_preview"))?;
    let native = NativeEnvelope::parse(
        Protocol::AnthropicMessages,
        asked.request.get().as_bytes().to_vec(),
    )
    .map_err(|_| malformed("request", "not_a_json_object_with_unique_keys"))?;
    let named = asked.options.policy.as_deref();
    let base = match &asked.options.policy_revision {
        None => controls.base(named).map_err(|(code, reason)| {
            LocalError::new(code, &trace).with_field(POLICY.option, reason)
        })?,
        Some(revision) => {
            let policies = controls.manage(&identity.caller(), &trace)?;
            let id = named.ok_or_else(|| malformed(POLICY.option, "required"))?;
            match policies.stored(id, revision).await {
                Ok(policy) => policy,
                Err(refused) => return Ok(refusal(&trace, refused)),
            }
        }
    };
    let policy = asked
        .options
        .apply(&base)
        .map_err(|(name, reason)| malformed(name.option, reason))?;
    let plan = controls.plan(native, policy, None).await;
    let plan = plan.ok_or_else(|| LocalError::new(ErrorCode::Internal, &trace))?;
    Ok(Json(json!(plan)).into_response())
}
