//! `POST /v1/chat/completions`, served natively by the OpenAI connection on the
//! send path of [`crate::native`]: the client's bytes go unchanged, once, and
//! every send is reserved, recorded and settled. Nothing is edited or planned.

use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Extension, State},
    http::HeaderMap,
    response::Response,
    routing::post,
};
use zipthink_core::TraceId;
use zipthink_engine::NativeRoute;

use crate::{auth::Identity, native::respond_to};

/// Where the route is mounted.
pub const CHAT_PATH: &str = "/v1/chat/completions";

async fn post_chat(
    State(route): State<Arc<NativeRoute>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    respond_to(route, trace, identity, headers, body).await
}

/// The routes to mount under the native router.
pub fn chat_routes(route: Arc<NativeRoute>) -> Router {
    Router::new()
        .route(CHAT_PATH, post(post_chat))
        // The gateway has already read the body within its own limit.
        .layer(DefaultBodyLimit::disable())
        .with_state(route)
}
