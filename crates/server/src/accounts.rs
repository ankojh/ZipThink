//! Local CLI account routes under `/zipthink/v1/accounts`.
//!
//! Browser-session only, mounted via [`Gateway::local_browser_routes`] so they
//! are never exposed in remote mode. Every response sets `Cache-Control: no-store`.
//! No URL, authorization code, token, email or raw CLI output is ever logged.

use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde::Deserialize;
use zipthink_accounts::{AccountError, Accounts, LoginMethod, ProviderId};
use zipthink_core::{ErrorCode, TraceId};

use crate::{
    auth::{Client, Identity},
    error::LocalError,
};

/// Routes relative to `/zipthink/v1` for [`Gateway::local_browser_routes`](crate::Gateway::local_browser_routes).
pub fn accounts_routes(accounts: Accounts) -> Router {
    Router::new()
        .route("/accounts", get(list_accounts))
        .route(
            "/accounts/{id}/login",
            post(start_login).delete(cancel_login),
        )
        .route("/accounts/{id}/login/code", post(submit_code))
        .route("/accounts/{id}", delete(logout))
        .with_state(accounts)
}

fn require_browser(identity: &Identity, trace: &TraceId) -> Result<(), LocalError> {
    if matches!(identity.client, Client::Browser { .. }) {
        Ok(())
    } else {
        Err(LocalError::new(ErrorCode::Denied, trace).with_field("session", "browser_only"))
    }
}

fn parse_provider(id: &str, trace: &TraceId) -> Result<ProviderId, LocalError> {
    ProviderId::parse(id).ok_or_else(|| LocalError::new(ErrorCode::NotFound, trace))
}

fn map_error(error: AccountError, trace: &TraceId) -> LocalError {
    match error {
        AccountError::Blocked => {
            LocalError::new(ErrorCode::Denied, trace).with_field("account", "blocked")
        }
        AccountError::NotInstalled => {
            LocalError::new(ErrorCode::Conflict, trace).with_field("account", "not_installed")
        }
        AccountError::UnsupportedMethod => {
            LocalError::new(ErrorCode::MalformedRequest, trace).with_field("method", "unsupported")
        }
        AccountError::InvalidCode => {
            LocalError::new(ErrorCode::MalformedRequest, trace).with_field("code", "invalid")
        }
        AccountError::NoActiveLogin => {
            LocalError::new(ErrorCode::Conflict, trace).with_field("login_id", "not_active")
        }
        // Never 401 here: 401 tells the browser client that its ZipThink session ended.
        AccountError::CodeRejected => {
            LocalError::new(ErrorCode::MalformedRequest, trace).with_field("code", "rejected")
        }
        AccountError::UnexpectedHost => {
            LocalError::new(ErrorCode::UpstreamRejected, trace).with_field("url", "unexpected_host")
        }
        AccountError::TimedOut => {
            LocalError::new(ErrorCode::Deadline, trace).with_field("account", "timed_out")
        }
        AccountError::ProcessFailed => LocalError::new(ErrorCode::UpstreamUnavailable, trace)
            .with_field("account", "process_failed"),
    }
}

fn no_store_json(body: serde_json::Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn no_store_empty() -> Response {
    (
        StatusCode::NO_CONTENT,
        [(header::CACHE_CONTROL, "no-store")],
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginRequest {
    method: LoginMethod,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CodeRequest {
    login_id: String,
    code: String,
}

async fn list_accounts(
    State(accounts): State<Accounts>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
) -> Result<Response, LocalError> {
    require_browser(&identity, &trace)?;
    let list = accounts.list().await;
    let body = serde_json::json!({ "accounts": list });
    Ok(no_store_json(body))
}

async fn start_login(
    State(accounts): State<Accounts>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    body: Result<Json<LoginRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, LocalError> {
    require_browser(&identity, &trace)?;
    let provider = parse_provider(&id, &trace)?;
    let Json(req) = body.map_err(|_| {
        LocalError::new(ErrorCode::MalformedRequest, &trace).with_field("method", "invalid")
    })?;
    let started = accounts
        .start_login(provider, req.method)
        .await
        .map_err(|err| map_error(err, &trace))?;
    Ok(no_store_json(serde_json::json!({
        "login_id": started.login_id,
        "url": started.url,
        "user_code": started.user_code,
    })))
}

async fn submit_code(
    State(accounts): State<Accounts>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    body: Result<Json<CodeRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, LocalError> {
    require_browser(&identity, &trace)?;
    let provider = parse_provider(&id, &trace)?;
    let Json(req) = body.map_err(|_| {
        LocalError::new(ErrorCode::MalformedRequest, &trace).with_field("body", "invalid")
    })?;
    accounts
        .submit_code(provider, &req.login_id, &req.code)
        .await
        .map_err(|err| map_error(err, &trace))?;
    Ok(no_store_empty())
}

async fn cancel_login(
    State(accounts): State<Accounts>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
) -> Result<Response, LocalError> {
    require_browser(&identity, &trace)?;
    let provider = parse_provider(&id, &trace)?;
    accounts
        .cancel_login(provider)
        .await
        .map_err(|err| map_error(err, &trace))?;
    Ok(no_store_empty())
}

async fn logout(
    State(accounts): State<Accounts>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
) -> Result<Response, LocalError> {
    require_browser(&identity, &trace)?;
    let provider = parse_provider(&id, &trace)?;
    accounts
        .logout(provider)
        .await
        .map_err(|err| map_error(err, &trace))?;
    Ok(no_store_empty())
}
