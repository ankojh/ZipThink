//! Three-step prompt streaming route (`POST /zipthink/v1/think`).
//!
//! Browser-session only, mounted via [`Gateway::local_browser_routes`] so it is
//! never exposed in remote mode. Refused when `privacy.local_only` is true.
//! Streams `step_started`, `delta`, `step_done`, and terminal `done` or
//! `failed` events as Server-Sent Events with `Cache-Control: no-store`.
//! Nothing about the prompt or answers is ever stored or logged.

use std::{
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Instant,
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Extension, State},
    http::header,
    response::{IntoResponse, Response},
    routing::post,
};
use hyper::body::Frame;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use zipthink_accounts::{Accounts, ProviderId, TurnError, TurnEvent, TurnRequest};
use zipthink_core::{ErrorCode, TraceId};

use crate::{
    auth::{Client, Identity},
    error::LocalError,
    listener::Shutdown,
};

/// Maximum prompt size in UTF-8 bytes after trimming.
pub const MAX_PROMPT_BYTES: usize = 200_000;
/// Maximum number of concurrent `/zipthink/v1/think` runs.
pub const MAX_CONCURRENT_RUNS: usize = 2;

const MAX_MODEL_BYTES: usize = 128;
const QUEUED_FRAMES: usize = 64;

/// Embedded step 1 instructions (`prompts/simple/shorten.1.md`).
pub const SHORTEN_INSTRUCTIONS: &str = include_str!("../../../prompts/simple/shorten.1.md");
/// Embedded step 2 instructions (`prompts/simple/think.1.md`).
pub const THINK_INSTRUCTIONS: &str = include_str!("../../../prompts/simple/think.1.md");
/// Embedded step 3 instructions (`prompts/simple/expand.1.md`).
pub const EXPAND_INSTRUCTIONS: &str = include_str!("../../../prompts/simple/expand.1.md");

#[derive(Clone)]
struct ThinkState {
    accounts: Accounts,
    permits: Arc<Semaphore>,
}

/// Route relative to `/zipthink/v1` for
/// [`Gateway::local_browser_routes`](crate::Gateway::local_browser_routes).
pub fn think_routes(accounts: Accounts) -> Router {
    let state = ThinkState {
        accounts,
        permits: Arc::new(Semaphore::new(MAX_CONCURRENT_RUNS)),
    };
    Router::new()
        .route("/think", post(run_think))
        .with_state(state)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThinkRequest {
    prompt: String,
    cheap: ModelChoice,
    smart: ModelChoice,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelChoice {
    account: ProviderId,
    model: String,
}

fn require_browser(identity: &Identity, trace: &TraceId) -> Result<(), LocalError> {
    if matches!(identity.client, Client::Browser { .. }) {
        Ok(())
    } else {
        Err(LocalError::new(ErrorCode::Denied, trace).with_field("session", "browser_only"))
    }
}

fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= MAX_MODEL_BYTES
        && !model.chars().any(|c| c.is_control() || c.is_whitespace())
}

async fn run_think(
    State(state): State<ThinkState>,
    Extension(trace): Extension<TraceId>,
    Extension(shutdown): Extension<Shutdown>,
    identity: Identity,
    body: Result<Json<ThinkRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, LocalError> {
    require_browser(&identity, &trace)?;
    if state.accounts.is_blocked() {
        return Err(LocalError::new(ErrorCode::Denied, &trace).with_field("account", "blocked"));
    }
    let Json(req) = body.map_err(|_| {
        LocalError::new(ErrorCode::MalformedRequest, &trace).with_field("body", "invalid")
    })?;
    let prompt = req.prompt.trim().to_owned();
    if prompt.is_empty() {
        return Err(
            LocalError::new(ErrorCode::MalformedRequest, &trace).with_field("prompt", "empty")
        );
    }
    if prompt.len() > MAX_PROMPT_BYTES {
        return Err(LocalError::new(ErrorCode::TooLarge, &trace).with_field("prompt", "too_large"));
    }
    let cheap_model = req.cheap.model.trim().to_owned();
    if !valid_model(&cheap_model) {
        return Err(LocalError::new(ErrorCode::MalformedRequest, &trace)
            .with_field("cheap.model", "invalid"));
    }
    let smart_model = req.smart.model.trim().to_owned();
    if !valid_model(&smart_model) {
        return Err(LocalError::new(ErrorCode::MalformedRequest, &trace)
            .with_field("smart.model", "invalid"));
    }
    let permit = state.permits.clone().try_acquire_owned().map_err(|_| {
        LocalError::new(ErrorCode::Capacity, &trace).with_field("think", "too_many_runs")
    })?;

    let (send, receive) = mpsc::channel(QUEUED_FRAMES);
    let (disconnect_tx, disconnect_rx) = oneshot::channel();
    let accounts = state.accounts;
    let cheap = ModelChoice {
        account: req.cheap.account,
        model: cheap_model,
    };
    let smart = ModelChoice {
        account: req.smart.account,
        model: smart_model,
    };

    tokio::spawn(async move {
        run_pipeline(
            accounts,
            prompt,
            cheap,
            smart,
            send,
            disconnect_rx,
            shutdown,
            permit,
        )
        .await;
    });

    let headers = [
        (header::CONTENT_TYPE, "text/event-stream"),
        (header::CACHE_CONTROL, "no-store"),
    ];
    Ok((
        headers,
        Body::new(ThinkBody {
            rx: receive,
            _disconnect: disconnect_tx,
        }),
    )
        .into_response())
}

#[allow(clippy::too_many_arguments)]
async fn run_pipeline(
    accounts: Accounts,
    prompt: String,
    cheap: ModelChoice,
    smart: ModelChoice,
    send: mpsc::Sender<Bytes>,
    mut disconnect_rx: oneshot::Receiver<()>,
    shutdown: Shutdown,
    _permit: OwnedSemaphorePermit,
) {
    // Step 1: shorten (cheap).
    let step1 = match execute_step(
        &accounts,
        "shorten",
        &cheap,
        SHORTEN_INSTRUCTIONS,
        &prompt,
        true,
        &send,
        &mut disconnect_rx,
        &shutdown,
    )
    .await
    {
        StepResult::Done { text } => text,
        StepResult::Failed | StepResult::Stopped => return,
    };

    let kept_original = step1.trim().is_empty() || step1.len() >= prompt.len();
    let think_input = if kept_original { prompt.clone() } else { step1 };

    // Step 2: think (smart).
    let short_answer = match execute_step(
        &accounts,
        "think",
        &smart,
        THINK_INSTRUCTIONS,
        &think_input,
        false,
        &send,
        &mut disconnect_rx,
        &shutdown,
    )
    .await
    {
        StepResult::Done { text } => text,
        StepResult::Failed | StepResult::Stopped => return,
    };

    // Step 3: expand (cheap).
    let expand_input = format!("ORIGINAL PROMPT:\n{prompt}\n\nSHORT ANSWER:\n{short_answer}");
    match execute_step(
        &accounts,
        "expand",
        &cheap,
        EXPAND_INSTRUCTIONS,
        &expand_input,
        false,
        &send,
        &mut disconnect_rx,
        &shutdown,
    )
    .await
    {
        StepResult::Done { .. } => {
            let _ = send.send(sse_frame("done", &json!({}))).await;
        }
        StepResult::Failed | StepResult::Stopped => {}
    }
}

enum StepResult {
    Done { text: String },
    Failed,
    Stopped,
}

#[allow(clippy::too_many_arguments)]
async fn execute_step(
    accounts: &Accounts,
    step: &'static str,
    choice: &ModelChoice,
    instructions: &'static str,
    input: &str,
    allow_empty: bool,
    send: &mpsc::Sender<Bytes>,
    disconnect_rx: &mut oneshot::Receiver<()>,
    shutdown: &Shutdown,
) -> StepResult {
    if shutdown.is_triggered() {
        return StepResult::Stopped;
    }

    let started_payload = json!({
        "step": step,
        "account": choice.account.as_str(),
        "model": choice.model,
        "instructions": instructions,
        "input": input,
    });
    if send
        .send(sse_frame("step_started", &started_payload))
        .await
        .is_err()
    {
        return StepResult::Stopped;
    }

    let started_at = Instant::now();
    let req = TurnRequest {
        provider: choice.account,
        model: choice.model.clone(),
        instructions: instructions.to_owned(),
        input: input.to_owned(),
        allow_empty,
    };

    let mut stream = tokio::select! {
        _ = shutdown.triggered() => return StepResult::Stopped,
        _ = &mut *disconnect_rx => return StepResult::Stopped,
        res = accounts.start_turn(req) => match res {
            Ok(stream) => stream,
            Err(err) => {
                emit_failed(send, step, &err).await;
                return StepResult::Failed;
            }
        }
    };

    loop {
        let next = tokio::select! {
            _ = shutdown.triggered() => {
                // Dropping `stream` cancels immediately (SIGKILL group or turn/interrupt).
                drop(stream);
                return StepResult::Stopped;
            }
            _ = &mut *disconnect_rx => {
                drop(stream);
                return StepResult::Stopped;
            }
            item = stream.next() => item,
        };

        match next {
            Some(Ok(TurnEvent::Delta(text))) => {
                let payload = json!({ "step": step, "text": text });
                if send.send(sse_frame("delta", &payload)).await.is_err() {
                    drop(stream);
                    return StepResult::Stopped;
                }
            }
            Some(Ok(TurnEvent::Done { text, model, usage })) => {
                let ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                let note = if allow_empty && (text.trim().is_empty() || text.len() >= input.len()) {
                    Some("kept_original")
                } else {
                    None
                };
                let payload = json!({
                    "step": step,
                    "text": text,
                    "model": model,
                    "usage": usage,
                    "ms": ms,
                    "note": note,
                });
                if send.send(sse_frame("step_done", &payload)).await.is_err() {
                    return StepResult::Stopped;
                }
                return StepResult::Done { text };
            }
            Some(Err(err)) => {
                emit_failed(send, step, &err).await;
                return StepResult::Failed;
            }
            None => {
                let err =
                    TurnError::from_reason(zipthink_accounts::TurnFailureReason::ProviderError);
                emit_failed(send, step, &err).await;
                return StepResult::Failed;
            }
        }
    }
}

async fn emit_failed(send: &mpsc::Sender<Bytes>, step: &'static str, err: &TurnError) {
    let payload = json!({
        "step": step,
        "reason": err.reason.as_str(),
        "message": err.message,
    });
    let _ = send.send(sse_frame("failed", &payload)).await;
}

fn sse_frame(event: &str, data: &Value) -> Bytes {
    format!("event: {event}\ndata: {data}\n\n").into()
}

struct ThinkBody {
    rx: mpsc::Receiver<Bytes>,
    // Dropped immediately when the browser disconnects, cancelling the active turn.
    _disconnect: oneshot::Sender<()>,
}

impl hyper::body::Body for ThinkBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        self.rx
            .poll_recv(cx)
            .map(|frame| frame.map(|bytes| Ok(Frame::data(bytes))))
    }
}
