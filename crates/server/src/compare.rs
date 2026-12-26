//! Comparison jobs over the control API.
//!
//! These routes are for [`Gateway::control_routes`](crate::Gateway::control_routes),
//! so only the signed-in browser reaches them and every write carries its CSRF
//! token. Only it may compare or start a paid job: the project API key is for
//! sending model requests. The project and principal come from the sign-in,
//! never from a body, so another project's job reads as a missing one.
//!
//! Suites are named by digest only; no request carries a path, and no response
//! carries what a case expects.

use std::{
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Extension, Path, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use hyper::body::Frame;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use zipthink_core::{ErrorCode, IdempotencyKey, JobId, Scope, TraceId, run::Operation};
use zipthink_eval::jobs::{
    CellState, JobError, JobEvent, JobRequest, JobStatus, Jobs, MAX_CELLS, MAX_REPEATS,
};

use crate::{
    auth::{Client, Identity},
    error::LocalError,
    traces::Query,
};

const MAX_BODY_BYTES: usize = 8192;
const IDEMPOTENCY_HEADER: &str = "idempotency-key";
/// Events read at a time, and frames a slow reader has not taken.
const PAGE: u32 = 100;
const QUEUED: usize = 16;

/// `GET /suites`, `POST /compare`, `GET /compare/{id}`,
/// `GET /compare/{id}/events` and `POST /compare/{id}/cancel`.
pub fn compare_routes(jobs: Arc<Jobs>) -> Router {
    Router::new()
        .route("/suites", get(suites))
        .route("/compare", post(create))
        .route("/compare/{id}", get(status))
        .route("/compare/{id}/events", get(events))
        .route("/compare/{id}/cancel", post(cancel))
        .with_state(jobs)
}

/// The signed-in browser compares, and may spend up to the cap it names.
pub(crate) fn scope(identity: Identity, request: &TraceId) -> Result<Scope, LocalError> {
    let operations = match identity.client {
        Client::Browser { .. } => [Operation::Compare, Operation::Run].into(),
        Client::Native => Default::default(),
    };
    let scope = Scope {
        principal: identity.principal,
        project: identity.project,
        operations,
    };
    if scope.allows(Operation::Compare) {
        Ok(scope)
    } else {
        Err(LocalError::new(ErrorCode::Denied, request))
    }
}

pub(crate) fn refuse(error: JobError, request: &TraceId) -> LocalError {
    let local = |code| LocalError::new(code, request);
    match error {
        JobError::NotFound => local(ErrorCode::NotFound),
        JobError::KeyReused => {
            local(ErrorCode::Conflict).with_field(IDEMPOTENCY_HEADER, "used_with_different_input")
        }
        JobError::TooManyWaiting => {
            local(ErrorCode::Capacity).with_field("jobs", "too_many_unfinished")
        }
        JobError::Invalid { field, reason } => {
            local(ErrorCode::Unsupported).with_field(field, reason)
        }
        JobError::Store => local(ErrorCode::StoreUnavailable),
    }
}

pub(crate) fn job_id(id: String, request: &TraceId) -> Result<JobId, LocalError> {
    JobId::new(id).map_err(|_| LocalError::new(ErrorCode::NotFound, request))
}

async fn suites(
    State(jobs): State<Arc<Jobs>>,
    Extension(trace): Extension<TraceId>,
    Extension(identity): Extension<Identity>,
) -> Result<Json<Value>, LocalError> {
    scope(identity, &trace)?;
    let suites: Vec<Value> = jobs
        .suites()
        .await
        .iter()
        .map(|suite| {
            let cases: Vec<&str> = suite.cases().iter().map(|c| c.case_id()).collect();
            json!({
                "digest": suite.digest(),
                "suite_id": suite.suite_id(),
                "revision": suite.revision(),
                "case_count": cases.len(),
                "cases": cases,
            })
        })
        .collect();
    let variants: Vec<Value> = jobs
        .variants()
        .iter()
        .map(|v| {
            let (group, model, priced) = jobs.describe(v.as_ref());
            json!({"id": v.id(), "modes": v.modes(), "group": group, "model": model,
                "priced": priced, "unavailable": jobs.unavailable(v.as_ref())})
        })
        .collect();
    Ok(Json(json!({
        "suites": suites,
        "variants": variants,
        "price_revision": jobs.price_revision(),
        "max_repeats": MAX_REPEATS,
        "max_cells": MAX_CELLS,
    })))
}

async fn create(
    State(jobs): State<Arc<Jobs>>,
    Extension(trace): Extension<TraceId>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, LocalError> {
    let scope = scope(identity, &trace)?;
    let malformed = |field, reason| {
        LocalError::new(ErrorCode::MalformedRequest, &trace).with_field(field, reason)
    };
    let mut keys = headers.get_all(IDEMPOTENCY_HEADER).iter();
    let key = match (keys.next(), keys.next()) {
        (Some(value), None) => value.to_str().ok().and_then(IdempotencyKey::new),
        _ => None,
    };
    let key = key.ok_or_else(|| malformed(IDEMPOTENCY_HEADER, "one_key_required"))?;
    if body.len() > MAX_BODY_BYTES {
        return Err(LocalError::new(ErrorCode::TooLarge, &trace));
    }
    let request: JobRequest =
        serde_json::from_slice(&body).map_err(|_| malformed("body", "not_a_comparison"))?;
    let created = jobs
        .create(&scope, &key, request)
        .await
        .map_err(|e| refuse(e, &trace))?;
    let mut answer = json!(created);
    if !created.durable {
        answer["notice"] =
            json!("Nothing is stored: this job is held in memory and will not survive a restart.");
    }
    Ok((StatusCode::ACCEPTED, Json(answer)).into_response())
}

fn view(status: &JobStatus) -> Value {
    let job = &status.job;
    let count = |state| job.cells.iter().filter(|c| c.state == state).count();
    let cells: Vec<Value> = job
        .cells
        .iter()
        .map(|c| {
            let mut cell = json!({
                "cell": c.ordinal,
                "case_id": c.case_id,
                "variant": c.variant_id,
                "repeat": c.repeat,
                "cache_stratum": c.cache_stratum,
                "state": c.state,
                "reason": c.reason,
                "attempts": c.attempts,
            });
            // Only a cell that sent a request has a stored trace to open.
            if let Some(trace) = &c.trace_id {
                cell["trace_id"] = json!(trace);
            }
            cell
        })
        .collect();
    let usd = |nanos: u64| {
        zipthink_core::policy::Usd::try_from(nanos)
            .map(|u| u.to_string())
            .ok()
    };
    let mut body = json!({
        "job_id": job.job_id,
        "state": job.state,
        "mode": job.mode,
        "durable": status.durable,
        "suite_digest": job.suite_digest,
        "seed": job.seed,
        "repeats": job.repeats,
        "cap": job.cap.and_then(usd),
        "price_revision": job.price_revision,
        "last_event_id": job.last_event_id,
        "cost": {
            "settled_usd": status.cost.settled.to_string(),
            "held_usd": status.cost.held.to_string(),
            "unresolved_usd": status.cost.unresolved.to_string(),
        },
        "counts": {
            "total": job.cells.len(),
            "queued": count(CellState::Queued),
            "leased": count(CellState::Leased),
            "sent": count(CellState::Sent),
            "completed": count(CellState::Completed),
            "failed": count(CellState::Failed),
            "unresolved": count(CellState::Unresolved),
            "cancelled": count(CellState::Cancelled),
        },
        "cells": cells,
    });
    // Which helper the brief arms of this job use.
    if let Some(helper) = &status.helper {
        body["helper"] = json!({"model": helper.model, "encoder": helper.encoder});
    }
    // Part of the cost above, shown apart from what the policies spent.
    if status.judge != Default::default() {
        body["judge_cost"] = json!({
            "settled_usd": status.judge.settled.to_string(),
            "held_usd": status.judge.held.to_string(),
            "unresolved_usd": status.judge.unresolved.to_string(),
        });
    }
    body
}

async fn status(
    State(jobs): State<Arc<Jobs>>,
    Extension(trace): Extension<TraceId>,
    Extension(identity): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Value>, LocalError> {
    let project = scope(identity, &trace)?.project;
    let status = jobs.status(&project, job_id(id, &trace)?).await;
    Ok(Json(view(&status.map_err(|e| refuse(e, &trace))?)))
}

async fn cancel(
    State(jobs): State<Arc<Jobs>>,
    Extension(trace): Extension<TraceId>,
    Extension(identity): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Value>, LocalError> {
    let project = scope(identity, &trace)?.project;
    let status = jobs.cancel(&project, job_id(id, &trace)?).await;
    Ok(Json(view(&status.map_err(|e| refuse(e, &trace))?)))
}

/// Server-sent events from the stored history: those after the last seen ID,
/// then new ones as they are stored. `Last-Event-ID` wins over `?after=`.
async fn events(
    State(jobs): State<Arc<Jobs>>,
    Extension(trace): Extension<TraceId>,
    Extension(identity): Extension<Identity>,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, LocalError> {
    let project = scope(identity, &trace)?.project;
    let id = job_id(id, &trace)?;
    let query = Query::parse(&uri, &["after"], &trace)?;
    let seen = |text: &str| text.parse::<u64>().ok();
    let mut after = query.read("after", seen)?.unwrap_or(0);
    if let Some(value) = headers.get("last-event-id") {
        after = value
            .to_str()
            .ok()
            .and_then(seen)
            .ok_or_else(|| query.refuse("last-event-id", "not_an_event_id"))?;
    }
    let mut changes = jobs.subscribe();
    let first = jobs.events(&project, id.clone(), after, PAGE).await;
    let (mut events, mut done) = first.map_err(|e| refuse(e, &trace))?;
    if done && events.is_empty() {
        // Nothing more will come: an event source stops reconnecting on 204.
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let (send, receive) = mpsc::channel(QUEUED);
    // Only this task waits for the reader; workers never do.
    tokio::spawn(async move {
        loop {
            let more = events.len() == PAGE as usize;
            for event in events {
                after = event.seq;
                if send.send(frame(&event)).await.is_err() {
                    return;
                }
            }
            if done || (!more && jobs.is_halted()) {
                return;
            }
            if !more {
                tokio::select! {
                    () = send.closed() => return,
                    changed = changes.changed() => if changed.is_err() { return },
                }
            }
            changes.borrow_and_update();
            let Ok(next) = jobs.events(&project, id.clone(), after, PAGE).await else {
                return;
            };
            (events, done) = next;
        }
    });
    let headers = [
        (header::CONTENT_TYPE, "text/event-stream"),
        (header::CACHE_CONTROL, "no-store"),
    ];
    Ok((headers, Body::new(Frames(receive))).into_response())
}

fn frame(event: &JobEvent) -> Bytes {
    let data = json!(event);
    let (seq, kind) = (event.seq, &event.kind);
    format!("id: {seq}\nevent: {kind}\ndata: {data}\n\n").into()
}

struct Frames(mpsc::Receiver<Bytes>);

impl hyper::body::Body for Frames {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        self.0
            .poll_recv(cx)
            .map(|frame| frame.map(|bytes| Ok(Frame::data(bytes))))
    }
}
