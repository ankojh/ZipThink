//! Independent health, control and native routers, the web fallback, and the
//! checks that run on every request before a body reaches a handler.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Extension, MatchedPath, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use http_body_util::{BodyExt, LengthLimitError, Limited};
use tower::ServiceExt;
use zipthink_core::{ErrorCode, TraceId};

use crate::{
    auth::{self, Authenticator},
    error::LocalError,
    listener::{Listener, Shutdown},
};

/// Largest request body a handler can receive by default.
pub const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
/// The response header that names the run or request.
pub const TRACE_HEADER: &str = "x-zipthink-trace-id";
/// First path segments that the web app never answers.
const API_SEGMENTS: [&str; 4] = ["zipthink", "v1", "healthz", "readyz"];
const BODY_TIMEOUT: Duration = Duration::from_secs(30);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// What an access log may hold: no path, query, header or body text.
#[derive(Debug)]
pub struct Access<'a> {
    pub trace_id: &'a TraceId,
    pub method: &'a Method,
    /// The route template, or `None` if no route matched.
    pub route: Option<&'a str>,
    pub status: u16,
}

type AccessLog = Box<dyn Fn(&Access<'_>) + Send + Sync>;

/// What the request checks need once the address is known.
pub(crate) struct Site {
    pub remote: Option<Arc<crate::Remote>>,
    pub auth: Arc<Authenticator>,
    /// Cookies are not separated by port, so the name carries it.
    pub cookie: String,
    hosts: Vec<String>,
    origin: String,
    max_request_bytes: usize,
    route_limits: Vec<(&'static str, usize)>,
    access_log: Option<AccessLog>,
}

/// The gateway before it has an address.
pub struct Gateway {
    remote: Option<Arc<crate::Remote>>,
    auth: Arc<Authenticator>,
    control: Router,
    local_browser: Router,
    local: Router,
    native: Router,
    web: Router,
    ready: bool,
    max_request_bytes: usize,
    route_limits: Vec<(&'static str, usize)>,
    drain_timeout: Duration,
    access_log: Option<AccessLog>,
}

impl Gateway {
    pub fn new(auth: Arc<Authenticator>) -> Self {
        Self {
            remote: None,
            auth,
            control: Router::new(),
            local_browser: Router::new(),
            local: Router::new(),
            native: Router::new(),
            web: Router::new().fallback(placeholder),
            ready: true,
            max_request_bytes: MAX_REQUEST_BYTES,
            route_limits: Vec::new(),
            drain_timeout: DRAIN_TIMEOUT,
            access_log: None,
        }
    }

    pub fn local_auth(&self) -> Option<Arc<Authenticator>> {
        self.remote.is_none().then(|| self.auth.clone())
    }

    pub fn remote(mut self, remote: Option<crate::Remote>) -> Self {
        self.remote = remote.map(Arc::new);
        self
    }

    /// Adds browser routes, with paths relative to `/zipthink/v1`. Each needs a
    /// live session, and a write also needs `Origin` and the CSRF token.
    pub fn control_routes(mut self, routes: Router) -> Self {
        self.control = self.control.merge(routes);
        self
    }

    /// Adds browser-only routes that are never mounted in remote mode, with
    /// paths relative to `/zipthink/v1`. Each needs a live browser session,
    /// and a write also needs `Origin` and the CSRF token.
    pub fn local_browser_routes(mut self, routes: Router) -> Self {
        self.local_browser = self.local_browser.merge(routes);
        self
    }

    /// Adds routes for the browser and the command line, with paths relative
    /// to `/zipthink/v1`. Each needs the project API key, or a live session as
    /// [`control_routes`](Self::control_routes) does.
    pub fn local_routes(mut self, routes: Router) -> Self {
        self.local = self.local.merge(routes);
        self
    }

    /// Adds native provider routes, with full paths under `/v1`. Each needs the
    /// project API key.
    pub fn native_routes(mut self, routes: Router) -> Self {
        self.native = self.native.merge(routes);
        self
    }

    /// Replaces the web app, which answers only outside the API prefixes. It
    /// is public: serve no project data from it.
    pub fn web_app(mut self, routes: Router) -> Self {
        self.web = routes;
        self
    }

    /// What `/readyz` reports while the gateway is not stopping.
    pub fn ready(mut self, ready: bool) -> Self {
        self.ready = ready;
        self
    }

    pub fn max_request_bytes(mut self, bytes: usize) -> Self {
        self.max_request_bytes = bytes;
        self
    }

    /// A different body limit for the native route at exactly `path`. Only a
    /// caller with the project key gets it.
    pub fn route_body_limit(mut self, path: &'static str, bytes: usize) -> Self {
        self.route_limits.push((path, bytes));
        self
    }

    /// How long a shutdown waits for requests in flight.
    pub fn drain_timeout(mut self, timeout: Duration) -> Self {
        self.drain_timeout = timeout;
        self
    }

    pub fn access_log(mut self, log: impl Fn(&Access<'_>) + Send + Sync + 'static) -> Self {
        self.access_log = Some(Box::new(log));
        self
    }

    /// Serves until `shutdown` is triggered, then drains and releases the port.
    /// Handlers can take `Extension<Shutdown>` to end long responses.
    pub async fn serve(self, listener: Listener, shutdown: Shutdown) {
        let drain = self.drain_timeout;
        let router = self.router(listener.addr(), shutdown.clone());
        listener.serve(router, shutdown, drain).await;
    }

    fn router(self, address: SocketAddr, shutdown: Shutdown) -> Router {
        // Only the literal bound address is this gateway. `localhost` is
        // refused: it may resolve elsewhere, and it is a separate origin.
        let authority = address.to_string();
        // A browser leaves out the default port.
        let short = authority.strip_suffix(":80").unwrap_or(&authority);
        let mut site = Site {
            remote: self.remote,
            auth: self.auth,
            cookie: format!("zipthink_session_{}", address.port()),
            origin: format!("http://{short}"),
            hosts: vec![short.to_owned(), authority.clone()],
            max_request_bytes: self.max_request_bytes,
            route_limits: self.route_limits,
            access_log: self.access_log,
        };
        if let Some(remote) = &site.remote {
            site.hosts = vec![remote.origin[8..].to_owned()];
            site.origin = remote.origin.clone();
            site.cookie = crate::identity::SESSION.into();
        }
        let site = Arc::new(site);
        Router::new()
            .merge(health_router(self.ready))
            .nest(
                "/zipthink/v1",
                control_router(&site, self.control, self.local_browser, self.local),
            )
            .merge(native_router(&site, self.native))
            .fallback(fallback)
            .method_not_allowed_fallback(not_found)
            .layer(Extension(self.web))
            .layer(Extension(shutdown))
            .layer(middleware::from_fn_with_state(site.clone(), limit_body))
            .layer(middleware::from_fn_with_state(site.clone(), check_source))
            .layer(middleware::from_fn_with_state(site, trace))
    }
}

/// Public and content-free: a status and nothing else.
fn health_router(ready: bool) -> Router {
    let health = || async { Json(serde_json::json!({ "status": "ok" })) };
    let readiness = move |Extension(shutdown): Extension<Shutdown>| async move {
        let (status, text) = if ready && !shutdown.is_triggered() {
            (StatusCode::OK, "ready")
        } else {
            (StatusCode::SERVICE_UNAVAILABLE, "not_ready")
        };
        (status, Json(serde_json::json!({ "status": text })))
    };
    Router::new()
        .route("/healthz", get(health))
        .route("/readyz", get(readiness))
}

fn control_router(
    site: &Arc<Site>,
    routes: Router,
    local_browser: Router,
    local: Router,
) -> Router {
    let guard = middleware::from_fn_with_state(site.clone(), auth::require_browser);
    let protected = if let Some(remote) = &site.remote {
        // Local-browser-only routes (such as CLI accounts) are never mounted in remote mode.
        remote.routes(site, routes)
    } else {
        Router::new()
            .route("/session", get(auth::read_session).delete(auth::sign_out))
            .with_state(site.clone())
            .merge(routes)
            .merge(local_browser)
            .route_layer(guard)
    };
    let local = if local.has_routes() {
        let guard = middleware::from_fn_with_state(site.clone(), auth::require_local);
        local.route_layer(guard)
    } else {
        local
    };
    if site.remote.is_some() {
        return protected.merge(local);
    }
    Router::new()
        .route("/session", post(auth::sign_in))
        .with_state(site.clone())
        .merge(protected)
        .merge(local)
}

fn native_router(site: &Arc<Site>, routes: Router) -> Router {
    if !routes.has_routes() {
        return routes;
    }
    let guard = middleware::from_fn_with_state(site.clone(), auth::require_key);
    routes.route_layer(guard)
}

pub(crate) fn trace_id() -> TraceId {
    TraceId::generate()
        .unwrap_or_else(|_| TraceId::new("trc_unavailable").expect("a constant ID is valid"))
}

async fn trace(State(site): State<Arc<Site>>, mut request: Request, next: Next) -> Response {
    let trace = trace_id();
    request.extensions_mut().insert(trace.clone());
    let method = request.method().clone();
    let route = request.extensions().get::<MatchedPath>().cloned();
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    if site.remote.is_some() {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
    }
    if let Ok(value) = HeaderValue::from_str(trace.as_str()) {
        headers.insert(TRACE_HEADER, value);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Some(log) = &site.access_log {
        log(&Access {
            trace_id: &trace,
            method: &method,
            route: route.as_ref().map(MatchedPath::as_str),
            status: response.status().as_u16(),
        });
    }
    response
}

/// Exact `Host` (against DNS rebinding), exact `Origin` when one is sent, and
/// one identity at most.
async fn check_source(
    State(site): State<Arc<Site>>,
    Extension(trace): Extension<TraceId>,
    mut request: Request,
    next: Next,
) -> Response {
    let refused = |code, field, reason| {
        LocalError::new(code, &trace)
            .with_field(field, reason)
            .into_response()
    };
    if site
        .remote
        .as_ref()
        .is_some_and(|r| !r.trusted(request.headers_mut()))
    {
        return refused(ErrorCode::Denied, "host", "not_allowed");
    }
    let headers = request.headers();
    if !host_matches(&site, headers, request.uri()) {
        return refused(ErrorCode::Denied, "host", "not_allowed");
    }
    let mut origins = headers.get_all(header::ORIGIN).iter();
    if let Some(origin) = origins.next()
        && (origin.as_bytes() != site.origin.as_bytes() || origins.next().is_some())
    {
        return refused(ErrorCode::Denied, "origin", "not_allowed");
    }
    if auth::mixed_identity(headers, &site.cookie) {
        let code = ErrorCode::MalformedRequest;
        return refused(code, "authorization", "mixed_identity");
    }
    next.run(request).await
}

fn host_matches(site: &Site, headers: &HeaderMap, uri: &Uri) -> bool {
    let allowed = |host: &[u8]| site.hosts.iter().any(|h| h.as_bytes() == host);
    let mut hosts = headers.get_all(header::HOST).iter();
    let one = hosts.next().is_some_and(|h| allowed(h.as_bytes())) && hosts.next().is_none();
    // An absolute request target carries its own authority.
    one && uri
        .authority()
        .is_none_or(|a| allowed(a.as_str().as_bytes()))
}

/// Reads the whole body within the limit, so that no handler runs for an
/// oversized one, with or without `Content-Length`.
async fn limit_body(
    State(site): State<Arc<Site>>,
    Extension(trace): Extension<TraceId>,
    request: Request,
    next: Next,
) -> Response {
    // A larger limit means more memory, so it takes the key first.
    let limit = site
        .route_limits
        .iter()
        .find(|(path, _)| {
            *path == request.uri().path() && auth::has_project_key(&site.auth, request.headers())
        })
        .map_or(site.max_request_bytes, |(_, bytes)| *bytes);
    let too_large = || LocalError::new(ErrorCode::TooLarge, &trace).into_response();
    let unread = || {
        LocalError::new(ErrorCode::MalformedRequest, &trace)
            .with_field("body", "incomplete")
            .into_response()
    };
    let (parts, body) = request.into_parts();
    if axum::body::HttpBody::size_hint(&body).lower() > limit as u64 {
        return too_large();
    }
    let read = tokio::time::timeout(BODY_TIMEOUT, Limited::new(body, limit).collect());
    let bytes: Bytes = match read.await {
        Ok(Ok(body)) => body.to_bytes(),
        Ok(Err(error)) if error.is::<LengthLimitError>() => return too_large(),
        _ => return unread(),
    };
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

async fn not_found(Extension(trace): Extension<TraceId>) -> LocalError {
    LocalError::new(ErrorCode::NotFound, &trace)
}

async fn fallback(
    Extension(web): Extension<Router>,
    Extension(trace): Extension<TraceId>,
    request: Request,
) -> Response {
    let mut segments = request.uri().path().split('/').filter(|s| !s.is_empty());
    if segments.next().is_some_and(|s| API_SEGMENTS.contains(&s)) {
        return LocalError::new(ErrorCode::NotFound, &trace).into_response();
    }
    match web.oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    }
}

/// Answers when no web app was given.
async fn placeholder(method: Method, Extension(trace): Extension<TraceId>) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return LocalError::new(ErrorCode::NotFound, &trace).into_response();
    }
    Html("<!doctype html><title>ZipThink</title><p>ZipThink is running without the web app.</p>")
        .into_response()
}
