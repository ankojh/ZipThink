//! Traces, tasks, sessions and task outcomes over the control API.
//!
//! These routes are for [`Gateway::control_routes`](crate::Gateway::control_routes),
//! so only the signed-in browser reaches them and every write carries its CSRF
//! token. The project API key is for sending model requests; like content
//! deletion, history and outcomes are not open to it. The project always comes
//! from the sign-in, so another project's ID reads as a missing one.

use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Extension, Path, State},
    http::{Uri, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use zipthink_core::{
    Clock, DeliveryState, ErrorCode, EvidenceRef, Fingerprint, IdempotencyKey, Scope, SessionId,
    SourceRef, TaskId, TaskOutcome, TraceId,
    events::{OutcomeKind, OutcomeWrite},
    run::Operation,
};
use zipthink_store::{History, OutcomeError, Page, Position, SqliteStore, TaskFilter, TraceFilter};

use crate::{
    auth::{Client, Identity},
    error::LocalError,
};

const DEFAULT_LIMIT: u32 = 25;
/// A larger `limit` is lowered to this.
pub const MAX_PAGE_LIMIT: u32 = 100;
const MAX_QUERY_BYTES: usize = 2048;
const MAX_OUTCOME_BYTES: usize = 4096;

#[derive(Clone)]
struct Traces {
    /// `None` when nothing is stored.
    store: Option<Arc<SqliteStore>>,
    clock: Arc<dyn Clock>,
    /// Signs cursors. A new one is made at each start, which ends old cursors.
    cursor_key: [u8; 32],
}

/// `GET /sessions`, `/tasks`, `/traces` and `/traces/{id}` and
/// `POST /tasks/{id}/outcomes`. Without a store every one reports that there is
/// no history, rather than an empty one. `None` if the OS cannot supply
/// randomness.
pub fn trace_routes(store: Option<Arc<SqliteStore>>, clock: Arc<dyn Clock>) -> Option<Router> {
    let mut cursor_key = [0; 32];
    getrandom::fill(&mut cursor_key).ok()?;
    let state = Traces {
        store,
        clock,
        cursor_key,
    };
    Some(
        Router::new()
            .route("/sessions", get(sessions))
            .route("/tasks", get(tasks))
            .route("/tasks/{id}/outcomes", post(record_outcome))
            .route("/traces", get(traces))
            .route("/traces/{id}", get(trace))
            .with_state(state),
    )
}

/// The signed-in browser reads history and records outcomes.
fn scope(identity: Identity) -> Scope {
    let operations = match identity.client {
        Client::Browser { .. } => [Operation::ReadTraces, Operation::RecordOutcome].into(),
        Client::Native => Default::default(),
    };
    Scope {
        principal: identity.principal,
        project: identity.project,
        operations,
    }
}

impl Traces {
    /// The caller's scope and the store, if the caller may do `operation`.
    fn open(
        &self,
        identity: Identity,
        operation: Operation,
        request: &TraceId,
    ) -> Result<(Scope, &Arc<SqliteStore>), LocalError> {
        let scope = scope(identity);
        if !scope.allows(operation) {
            return Err(LocalError::new(ErrorCode::Denied, request));
        }
        let store = self.store.as_ref().ok_or_else(|| {
            LocalError::new(ErrorCode::Unsupported, request)
                .with_field("storage", "history_requires_metadata_or_capture_storage")
        })?;
        Ok((scope, store))
    }
}

/// The query of a list, with each value read at most once.
pub(crate) struct Query<'a> {
    request: &'a TraceId,
    values: BTreeMap<String, String>,
}

impl<'a> Query<'a> {
    pub(crate) fn parse(
        uri: &Uri,
        allowed: &[&str],
        request: &'a TraceId,
    ) -> Result<Self, LocalError> {
        let mut query = Self {
            request,
            values: BTreeMap::new(),
        };
        let text = uri.query().unwrap_or("");
        if text.len() > MAX_QUERY_BYTES {
            return Err(query.refuse("query", "too_long"));
        }
        for (name, value) in form_urlencoded::parse(text.as_bytes()) {
            if !allowed.contains(&&*name) && name != "limit" && name != "cursor" {
                return Err(query.refuse("query", "unknown_parameter"));
            }
            if value.is_empty() || query.values.insert(name.into(), value.into()).is_some() {
                return Err(query.refuse("query", "empty_or_repeated_parameter"));
            }
        }
        Ok(query)
    }

    pub(crate) fn refuse(&self, field: &str, reason: &'static str) -> LocalError {
        LocalError::new(ErrorCode::MalformedRequest, self.request).with_field(field, reason)
    }

    pub(crate) fn read<T>(
        &self,
        name: &str,
        parse: impl FnOnce(&str) -> Option<T>,
    ) -> Result<Option<T>, LocalError> {
        self.values
            .get(name)
            .map(|value| parse(value).ok_or_else(|| self.refuse(name, "invalid")))
            .transpose()
    }

    pub(crate) fn time(&self, name: &str) -> Result<Option<u64>, LocalError> {
        self.read(name, |v| {
            v.parse().ok().filter(|v| i64::try_from(*v).is_ok())
        })
    }

    fn outcome(&self) -> Result<Option<TaskOutcome>, LocalError> {
        self.read("outcome", word)
    }

    pub(crate) fn limit(&self) -> Result<u32, LocalError> {
        let limit = self.read("limit", |v| v.parse::<u64>().ok().filter(|v| *v > 0))?;
        Ok(limit.map_or(DEFAULT_LIMIT, |v| v.min(u64::from(MAX_PAGE_LIMIT)) as u32))
    }

    /// Ties a position to the list, the caller, the project and the filters.
    fn signature(&self, key: &[u8; 32], list: &str, scope: &Scope, position: &str) -> [u8; 32] {
        let mut parts: Vec<&[u8]> = vec![
            key,
            list.as_bytes(),
            scope.principal.as_str().as_bytes(),
            scope.project.as_str().as_bytes(),
        ];
        for (name, value) in &self.values {
            if name != "limit" && name != "cursor" {
                parts.extend([name.as_bytes(), value.as_bytes()]);
            }
        }
        parts.extend([b"position".as_slice(), position.as_bytes()]);
        *Fingerprint::of(&parts).as_bytes()
    }

    pub(crate) fn after(
        &self,
        key: &[u8; 32],
        list: &str,
        scope: &Scope,
    ) -> Result<Option<Position>, LocalError> {
        self.read("cursor", |cursor| {
            let (position, signature) = cursor.split_once('.')?;
            let position = String::from_utf8(unhex(position)?).ok()?;
            let expected = self.signature(key, list, scope, &position);
            if !bool::from(unhex(signature)?.ct_eq(&expected)) {
                return None;
            }
            let (at, id) = position.split_once('/')?;
            Some(Position {
                created_at_unix_ms: at.parse().ok()?,
                id: id.into(),
            })
        })
    }

    /// The signed cursor that continues after `next`.
    pub(crate) fn cursor(
        &self,
        key: &[u8; 32],
        list: &str,
        scope: &Scope,
        next: Option<Position>,
    ) -> Option<String> {
        next.map(|next| {
            let position = format!("{}/{}", next.created_at_unix_ms, next.id);
            let signature = self.signature(key, list, scope, &position);
            format!("{}.{}", hex(position.as_bytes()), hex(&signature))
        })
    }

    fn respond<T: Serialize>(
        &self,
        key: &[u8; 32],
        list: &str,
        scope: &Scope,
        page: Page<T>,
    ) -> Response {
        let next_cursor = self.cursor(key, list, scope, page.next);
        json(serde_json::json!({ "items": page.items, "next_cursor": next_cursor }))
    }
}

/// A unit variant by its serialized name.
fn word<T: for<'de> Deserialize<'de>>(text: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(text.into())).ok()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}

pub(crate) fn json(body: impl Serialize) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

pub(crate) fn unavailable(request: &TraceId) -> LocalError {
    LocalError::new(ErrorCode::StoreUnavailable, request)
}

async fn traces(
    State(state): State<Traces>,
    Extension(request): Extension<TraceId>,
    identity: Identity,
    uri: Uri,
) -> Result<Response, LocalError> {
    let (scope, store) = state.open(identity, Operation::ReadTraces, &request)?;
    let names = [
        "session", "task", "model", "policy", "outcome", "delivery", "from", "to",
    ];
    let query = Query::parse(&uri, &names, &request)?;
    let filter = TraceFilter {
        session: query.read("session", |v| SessionId::new(v).ok())?,
        task: query.read("task", |v| TaskId::new(v).ok())?,
        model: query.read("model", |v| Some(v.to_owned()))?,
        policy: query.read("policy", |v| Some(v.to_owned()))?,
        outcome: query.outcome()?,
        delivery: query.read("delivery", word::<DeliveryState>)?,
        from: query.time("from")?,
        to: query.time("to")?,
    };
    let after = query.after(&state.cursor_key, "traces", &scope)?;
    let page = History::of(store)
        .traces(&scope.project, &filter, after.as_ref(), query.limit()?)
        .await
        .map_err(|_| unavailable(&request))?;
    Ok(query.respond(&state.cursor_key, "traces", &scope, page))
}

async fn tasks(
    State(state): State<Traces>,
    Extension(request): Extension<TraceId>,
    identity: Identity,
    uri: Uri,
) -> Result<Response, LocalError> {
    let (scope, store) = state.open(identity, Operation::ReadTraces, &request)?;
    let query = Query::parse(&uri, &["session", "outcome", "from", "to"], &request)?;
    let filter = TaskFilter {
        session: query.read("session", |v| SessionId::new(v).ok())?,
        outcome: query.outcome()?,
        from: query.time("from")?,
        to: query.time("to")?,
    };
    let after = query.after(&state.cursor_key, "tasks", &scope)?;
    let page = History::of(store)
        .tasks(&scope.project, &filter, after.as_ref(), query.limit()?)
        .await
        .map_err(|_| unavailable(&request))?;
    Ok(query.respond(&state.cursor_key, "tasks", &scope, page))
}

async fn sessions(
    State(state): State<Traces>,
    Extension(request): Extension<TraceId>,
    identity: Identity,
    uri: Uri,
) -> Result<Response, LocalError> {
    let (scope, store) = state.open(identity, Operation::ReadTraces, &request)?;
    let query = Query::parse(&uri, &["from", "to"], &request)?;
    let (from, to) = (query.time("from")?, query.time("to")?);
    let after = query.after(&state.cursor_key, "sessions", &scope)?;
    let page = History::of(store)
        .sessions(&scope.project, from, to, after.as_ref(), query.limit()?)
        .await
        .map_err(|_| unavailable(&request))?;
    Ok(query.respond(&state.cursor_key, "sessions", &scope, page))
}

async fn trace(
    State(state): State<Traces>,
    Extension(request): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
) -> Result<Response, LocalError> {
    let (scope, store) = state.open(identity, Operation::ReadTraces, &request)?;
    let missing = || LocalError::new(ErrorCode::NotFound, &request);
    let trace = TraceId::new(id).map_err(|_| missing())?;
    let now = state.clock.now().map_err(|_| unavailable(&request))?;
    let detail = History::of(store)
        .trace(&scope.project, &trace, now.unix_ms)
        .await
        .map_err(|error| match error {
            zipthink_core::StoreError::NotFound => missing(),
            _ => unavailable(&request),
        })?;
    Ok(json(detail))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutcomeBody {
    kind: OutcomeKind,
    result: TaskOutcome,
    source: String,
    evidence: String,
    idempotency_key: String,
}

async fn record_outcome(
    State(state): State<Traces>,
    Extension(request): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, LocalError> {
    let (scope, store) = state.open(identity, Operation::RecordOutcome, &request)?;
    let refuse = |field, reason| {
        LocalError::new(ErrorCode::MalformedRequest, &request).with_field(field, reason)
    };
    // The body is checked before the task, so the answer is the same for a
    // missing task and another project's.
    let body: OutcomeBody = Some(body)
        .filter(|body| body.len() <= MAX_OUTCOME_BYTES)
        .and_then(|body| serde_json::from_slice(&body).ok())
        .ok_or_else(|| refuse("body", "not_an_outcome"))?;
    let outcome = OutcomeWrite {
        kind: body.kind,
        result: body.result,
        source: SourceRef::new(body.source).map_err(|_| refuse("source", "invalid_id"))?,
        evidence: EvidenceRef::new(body.evidence).map_err(|_| refuse("evidence", "invalid_id"))?,
    };
    let key = IdempotencyKey::new(&body.idempotency_key)
        .ok_or_else(|| refuse("idempotency_key", "1_to_255_bytes"))?;
    let missing = || LocalError::new(ErrorCode::NotFound, &request);
    let task = TaskId::new(id).map_err(|_| missing())?;
    let stored = store
        .record_outcome(
            &*state.clock,
            scope.project,
            scope.principal,
            task.clone(),
            key,
            outcome,
        )
        .await
        .map_err(|error| match error {
            OutcomeError::Conflict => LocalError::new(ErrorCode::Conflict, &request)
                .with_field("idempotency_key", "used_for_another_outcome"),
            OutcomeError::Store(zipthink_core::StoreError::NotFound) => missing(),
            OutcomeError::Store(_) => unavailable(&request),
        })?;
    let mut answer = serde_json::json!(stored);
    answer["task_id"] = task.as_str().into();
    Ok(json(answer))
}
