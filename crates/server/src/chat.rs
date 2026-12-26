//! `POST /v1/chat/completions`, served natively by the OpenAI connection on the
//! send path of [`crate::messages`]: the client's bytes go unchanged, once, and
//! every send is reserved, recorded and settled. Nothing is edited or planned.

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

/// Where the route is mounted.
pub const CHAT_PATH: &str = "/v1/chat/completions";

async fn post_chat(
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
pub fn chat_routes(chat: Option<Arc<Messages>>) -> Router {
    Router::new()
        .route(CHAT_PATH, post(post_chat))
        // The gateway has already read the body within its own limit.
        .layer(DefaultBodyLimit::disable())
        .with_state(chat)
}
