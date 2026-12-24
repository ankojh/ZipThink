//! The one JSON shape of a local control error: `{"error": SafeError}`.

use axum::{
    Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use zipthink_core::{ErrorCode, RunError, TraceId};

/// A local error as a response. Handlers may return it directly.
#[derive(Debug)]
pub struct LocalError(pub RunError);

impl LocalError {
    pub fn new(code: ErrorCode, trace_id: &TraceId) -> Self {
        Self(RunError::new(code, trace_id.clone()))
    }

    /// Names the rejected input. Never put an input value here.
    pub fn with_field(self, field: &str, reason: &'static str) -> Self {
        Self(self.0.with_field(field, reason))
    }
}

impl From<RunError> for LocalError {
    fn from(error: RunError) -> Self {
        Self(error)
    }
}

impl IntoResponse for LocalError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.0.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let body = Json(serde_json::json!({ "error": self.0.safe() }));
        (status, [(header::CACHE_CONTROL, "no-store")], body).into_response()
    }
}
