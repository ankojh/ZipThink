//! `POST /v1/responses`, served natively by the OpenAI connection on the send
//! path of [`crate::messages`]. The one thing added is continuation: a stored
//! response can be continued only by the principal, project and connection
//! that made it, and only while the connection is approved for it.

use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Extension, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::post,
};
use zipthink_accounting::Measurement;
use zipthink_core::{
    ActionLog, ErrorCode, Fingerprint, NativeEnvelope, Protocol, Scope, StoreError, TraceId, Trust,
    config::{Connection, LOCAL_PROVIDER, OPENAI_PROVIDER},
    policy::Storage,
};
use zipthink_providers::{
    anthropic::{messages::Stop, stream::StreamCall},
    openai::{
        chat::Refusal,
        responses::{self, Kept, Observer, Request, Status},
    },
};
use zipthink_store::{ResponseOwner, SqliteStore};

use crate::{
    auth::Identity,
    dialect::{Dialect, Facts, Observe, Refused, Served, Whole},
    error::LocalError,
    messages::{Messages, respond_to},
};

/// Where the route is mounted. Nothing else under it is served, so a stored
/// response cannot be read, resumed, cancelled or deleted through ZipThink.
pub const RESPONSES_PATH: &str = "/v1/responses";

/// What the route needs to keep and continue responses.
pub(crate) struct Continuation {
    /// Without one, nothing is kept and nothing can be continued.
    store: Option<Arc<SqliteStore>>,
    /// `allow_stored_responses` of the connection.
    approved: bool,
    /// The connection, by its public settings. No key material.
    connection: Fingerprint,
}

impl Continuation {
    pub(crate) fn new(connection: &Connection, store: Option<Arc<SqliteStore>>) -> Self {
        let origin = connection.base_url.as_ref();
        let origin = origin.map(|url| format!("{} {} {}", url.https, url.host, url.port));
        Self {
            store,
            approved: connection.allow_stored_responses,
            connection: Fingerprint::of(&[
                connection.alias.as_str().as_bytes(),
                connection.provider.as_str().as_bytes(),
                origin.unwrap_or_default().as_bytes(),
                connection.auth.as_str().as_bytes(),
                connection.env.as_deref().unwrap_or_default().as_bytes(),
            ]),
        }
    }

    /// What can be decided before the caller is looked up.
    pub(crate) fn permit(&self, facts: &Facts, storage: Storage) -> Result<(), Refused> {
        let continues = facts.previous.is_some();
        let field = match continues {
            true => "previous_response_id",
            false if facts.stores => "store",
            false => return Ok(()),
        };
        let reason = if storage == Storage::None || self.store.is_none() {
            "not_available_with_storage_none"
        } else if self.approved {
            return Ok(());
        } else if continues {
            "continuation_not_approved"
        } else {
            "set_store_false_or_approve_stored_responses"
        };
        Err((ErrorCode::Unsupported, field, reason))
    }

    fn owner(&self, scope: &Scope) -> ResponseOwner {
        ResponseOwner {
            project: scope.project.clone(),
            principal: scope.principal.clone(),
            connection: self.connection,
        }
    }

    /// The history of `previous` as `model` counts it, if this caller may continue it. An unknown,
    /// expired and foreign one get the same answer.
    pub(crate) async fn history(
        &self,
        scope: &Scope,
        previous: &str,
        model: &str,
    ) -> Result<Option<u64>, (ErrorCode, &'static str)> {
        let unreadable = (ErrorCode::StoreUnavailable, "cannot_check_ownership");
        let store = self.store.as_ref().ok_or(unreadable)?;
        let owner = self.owner(scope);
        let found = store.response_history(&owner, previous, model).await;
        found.map_err(|error| match error {
            StoreError::NotFound => (ErrorCode::NotFound, "unknown_response"),
            _ => unreadable,
        })
    }

    /// A failure changes nothing about the answer: the next turn is refused as
    /// unknown.
    pub(crate) async fn keep(&self, scope: &Scope, model: String, kept: Kept) {
        if let Some(store) = &self.store {
            let _ = store
                .keep_response(self.owner(scope), kept.id, model, kept.tokens)
                .await;
        }
    }
}

/// The OpenAI Responses protocol.
pub(crate) struct Responses;

/// The usage of one answer. Only the standard tier has configured rates.
fn measure(usage: &[u8], tier: Option<&str>) -> Measurement {
    let mut measured = Measurement::openai_responses(usage);
    measured.service_tier = tier.filter(|&tier| tier != "default").map(str::to_owned);
    measured
}

impl Dialect for Responses {
    fn protocol(&self) -> Protocol {
        Protocol::OpenaiResponses
    }

    fn endpoint(&self) -> &'static str {
        "v1.responses"
    }

    fn request(
        &self,
        native: &NativeEnvelope,
        _: &HeaderMap,
        connection: Served<'_>,
    ) -> Result<Facts, Refused> {
        // `openai` may name a local runtime, which is sent Chat Completions only.
        if connection.provider == LOCAL_PROVIDER {
            let code = ErrorCode::Unsupported;
            return Err((code, "openai", "local_connection_does_not_serve_responses"));
        }
        let priced = connection.provider == OPENAI_PROVIDER;
        let request = Request::read(native.bytes(), priced).map_err(|refusal| match refusal {
            Refusal::Unbounded(field, reason) => (ErrorCode::MalformedRequest, field, reason),
            Refusal::Hosted(field) => {
                let code = ErrorCode::Unsupported;
                (code, field, "provider_work_not_approved")
            }
        })?;
        Ok(Facts {
            max_input_tokens: Some(request.max_input_tokens),
            max_output_tokens: request.max_output_tokens,
            fast: false,
            bound_at: &["global"],
            priced_at: "global".into(),
            stores: request.stores,
            previous: request.previous,
        })
    }

    fn answer(&self, body: &[u8]) -> Whole {
        let answer = responses::Response::read(body);
        let tier = answer.service_tier.as_deref();
        let status = answer.status;
        Whole {
            usage: answer.usage.as_deref().map(|usage| measure(usage, tier)),
            stop: answer.stop,
            is_error: answer.is_error,
            is_answer: answer.is_response
                && matches!(status, Status::Completed | Status::Incomplete),
            failed: answer.is_response && status == Status::Failed,
            kept: answer.kept,
        }
    }

    /// OpenAI does not document which failed requests are free, so every error
    /// keeps the hold.
    fn unbilled(&self, _: u16) -> bool {
        false
    }

    fn observer(&self, assemble: Option<usize>) -> Box<dyn Observe> {
        Box::new(EventStream {
            observer: Observer::new(assemble),
            kept: false,
        })
    }

    fn transcript(
        &self,
        request: &NativeEnvelope,
        _: &TraceId,
        log: &mut ActionLog,
    ) -> Option<u32> {
        Some(responses::transcript(
            request.bytes(),
            log,
            Trust::Untrusted,
        ))
    }

    fn answer_calls(&self, body: &[u8], _: &TraceId, log: &mut ActionLog, turn: u32) {
        for (_, call) in responses::Response::read(body).calls {
            match call {
                Some(id) => {
                    log.request(turn, id);
                }
                None => log.skip(),
            }
        }
    }
}

struct EventStream {
    observer: Observer,
    /// `take_kept` has answered.
    kept: bool,
}

impl Observe for EventStream {
    fn read(&mut self, chunk: &[u8]) -> bool {
        self.observer.observe_chunk(chunk)
    }

    fn take_kept(&mut self) -> Option<Kept> {
        let kept = self.observer.ended()?.kept.clone()?;
        (!std::mem::replace(&mut self.kept, true)).then_some(kept)
    }

    fn is_complete(&self) -> bool {
        self.observer.is_complete()
    }

    fn has_error(&self) -> bool {
        self.observer.has_error()
    }

    fn has_failed(&self) -> bool {
        self.observer.has_failed()
    }

    fn stop(&self) -> Stop {
        self.observer.stop()
    }

    /// Only a terminal event reports usage, a failed one too.
    fn usage(&self) -> Option<(Measurement, bool)> {
        let ended = self.observer.ended().filter(|_| !self.has_failed())?;
        let measured = measure(ended.usage.as_deref()?, ended.service_tier.as_deref());
        Some(match measured.counters.output.is_some() {
            true => (measured, true),
            false => (measured.interim(), false),
        })
    }

    fn tool_calls(&self) -> Vec<StreamCall> {
        self.observer.tool_calls()
    }

    fn into_message(self: Box<Self>) -> Option<Vec<u8>> {
        self.observer.into_message()
    }
}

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
