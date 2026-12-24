//! `GET` and `POST /allowances`: observed subscription and local windows.
//!
//! Like history, these are for the signed-in browser only and every write
//! carries its CSRF token. The project comes from the sign-in; a connection or
//! window of another project reads as a missing one. Nothing is fetched from a
//! provider, and nothing here can allow a paid call.

use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Router,
    body::Bytes,
    extract::{Extension, State},
    http::Uri,
    response::Response,
    routing::get,
};
use zipthink_accounting::allowance::{
    AccountBasis, Allowances, ImportError, Window, WindowFilter, WindowReport,
};
use zipthink_core::{Clock, ErrorCode, InstallationConfig, ProjectId, Scope, TraceId};
use zipthink_store::{History, SqliteStore};

use crate::{
    auth::{Client, Identity},
    error::LocalError,
    traces::{Query, json, unavailable},
};

const MAX_BODY_BYTES: usize = 4096;

#[derive(Clone)]
struct Api {
    project: ProjectId,
    connections: Arc<BTreeMap<String, AccountBasis>>,
    store: Option<Arc<SqliteStore>>,
    clock: Arc<dyn Clock>,
    cursor_key: [u8; 32],
}

/// The routes, for [`Gateway::control_routes`](crate::Gateway::control_routes).
/// Without a store both report that there is no history. `None` if the OS
/// cannot supply randomness.
pub fn allowance_routes(
    config: &InstallationConfig,
    store: Option<Arc<SqliteStore>>,
    clock: Arc<dyn Clock>,
) -> Option<Router> {
    let mut cursor_key = [0; 32];
    getrandom::fill(&mut cursor_key).ok()?;
    let state = Api {
        project: config.project.clone(),
        connections: Arc::new(
            config
                .connections
                .iter()
                .map(|c| (c.alias.as_str().to_owned(), c.accounting))
                .collect(),
        ),
        store,
        clock,
        cursor_key,
    };
    Some(
        Router::new()
            .route("/allowances", get(list).post(submit))
            .with_state(state),
    )
}

impl Api {
    fn open(
        &self,
        identity: Identity,
        request: &TraceId,
    ) -> Result<(Scope, &Arc<SqliteStore>), LocalError> {
        if !matches!(identity.client, Client::Browser { .. }) {
            return Err(LocalError::new(ErrorCode::Denied, request));
        }
        let store = self.store.as_ref().ok_or_else(|| {
            LocalError::new(ErrorCode::Unsupported, request)
                .with_field("storage", "history_requires_metadata_or_capture_storage")
        })?;
        let scope = Scope {
            principal: identity.principal,
            project: identity.project,
            operations: Default::default(),
        };
        Ok((scope, store))
    }
}

async fn submit(
    State(state): State<Api>,
    Extension(request): Extension<TraceId>,
    identity: Identity,
    body: Bytes,
) -> Result<Response, LocalError> {
    let (scope, store) = state.open(identity, &request)?;
    let refuse = |code, field, reason| LocalError::new(code, &request).with_field(field, reason);
    // Unknown keys are refused, so no credential or claim of access gets in.
    let window: Window = Some(body)
        .filter(|body| body.len() <= MAX_BODY_BYTES)
        .and_then(|body| serde_json::from_slice(&body).ok())
        .ok_or_else(|| refuse(ErrorCode::MalformedRequest, "body", "not_a_window"))?;
    let basis = state
        .connections
        .get(&window.connection)
        .copied()
        .filter(|_| scope.project == state.project)
        .ok_or_else(|| refuse(ErrorCode::NotFound, "connection", "unknown_connection"))?;
    if basis == AccountBasis::Metered {
        return Err(refuse(
            ErrorCode::Unsupported,
            "connection",
            "metered_use_is_measured_by_the_ledger",
        ));
    }
    window
        .validate(basis)
        .map_err(|(field, reason)| refuse(ErrorCode::MalformedRequest, field, reason))?;
    let imported = Allowances::new(store.clone())
        .import(&*state.clock, scope.project, scope.principal, basis, window)
        .await
        .map_err(|error| match error {
            ImportError::Revision => {
                refuse(ErrorCode::Conflict, "revision", "used_for_another_body")
            }
            ImportError::TooManyRevisions => {
                refuse(ErrorCode::Conflict, "revision", "too_many_revisions")
            }
            ImportError::Overlap => refuse(
                ErrorCode::Conflict,
                "start_unix_ms",
                "overlaps_another_window",
            ),
            ImportError::Store(_) => unavailable(&request),
        })?;
    Ok(json(imported))
}

async fn list(
    State(state): State<Api>,
    Extension(request): Extension<TraceId>,
    identity: Identity,
    uri: Uri,
) -> Result<Response, LocalError> {
    let (scope, store) = state.open(identity, &request)?;
    let names = ["connection", "source", "unit", "from", "to"];
    let query = Query::parse(&uri, &names, &request)?;
    let text = |name| query.read(name, |v| Some(v.to_owned()));
    let filter = WindowFilter {
        connection: text("connection")?,
        source_id: text("source")?,
        unit: text("unit")?,
        from: query.time("from")?,
        to: query.time("to")?,
    };
    let after = query.after(&state.cursor_key, "allowances", &scope)?;
    let page = Allowances::new(store.clone())
        .page(&scope.project, &filter, after.as_ref(), query.limit()?)
        .await
        .map_err(|_| unavailable(&request))?;
    let history = History::of(store);
    let (mut subscription, mut local) = (Vec::new(), Vec::new());
    for stored in page.items {
        let window = &stored.active.window;
        let (from, to) = (window.start_unix_ms, window.covered_until());
        let completions = history
            .completions(&scope.project, from, to)
            .await
            .map_err(|_| unavailable(&request))?;
        let helpers = history
            .helper_costs(&scope.project, from, to)
            .await
            .map_err(|_| unavailable(&request))?;
        let section = match stored.basis {
            AccountBasis::Local => &mut local,
            _ => &mut subscription,
        };
        section.push(WindowReport::new(stored, &completions, helpers));
    }
    let next_cursor = query.cursor(&state.cursor_key, "allowances", &scope, page.next);
    Ok(json(serde_json::json!({
        "subscription": subscription,
        "local": local,
        // No record says which connection did a task.
        "task_scope": "project",
        "next_cursor": next_cursor,
    })))
}
