//! `POST /v1/responses`, served natively by the selected connection on the send
//! path of [`crate::native`], with continuation of stored responses.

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
use zipthink_engine::{NativeRoute, RESPONSES_PATH};

use crate::{auth::Identity, native::respond_to};

async fn post_responses(
    State(route): State<Arc<NativeRoute>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    respond_to(route, trace, identity, headers, body).await
}

/// The routes to mount under the native router.
pub fn responses_routes(route: Arc<NativeRoute>) -> Router {
    Router::new()
        .route(RESPONSES_PATH, post(post_responses))
        // The gateway has already read the body within its own limit.
        .layer(DefaultBodyLimit::disable())
        .with_state(route)
}
