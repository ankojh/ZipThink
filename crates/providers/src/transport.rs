//! The outgoing request: one client per connection, one send per call.

use std::{error::Error as StdError, fmt, io};

use bytes::Bytes;
use reqwest::{
    Client, Response, Url,
    header::{ACCEPT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderValue},
    redirect,
};
use tokio_util::sync::CancellationToken;
use zipthink_core::{
    DeliveryState, ErrorCode, NativeEnvelope, Protocol, RetryClass, RunError, Stage, TraceId,
    UpstreamRequestId, config::Connection, policy::PolicyV1,
};

use crate::{
    credentials::{Ask, Destination, Refusal, SecretLookup},
    local::{self, ModelFile},
};

const ANTHROPIC_VERSION: &str = "anthropic-version";

/// The only caller headers that are copied, and those named for Anthropic only
/// with its protocol. Everything else is dropped,
/// including credentials, cookies, ZipThink controls and hop-by-hop headers.
const REQUEST_HEADERS: [&str; 4] = [
    ANTHROPIC_VERSION,
    "anthropic-beta",
    "content-type",
    "accept",
];

/// Response headers that are safe to show the caller, besides the rate limit
/// families.
const RESPONSE_HEADERS: [&str; 6] = [
    "content-type",
    "content-encoding",
    "request-id",
    "x-request-id",
    "retry-after",
    "retry-after-ms",
];
const RESPONSE_PREFIXES: [&str; 2] = ["anthropic-ratelimit-", "x-ratelimit-"];

/// One dispatch. `Debug` shows neither the body nor any header value.
#[derive(Clone, Copy)]
pub struct SendRequest<'a> {
    /// Sent byte for byte. Its `model` is the one checked against the allowlist.
    pub native: &'a NativeEnvelope,
    /// The caller's headers. Only the adapter allowlist is copied.
    pub headers: &'a HeaderMap,
    /// `config::DEFAULT_DATA_CLASS` when the content is not classified.
    pub data_class: &'a str,
    /// See [`Ask::origin`].
    pub origin: Option<&'a str>,
    pub policy: &'a PolicyV1,
    pub trace_id: &'a TraceId,
}

impl fmt::Debug for SendRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SendRequest")
            .field("native", self.native)
            .field(
                "headers",
                &format_args!("<{} redacted>", self.headers.len()),
            )
            .field("trace_id", self.trace_id)
            .finish_non_exhaustive()
    }
}

/// The only way bytes reach one connection's provider.
pub struct Transport {
    destination: Destination,
    base: Url,
    client: Client,
    secrets: SecretLookup,
    /// Kept for a local connection.
    model_file: ModelFile,
}

impl Transport {
    /// Builds the connection's own client. It reads no secret.
    pub fn new(connection: &Connection, secrets: SecretLookup) -> Result<Self, Refusal> {
        let destination = Destination::new(connection)?;
        let base = base_url(&destination).ok_or(Refusal::HttpsRequired)?;
        let client = Client::builder()
            .tls_backend_rustls()
            .https_only(destination.origin().https)
            .redirect(redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .referer(false)
            .no_gzip()
            .no_brotli()
            .no_zstd()
            .no_deflate()
            .http1_only()
            // Every send opens its own connection. A connect failure then
            // proves that no request byte left, and nothing can resend on a
            // stale pooled connection.
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|_| Refusal::ClientUnavailable)?;
        Ok(Self {
            destination,
            base,
            client,
            secrets,
            model_file: ModelFile::default(),
        })
    }

    pub fn destination(&self) -> &Destination {
        &self.destination
    }

    /// Starts hashing a local connection's model file, so that the first
    /// request does not spend its deadline on a large one. The result is only
    /// remembered: every send still checks it.
    pub fn warm(&self) {
        if let Some(profile) = self.destination.local().cloned() {
            let file = self.model_file.clone();
            // Not a runtime task, which would hold up a shutdown.
            std::thread::spawn(move || file.check(&profile));
        }
    }

    /// The first half of [`Transport::send_once`]: protocol, origin, model,
    /// data class and policy, and for a local connection what the request
    /// holds. It reads no secret and sends nothing.
    pub fn check(&self, request: &SendRequest<'_>) -> Result<(), RunError> {
        let view = request.native.view();
        let ask = Ask {
            protocol: request.native.protocol(),
            model: view.model.as_deref(),
            data_class: request.data_class,
            origin: request.origin,
        };
        self.destination
            .permit(ask, request.policy)
            .map_err(|refusal| refusal.into_run_error(request.trace_id.clone()))?;
        self.check_local(request)
    }

    fn check_local(&self, request: &SendRequest<'_>) -> Result<(), RunError> {
        let Some(profile) = self.destination.local() else {
            return Ok(());
        };
        local::check_request(request.native.bytes(), profile).map_err(|(code, field, reason)| {
            RunError::new(code, request.trace_id.clone())
                .with_stage(Stage::Validation)
                .with_field(field, reason)
        })
    }

    /// The model file and the runtime of a local connection, before its
    /// request leaves. Any failure says that nothing was sent.
    async fn ready(&self, trace: &TraceId) -> Result<(), RunError> {
        let Some(profile) = self.destination.local() else {
            return Ok(());
        };
        let credential = self
            .destination
            .credential(&self.secrets)
            .map_err(|refusal| refusal.into_run_error(trace.clone()))?;
        local::ready(
            profile,
            &self.model_file,
            &self.client,
            &self.base,
            credential,
        )
        .await
        .map_err(|unready| {
            RunError::new(ErrorCode::Unsupported, trace.clone())
                .with_stage(Stage::Dispatch)
                .with_field(unready.field(), unready.reason())
        })
    }

    /// Checks the destination, reads the credential and sends at most once.
    /// A local runtime is first asked what it serves, see [`local`].
    ///
    /// Any status below 300 or from 400 is a response, to be classified by the
    /// caller. A redirect is an error. The error's delivery state is `NotSent`
    /// only when no request byte can have left. Cancelling, like dropping the
    /// future, closes the connection.
    pub async fn send_once(
        &self,
        request: SendRequest<'_>,
        cancel: &CancellationToken,
    ) -> Result<UpstreamResponse, RunError> {
        let trace = request.trace_id;
        let view = request.native.view();
        let ask = Ask {
            protocol: request.native.protocol(),
            model: view.model.as_deref(),
            data_class: request.data_class,
            origin: request.origin,
        };
        let refuse = |refusal: Refusal| refusal.into_run_error(trace.clone());
        let path = self
            .destination
            .permit(ask, request.policy)
            .map_err(refuse)?;
        self.check_local(&request)?;
        if cancel.is_cancelled() {
            return Err(cancelled(trace, DeliveryState::NotSent));
        }
        match cancel.run_until_cancelled(self.ready(trace)).await {
            None => return Err(cancelled(trace, DeliveryState::NotSent)),
            Some(ready) => ready?,
        }
        let mut url = self.base.clone();
        url.set_path(path);
        let outgoing = self
            .client
            .post(url)
            .headers(
                self.headers(request.headers, request.native.protocol())
                    .map_err(refuse)?,
            )
            .body(request.native.bytes().to_vec())
            .build()
            .map_err(|_| {
                RunError::new(ErrorCode::Internal, trace.clone())
                    .with_stage(Stage::Dispatch)
                    .with_delivery(DeliveryState::NotSent)
            })?;

        let sent = cancel.run_until_cancelled(self.client.execute(outgoing));
        let response = match sent.await {
            None => return Err(cancelled(trace, DeliveryState::Unknown)),
            Some(Err(error)) => return Err(send_failed(&error, trace)),
            Some(Ok(response)) => response,
        };

        let status = response.status();
        if status.is_redirection() {
            // Not the upstream status: the caller must not be redirected.
            return Err(RunError::new(ErrorCode::UpstreamRejected, trace.clone())
                .with_delivery(DeliveryState::Unknown)
                .with_field("upstream", "unexpected_redirect"));
        }
        let mut headers = HeaderMap::new();
        for (name, value) in response.headers() {
            let text = name.as_str();
            if RESPONSE_HEADERS.contains(&text)
                || RESPONSE_PREFIXES.iter().any(|p| text.starts_with(p))
            {
                headers.append(name, value.clone());
            }
        }
        let request_id = ["request-id", "x-request-id"]
            .iter()
            .find_map(|name| headers.get(*name)?.to_str().ok())
            .and_then(|id| UpstreamRequestId::new(id).ok());
        Ok(UpstreamResponse {
            status: status.as_u16(),
            headers,
            request_id,
            body: Body::Open(Box::new(response)),
            cancel: cancel.clone(),
            trace_id: trace.clone(),
        })
    }

    /// A fresh header set, with the credential added last.
    fn headers(&self, incoming: &HeaderMap, protocol: Protocol) -> Result<HeaderMap, Refusal> {
        let anthropic = protocol == Protocol::AnthropicMessages;
        let mut headers = HeaderMap::new();
        for name in REQUEST_HEADERS {
            if !anthropic && name.starts_with("anthropic-") {
                continue;
            }
            for value in incoming.get_all(name) {
                headers.append(name, value.clone());
            }
        }
        if !headers.contains_key(CONTENT_TYPE) {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
        if anthropic
            && !headers.contains_key(ANTHROPIC_VERSION)
            && let Some(version) = self.destination.api_version()
            && let Ok(version) = HeaderValue::from_str(version)
        {
            headers.insert(ANTHROPIC_VERSION, version);
        }
        // Response bytes are relayed as they arrive, so ask for them plain.
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        if let Some((name, value)) = self.destination.credential(&self.secrets)? {
            headers.insert(name, value);
        }
        Ok(headers)
    }
}

/// The URL of the configured origin, refused if the URL parser would read a
/// different host or port from it, as it does for short IPv4 forms.
fn base_url(destination: &Destination) -> Option<Url> {
    let origin = destination.origin();
    let scheme = if origin.https { "https" } else { "http" };
    let host = if origin.host.contains(':') {
        format!("[{}]", origin.host)
    } else {
        origin.host.clone()
    };
    let url = Url::parse(&format!("{scheme}://{host}:{}", origin.port)).ok()?;
    let parsed = url.host_str()?.trim_matches(['[', ']']);
    let same_host = parsed == origin.host
        || parsed
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|ip| origin.host.parse() == Ok(ip));
    (same_host && url.port_or_known_default() == Some(origin.port)).then_some(url)
}

fn cancelled(trace: &TraceId, delivery: DeliveryState) -> RunError {
    let retry = if delivery == DeliveryState::NotSent {
        RetryClass::Never
    } else {
        RetryClass::Ambiguous
    };
    RunError::new(ErrorCode::Cancelled, trace.clone())
        .with_retry(retry)
        .with_delivery(delivery)
}

/// The error text can hold the URL, so none of it is kept.
fn send_failed(error: &reqwest::Error, trace: &TraceId) -> RunError {
    let failure = RunError::new(ErrorCode::Transport, trace.clone());
    // A connect error covers DNS, TCP and the TLS handshake. All of them end
    // before the request is written, because no connection is reused.
    if !error.is_connect() {
        return failure.with_field("upstream", "no_response");
    }
    let (retry, reason) = if is_tls(error) {
        (RetryClass::Never, "tls_failed")
    } else {
        (RetryClass::Safe, "connect_failed")
    };
    failure
        .with_delivery(DeliveryState::NotSent)
        .with_retry(retry)
        .with_field("upstream", reason)
}

fn is_tls(error: &(dyn StdError + 'static)) -> bool {
    if error.is::<rustls::Error>() {
        return true;
    }
    // An `io::Error` hides the error it wraps from `source`.
    let wrapped = error
        .downcast_ref::<io::Error>()
        .and_then(io::Error::get_ref);
    match wrapped {
        Some(inner) => is_tls(inner),
        None => error.source().is_some_and(is_tls),
    }
}

enum Body {
    Open(Box<Response>),
    Complete,
    Failed(ErrorCode),
}

/// A response head, then its body as the provider sent it. Dropping it closes
/// the connection.
pub struct UpstreamResponse {
    status: u16,
    headers: HeaderMap,
    request_id: Option<UpstreamRequestId>,
    body: Body,
    cancel: CancellationToken,
    trace_id: TraceId,
}

impl UpstreamResponse {
    pub fn status(&self) -> u16 {
        self.status
    }

    /// Only the headers that are safe to show the caller.
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub fn request_id(&self) -> Option<&UpstreamRequestId> {
        self.request_id.as_ref()
    }

    /// The next piece of the body, or `None` once it is complete. A failure is
    /// final, with delivery `Incomplete`.
    ///
    /// A body that the provider ends only by closing the connection cannot be
    /// told apart from a cut one, so a stream still needs its terminal event.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, RunError> {
        let code = match &mut self.body {
            Body::Complete => return Ok(None),
            Body::Failed(code) => *code,
            Body::Open(response) => match self.cancel.run_until_cancelled(response.chunk()).await {
                Some(Ok(Some(bytes))) => return Ok(Some(bytes)),
                Some(Ok(None)) => {
                    self.body = Body::Complete;
                    return Ok(None);
                }
                Some(Err(_)) => ErrorCode::Transport,
                None => ErrorCode::Cancelled,
            },
        };
        Err(self.fail(code))
    }

    /// The whole body, if it is at most `limit` bytes.
    pub async fn read_to_end(mut self, limit: usize) -> Result<Vec<u8>, RunError> {
        let mut body = Vec::new();
        while let Some(chunk) = self.chunk().await? {
            if chunk.len() > limit - body.len() {
                return Err(self.fail(ErrorCode::TooLarge));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Stops reading and describes why.
    fn fail(&mut self, code: ErrorCode) -> RunError {
        self.body = Body::Failed(code);
        let retry = if code == ErrorCode::TooLarge {
            RetryClass::Never
        } else {
            RetryClass::Ambiguous
        };
        RunError::new(code, self.trace_id.clone())
            .with_stage(Stage::Upstream)
            .with_retry(retry)
            .with_delivery(DeliveryState::Incomplete)
    }
}

impl fmt::Debug for UpstreamResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpstreamResponse")
            .field("status", &self.status)
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}
