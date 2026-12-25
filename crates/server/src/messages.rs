//! `POST /v1/messages`: the HTTP side of the send path in `zipthink-engine`.
//! The client's bytes go to the provider unchanged, once, and the provider's
//! status, allowed headers and body come back unchanged, streamed as they
//! arrive if the client asked for that.

use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Extension, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use zipthink_core::{ErrorCode, TraceId};
use zipthink_engine::{MESSAGES_PATH, Messages, Reply, Unsent};

use crate::{auth::Identity, error::LocalError, relay};

/// The provider's own request limit for the Messages API.
/// <https://platform.claude.com/docs/en/api/errors#request-size-limits>
pub const MESSAGES_BODY_LIMIT: usize = 128 * 1024 * 1024;

/// The engine's reply as this server writes it.
pub(crate) fn respond(reply: Reply) -> Response {
    let mut response = Response::new(relay::body(reply.body));
    *response.status_mut() = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::BAD_GATEWAY);
    *response.headers_mut() = reply.headers;
    response
}

async fn post_messages(
    State(route): State<Arc<Messages>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    respond_to(route, trace, identity, headers, body).await
}

/// Accepts and sends one native request.
pub(crate) async fn respond_to(
    route: Arc<Messages>,
    trace: TraceId,
    identity: Identity,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let accepted = match route.accept(&trace, &headers, body, None) {
        Ok(accepted) => accepted,
        Err(error) => return LocalError(error).into_response(),
    };
    match route
        .send(identity.caller(), trace.clone(), headers, accepted, None)
        .await
    {
        Ok(reply) => respond(reply),
        Err(Unsent::Refused(error)) => LocalError(error).into_response(),
        // Without a key nothing was submitted before.
        Err(Unsent::Submitted(_)) => LocalError::new(ErrorCode::Internal, &trace).into_response(),
    }
}

/// The routes to mount under the native router.
pub fn messages_routes(messages: Arc<Messages>) -> Router {
    Router::new()
        .route(MESSAGES_PATH, post(post_messages))
        // The gateway has already read the body within its own limit.
        .layer(DefaultBodyLimit::disable())
        .with_state(messages)
}
