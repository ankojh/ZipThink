//! Two separate identities for one project: a browser session, opened with a
//! single-use local code, and a native client that holds the project API key.
//! Only SHA-256 hashes of codes, tokens and keys are kept, in memory.

use std::{
    collections::VecDeque,
    fmt,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use axum::{
    Json,
    body::Bytes,
    extract::{Extension, FromRequestParts, Request, State},
    http::{HeaderMap, Method, StatusCode, header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zipthink_core::{Clock, ErrorCode, PrincipalId, ProjectId, TraceId};

use crate::{error::LocalError, router::Site};

/// The request header that carries the CSRF token on browser writes.
pub const CSRF_HEADER: &str = "x-zipthink-csrf";
const API_KEY_HEADER: &str = "x-api-key";
/// How long a login code can be exchanged.
pub(crate) const CODE_TTL: Duration = Duration::from_secs(5 * 60);
/// How long a browser session lasts. Use does not extend it.
pub const SESSION_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Wrong guesses that burn the outstanding code.
const MAX_FAILED_CODES: u32 = 5;
/// A new sign-in beyond this ends the oldest session.
const MAX_SESSIONS: usize = 8;
const MIN_KEY_LEN: usize = 16;

type Digest32 = [u8; 32];

pub(crate) fn digest(secret: &str) -> Digest32 {
    Sha256::digest(secret.as_bytes()).into()
}

pub(crate) fn matches(stored: &Digest32, secret: &str) -> bool {
    stored.ct_eq(&digest(secret)).into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `bytes` random bytes from the operating system, in hex.
pub(crate) fn random_hex<const BYTES: usize>() -> Option<String> {
    let mut bytes = [0u8; BYTES];
    getrandom::fill(&mut bytes).ok()?;
    Some(hex(&bytes))
}

/// The CSRF token of the session that `token` opens. It is derived, so that the
/// holder of the cookie can read it again after a page reload while no token is
/// kept here. One way: it does not reveal the cookie.
pub(crate) fn csrf_token(token: &str) -> String {
    hex(&digest(&format!("zipthink-csrf-v1:{token}")))
}

/// A one-time sign-in code. Show [`Self::expose`] on the private terminal only.
pub struct LoginCode(String);

impl LoginCode {
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn ttl(&self) -> Duration {
        CODE_TTL
    }
}

impl fmt::Debug for LoginCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LoginCode")
    }
}

/// The signed-in browser of this installation.
use zipthink_engine::{BROWSER_PRINCIPAL, Caller};

/// The project API key is unusable. The key is not repeated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectKeyError;

impl fmt::Display for ProjectKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "a project key needs at least {MIN_KEY_LEN} visible ASCII characters"
        )
    }
}

impl std::error::Error for ProjectKeyError {}

/// How the caller proved who it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    /// A signed-in browser. The number tells live sessions apart.
    Browser { session: u64 },
    /// A holder of the project API key.
    Native,
}

/// The authenticated caller, taken from server-side credentials only. Handlers
/// on protected routes receive it as an extractor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub project: ProjectId,
    /// Stable across sign-ins, one per kind of client.
    pub principal: PrincipalId,
    pub client: Client,
}

impl Identity {
    /// Who the engine acts for.
    pub(crate) fn caller(&self) -> Caller {
        Caller {
            principal: self.principal.clone(),
            project: self.project.clone(),
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Identity {
    type Rejection = LocalError;

    /// Refuses a request that no authentication layer has identified.
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, LocalError> {
        parts.extensions.get::<Identity>().cloned().ok_or_else(|| {
            let trace = parts.extensions.get::<TraceId>().cloned();
            let trace = trace.unwrap_or_else(crate::router::trace_id);
            LocalError::new(ErrorCode::Unauthenticated, &trace)
        })
    }
}

struct Code {
    hash: Digest32,
    expires: Duration,
    failures: u32,
}

struct Session {
    number: u64,
    token: Digest32,
    csrf: Digest32,
    expires: Duration,
}

#[derive(Default)]
struct Secrets {
    code: Option<Code>,
    sessions: VecDeque<Session>,
    opened: u64,
}

struct NewSession {
    token: String,
    csrf: String,
}

enum ExchangeError {
    /// Wrong, used, expired or never issued.
    Refused,
    Internal,
}

/// Holds the project's live code, sessions and key hash.
pub struct Authenticator {
    project: ProjectId,
    clock: Arc<dyn Clock>,
    key: Option<Digest32>,
    secrets: Mutex<Secrets>,
}

impl Authenticator {
    /// Without [`Self::with_project_key`], no native client is accepted.
    pub fn new(project: ProjectId, clock: Arc<dyn Clock>) -> Self {
        Self {
            project,
            clock,
            key: None,
            secrets: Mutex::default(),
        }
    }

    pub fn with_project_key(mut self, key: &str) -> Result<Self, ProjectKeyError> {
        if key.len() < MIN_KEY_LEN || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(ProjectKeyError);
        }
        self.key = Some(digest(key));
        Ok(self)
    }

    pub fn accepts_native_clients(&self) -> bool {
        self.key.is_some()
    }

    /// Replaces any outstanding code. `None` if the system cannot supply
    /// randomness or time.
    pub fn issue_code(&self) -> Option<LoginCode> {
        let code = random_hex::<16>()?;
        let expires = self.now()? + CODE_TTL;
        self.secrets().code = Some(Code {
            hash: digest(&code),
            expires,
            failures: 0,
        });
        Some(LoginCode(code))
    }

    fn secrets(&self) -> MutexGuard<'_, Secrets> {
        self.secrets.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now(&self) -> Option<Duration> {
        self.clock.now().ok().map(|moment| moment.monotonic)
    }

    /// Consumes the code and opens a session under one lock, so that one code
    /// opens at most one session.
    fn exchange(&self, code: &str) -> Result<NewSession, ExchangeError> {
        let token = random_hex::<32>().ok_or(ExchangeError::Internal)?;
        let csrf = csrf_token(&token);
        let mut secrets = self.secrets();
        let now = self.now().ok_or(ExchangeError::Internal)?;
        let live = secrets.code.as_mut().ok_or(ExchangeError::Refused)?;
        if now >= live.expires {
            secrets.code = None;
            return Err(ExchangeError::Refused);
        }
        if !matches(&live.hash, code) {
            live.failures += 1;
            if live.failures >= MAX_FAILED_CODES {
                secrets.code = None;
            }
            return Err(ExchangeError::Refused);
        }
        secrets.code = None;
        secrets.sessions.retain(|s| now < s.expires);
        while secrets.sessions.len() >= MAX_SESSIONS {
            secrets.sessions.pop_front();
        }
        secrets.opened += 1;
        let number = secrets.opened;
        secrets.sessions.push_back(Session {
            number,
            token: digest(&token),
            csrf: digest(&csrf),
            expires: now + SESSION_TTL,
        });
        Ok(NewSession { token, csrf })
    }

    /// The live session for a cookie token: its number, its CSRF hash and the
    /// time it has left.
    fn session(&self, token: &str) -> Option<(u64, Digest32, Duration)> {
        let now = self.now()?;
        let hash = digest(token);
        let secrets = self.secrets();
        let mut live = secrets.sessions.iter().filter(|s| now < s.expires);
        live.find(|s| bool::from(s.token.ct_eq(&hash)))
            .map(|s| (s.number, s.csrf, s.expires - now))
    }

    fn revoke(&self, number: u64) {
        self.secrets().sessions.retain(|s| s.number != number);
    }

    fn identity(&self, principal: &str, client: Client) -> Identity {
        Identity {
            project: self.project.clone(),
            principal: PrincipalId::new(principal).expect("a constant ID is valid"),
            client,
        }
    }
}

/// Every value of the named cookie.
pub(crate) fn cookies<'a>(headers: &'a HeaderMap, name: &'a str) -> impl Iterator<Item = &'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(move |pair| pair.trim().split_once('='))
        .filter(move |(key, _)| *key == name)
        .map(|(_, value)| value)
}

/// Whether the request presents a session cookie and an API key at once.
pub(crate) fn mixed_identity(headers: &HeaderMap, cookie_name: &str) -> bool {
    cookies(headers, cookie_name).next().is_some()
        && (headers.contains_key(API_KEY_HEADER) || headers.contains_key(header::AUTHORIZATION))
}

/// The one key a native client sent, as `x-api-key`, a bearer token or both
/// with the same value.
pub(crate) fn presented_key(headers: &HeaderMap) -> Option<&str> {
    let mut keys = Vec::new();
    for value in headers.get_all(API_KEY_HEADER) {
        keys.push(value.to_str().ok()?);
    }
    for value in headers.get_all(header::AUTHORIZATION) {
        let (scheme, key) = value.to_str().ok()?.split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("bearer") {
            return None;
        }
        keys.push(key.trim());
    }
    let first = *keys.first()?;
    keys.iter().all(|key| *key == first).then_some(first)
}

/// Guards control routes: a live session, and on a write the exact `Origin`
/// and the session's CSRF token.
pub(crate) async fn require_browser(
    State(site): State<Arc<Site>>,
    Extension(trace): Extension<TraceId>,
    mut request: Request,
    next: Next,
) -> Response {
    if let Some(remote) = &site.remote {
        return remote.guard(request, next, false, &trace).await;
    }
    let headers = request.headers();
    let session = cookies(headers, &site.cookie).find_map(|token| site.auth.session(token));
    let Some((number, csrf, _)) = session else {
        return LocalError::new(ErrorCode::Unauthenticated, &trace).into_response();
    };
    if !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) {
        let denied = |field, reason| {
            LocalError::new(ErrorCode::Denied, &trace)
                .with_field(field, reason)
                .into_response()
        };
        // A foreign origin was already refused for every request.
        if !headers.contains_key(header::ORIGIN) {
            return denied("origin", "required");
        }
        let token = headers.get(CSRF_HEADER).and_then(|v| v.to_str().ok());
        if !token.is_some_and(|token| matches(&csrf, token)) {
            return denied("csrf", "invalid_token");
        }
    }
    let client = Client::Browser { session: number };
    let identity = site.auth.identity(BROWSER_PRINCIPAL, client);
    request.extensions_mut().insert(identity);
    next.run(request).await
}

/// Guards native routes. With no configured key, every request is refused.
pub(crate) async fn require_key(
    State(site): State<Arc<Site>>,
    Extension(trace): Extension<TraceId>,
    mut request: Request,
    next: Next,
) -> Response {
    if let Some(remote) = &site.remote {
        return remote.guard(request, next, true, &trace).await;
    }
    if !has_project_key(&site.auth, request.headers()) {
        return LocalError::new(ErrorCode::Unauthenticated, &trace).into_response();
    }
    let identity = site.auth.identity("prn_local_client", Client::Native);
    request.extensions_mut().insert(identity);
    next.run(request).await
}

/// The project API key, or else a browser session with its write checks. A
/// browser never attaches the key by itself, so it needs no CSRF token.
pub(crate) async fn require_local(
    site: State<Arc<Site>>,
    trace: Extension<TraceId>,
    request: Request,
    next: Next,
) -> Response {
    if has_project_key(&site.auth, request.headers())
        || (site.remote.is_some() && presented_key(request.headers()).is_some())
    {
        require_key(site, trace, request, next).await
    } else {
        require_browser(site, trace, request, next).await
    }
}

/// Whether the request carries the project API key.
pub(crate) fn has_project_key(auth: &Authenticator, headers: &HeaderMap) -> bool {
    match (&auth.key, presented_key(headers)) {
        (Some(stored), Some(key)) => matches(stored, key),
        _ => false,
    }
}

/// `Secure` is absent because loopback is served over plain HTTP.
fn cookie(name: &str, value: &str, max_age: u64) -> String {
    format!("{name}={value}; HttpOnly; SameSite=Strict; Path=/zipthink/v1; Max-Age={max_age}")
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SignIn {
    code: String,
}

/// `POST /zipthink/v1/session`.
pub(crate) async fn sign_in(
    State(site): State<Arc<Site>>,
    Extension(trace): Extension<TraceId>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, LocalError> {
    if !headers.contains_key(header::ORIGIN) {
        return Err(LocalError::new(ErrorCode::Denied, &trace).with_field("origin", "required"));
    }
    let Ok(SignIn { code }) = serde_json::from_slice(&body) else {
        return Err(LocalError::new(ErrorCode::MalformedRequest, &trace)
            .with_field("body", "expected_code"));
    };
    let session = site.auth.exchange(&code).map_err(|error| {
        let code = match error {
            ExchangeError::Refused => ErrorCode::Unauthenticated,
            ExchangeError::Internal => ErrorCode::Internal,
        };
        LocalError::new(code, &trace)
    })?;
    let set = cookie(&site.cookie, &session.token, SESSION_TTL.as_secs());
    let body = Json(serde_json::json!({
        "project_id": site.auth.project,
        "csrf_token": session.csrf,
        "expires_in_seconds": SESSION_TTL.as_secs(),
    }));
    let headers = [
        (header::SET_COOKIE, set),
        (header::CACHE_CONTROL, "no-store".into()),
    ];
    Ok((headers, body).into_response())
}

/// `GET /zipthink/v1/session`, behind [`require_browser`]: what a reloaded page
/// needs, for the holder of the session cookie only. A browser that says the
/// request comes from anywhere but this origin is refused, another port of the
/// same host included.
pub(crate) async fn read_session(
    State(site): State<Arc<Site>>,
    Extension(trace): Extension<TraceId>,
    headers: HeaderMap,
) -> Result<Response, LocalError> {
    let mut fetch_sites = headers.get_all("sec-fetch-site").iter();
    if fetch_sites.any(|from| from.as_bytes() != b"same-origin") {
        let error = LocalError::new(ErrorCode::Denied, &trace);
        return Err(error.with_field("sec-fetch-site", "not_allowed"));
    }
    let (token, left) = cookies(&headers, &site.cookie)
        .find_map(|token| {
            let (_, _, left) = site.auth.session(token)?;
            Some((token, left))
        })
        .ok_or_else(|| LocalError::new(ErrorCode::Unauthenticated, &trace))?;
    let body = Json(serde_json::json!({
        "project_id": site.auth.project,
        "csrf_token": csrf_token(token),
        "expires_in_seconds": left.as_secs(),
    }));
    Ok(([(header::CACHE_CONTROL, "no-store")], body).into_response())
}

/// `DELETE /zipthink/v1/session`, behind [`require_browser`].
pub(crate) async fn sign_out(State(site): State<Arc<Site>>, identity: Identity) -> Response {
    if let Client::Browser { session } = identity.client {
        site.auth.revoke(session);
    }
    let headers = [
        (header::SET_COOKIE, cookie(&site.cookie, "", 0)),
        (header::CACHE_CONTROL, "no-store".into()),
    ];
    (StatusCode::NO_CONTENT, headers).into_response()
}
