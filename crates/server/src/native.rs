//! The HTTP side of the send path in `zipthink-engine`, which every native
//! route shares. The client's bytes go to the provider unchanged, once, and the
//! provider's status, allowed headers and body come back unchanged, streamed as
//! they arrive if the client asked for that.

use std::sync::Arc;

use axum::{
    body::Bytes,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use zipthink_core::{ErrorCode, TraceId};
use zipthink_engine::{NativeRoute, Reply, Unsent};

use crate::{auth::Identity, error::LocalError, relay};

/// The longest native body. Images and files arrive inline, as base64.
pub const NATIVE_BODY_LIMIT: usize = 128 * 1024 * 1024;

/// The engine's reply as this server writes it.
pub(crate) fn respond(reply: Reply) -> Response {
    let mut response = Response::new(relay::body(reply.body));
    *response.status_mut() = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::BAD_GATEWAY);
    *response.headers_mut() = reply.headers;
    response
}

/// Accepts and sends one native request.
pub(crate) async fn respond_to(
    route: Arc<NativeRoute>,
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
