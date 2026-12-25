//! `POST /v1/responses`, served natively by the OpenAI connection on the send
//! path of [`crate::messages`], with continuation of stored responses.

use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Extension, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::post,
};
use zipthink_core::{ErrorCode, TraceId};
use zipthink_engine::Messages;

use crate::{auth::Identity, error::LocalError, messages::respond_to};

/// Where the route is mounted. Nothing else under it is served, so a stored
/// response cannot be read, resumed, cancelled or deleted through ZipThink.
pub const RESPONSES_PATH: &str = "/v1/responses";

async fn post_responses(
    State(route): State<Option<Arc<Messages>>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match route {
        Some(route) => respond_to(route, trace, identity, headers, body).await,
        // Never the selected connection instead.
        None => LocalError::new(ErrorCode::Unsupported, &trace)
            .with_field("openai", "set_openai_to_an_openai_connection")
            .into_response(),
    }
}

/// The routes to mount under the native router. Without an OpenAI connection
/// the route refuses every request.
pub fn responses_routes(responses: Option<Arc<Messages>>) -> Router {
    Router::new()
        .route(RESPONSES_PATH, post(post_responses))
        // The gateway has already read the body within its own limit.
        .layer(DefaultBodyLimit::disable())
        .with_state(responses)
}
