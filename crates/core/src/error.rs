//! Errors that tell a provider failure from a gateway decision, with a safe projection.

use std::fmt;

use serde::{Deserialize, Serialize, Serializer};

use crate::{
    envelope::{MalformedBody, NativeEnvelope},
    id::{IdError, TraceId, UpstreamRequestId},
};

/// Who produced the failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Client,
    Gateway,
    Provider,
    /// The connection between gateway and provider.
    Network,
}

/// Where in the run it happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Authentication,
    Validation,
    Policy,
    Budget,
    Dispatch,
    Upstream,
    Delivery,
    Storage,
    Internal,
}

/// Whether trying again is safe. This is advice, not permission to retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryClass {
    /// The same request will fail again.
    Never,
    /// Nothing was sent.
    Safe,
    /// Capacity was refused; wait first.
    Backoff,
    /// The provider may have acted or charged. Do not retry automatically.
    Ambiguous,
}

/// What is known about transport. It says nothing about task success.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    NotSent,
    /// The request may or may not have reached the provider.
    Unknown,
    /// A response started and did not finish.
    Incomplete,
    Completed,
}

/// Stable error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    MalformedRequest,
    InvalidId,
    Unauthenticated,
    Denied,
    NotFound,
    Conflict,
    TooLarge,
    UnsupportedVersion,
    Unsupported,
    BudgetExceeded,
    Capacity,
    Cancelled,
    Deadline,
    UpstreamRejected,
    UpstreamRateLimited,
    UpstreamUnavailable,
    Transport,
    StoreUnavailable,
    Internal,
}

impl ErrorCode {
    /// Status for a local control error, and the default origin, stage,
    /// retry class and delivery state.
    fn defaults(self) -> (u16, Origin, Stage, RetryClass, DeliveryState) {
        use DeliveryState::{Completed, NotSent, Unknown};
        use ErrorCode as C;
        use Origin::{Client, Gateway, Network, Provider};
        use RetryClass::{Ambiguous, Backoff, Never, Safe};
        use Stage as S;
        match self {
            C::MalformedRequest | C::InvalidId => (400, Gateway, S::Validation, Never, NotSent),
            C::Unauthenticated => (401, Gateway, S::Authentication, Never, NotSent),
            C::Denied => (403, Gateway, S::Policy, Never, NotSent),
            C::NotFound => (404, Gateway, S::Validation, Never, NotSent),
            C::Conflict => (409, Gateway, S::Validation, Never, NotSent),
            C::TooLarge => (413, Gateway, S::Validation, Never, NotSent),
            C::UnsupportedVersion | C::Unsupported => (422, Gateway, S::Validation, Never, NotSent),
            C::BudgetExceeded => (422, Gateway, S::Budget, Never, NotSent),
            C::Capacity => (429, Gateway, S::Policy, Backoff, NotSent),
            // 499: the client went away; there is no standard status.
            C::Cancelled => (499, Client, S::Delivery, Ambiguous, Unknown),
            C::Deadline => (504, Gateway, S::Upstream, Ambiguous, Unknown),
            C::UpstreamRejected => (502, Provider, S::Upstream, Never, Completed),
            C::UpstreamRateLimited => (429, Provider, S::Upstream, Backoff, Completed),
            C::UpstreamUnavailable => (502, Provider, S::Upstream, Ambiguous, Completed),
            C::Transport => (502, Network, S::Dispatch, Ambiguous, Unknown),
            C::StoreUnavailable => (503, Gateway, S::Storage, Safe, NotSent),
            C::Internal => (500, Gateway, S::Internal, Never, Unknown),
        }
    }

    /// HTTP status of a local control error.
    pub fn http_status(self) -> u16 {
        self.defaults().0
    }
}

/// A safe description of one rejected input field. Never put input values here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldError {
    pub field: String,
    pub reason: String,
}

/// The public form of a [`RunError`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafeError {
    pub origin: Origin,
    pub code: ErrorCode,
    pub stage: Stage,
    pub retryable: bool,
    pub retry: RetryClass,
    pub delivery: DeliveryState,
    pub trace_id: TraceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_request_id: Option<UpstreamRequestId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldError>,
}

#[derive(Clone)]
struct Inner {
    safe: SafeError,
    upstream_body: Option<NativeEnvelope>,
}

/// A failed run. `Debug`, `Display` and `Serialize` show only [`SafeError`].
#[derive(Clone)]
pub struct RunError(Box<Inner>);

impl RunError {
    /// An error with the code's default origin, stage, retry class and delivery state.
    pub fn new(code: ErrorCode, trace_id: TraceId) -> Self {
        let (_, origin, stage, retry, delivery) = code.defaults();
        Self(Box::new(Inner {
            safe: SafeError {
                origin,
                code,
                stage,
                retryable: retryable(retry),
                retry,
                delivery,
                trace_id,
                upstream_status: None,
                upstream_request_id: None,
                fields: Vec::new(),
            },
            upstream_body: None,
        }))
    }

    /// Classifies a non-success provider response.
    pub fn upstream(trace_id: TraceId, status: u16, request_id: Option<UpstreamRequestId>) -> Self {
        let code = match status {
            429 => ErrorCode::UpstreamRateLimited,
            500..=599 => ErrorCode::UpstreamUnavailable,
            _ => ErrorCode::UpstreamRejected,
        };
        let mut error = Self::new(code, trace_id);
        error.0.safe.upstream_status = Some(status);
        error.0.safe.upstream_request_id = request_id;
        error
    }

    /// Keeps the native error body for delivery to the authorized caller only.
    pub fn with_upstream_body(mut self, body: NativeEnvelope) -> Self {
        self.0.upstream_body = Some(body);
        self
    }

    pub fn with_stage(mut self, stage: Stage) -> Self {
        self.0.safe.stage = stage;
        self
    }

    pub fn with_retry(mut self, retry: RetryClass) -> Self {
        self.0.safe.retry = retry;
        self.0.safe.retryable = retryable(retry);
        self
    }

    pub fn with_delivery(mut self, delivery: DeliveryState) -> Self {
        self.0.safe.delivery = delivery;
        self
    }

    pub fn with_field(mut self, field: impl Into<String>, reason: &'static str) -> Self {
        self.0.safe.fields.push(FieldError {
            field: field.into(),
            reason: reason.into(),
        });
        self
    }

    /// [`with_field`](Self::with_field) for a rejection made elsewhere, such
    /// as by the policy compiler. It must hold no input value.
    pub fn with_rejected(mut self, field: FieldError) -> Self {
        self.0.safe.fields.push(field);
        self
    }

    pub fn safe(&self) -> &SafeError {
        &self.0.safe
    }

    /// The provider's status if it sent one, else the local status for the code.
    pub fn http_status(&self) -> u16 {
        let safe = &self.0.safe;
        safe.upstream_status
            .unwrap_or_else(|| safe.code.http_status())
    }

    /// The raw upstream cause. Never log it.
    pub fn upstream_body(&self) -> Option<&NativeEnvelope> {
        self.0.upstream_body.as_ref()
    }

    /// The error for a client-supplied identifier that failed validation.
    pub fn invalid_id(error: IdError, trace_id: TraceId) -> Self {
        Self::new(ErrorCode::InvalidId, trace_id).with_field(error.kind, "invalid_id")
    }

    /// The error for a body that failed [`NativeEnvelope::parse`].
    pub fn malformed_body(_: MalformedBody, trace_id: TraceId) -> Self {
        Self::new(ErrorCode::MalformedRequest, trace_id).with_field("body", "malformed_json")
    }
}

fn retryable(retry: RetryClass) -> bool {
    matches!(retry, RetryClass::Safe | RetryClass::Backoff)
}

impl fmt::Debug for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RunError").field(&self.0.safe).finish()
    }
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = &self.0.safe;
        write!(
            f,
            "{:?} error {:?} at {:?} (trace {})",
            s.origin, s.code, s.stage, s.trace_id
        )
    }
}

impl std::error::Error for RunError {}

impl Serialize for RunError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.safe.serialize(serializer)
    }
}
