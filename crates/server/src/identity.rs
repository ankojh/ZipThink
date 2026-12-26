//! Authorization code + PKCE. Only the configured TLS terminator can reach
//! this loopback backend. It authenticates the hop, never the user.
use crate::{
    access::{self, Access},
    auth::{self, Client, Identity, csrf_token, digest, random_hex},
    error::LocalError,
    router::Site,
};
use axum::{
    Json, Router,
    body::Body,
    extract::{MatchedPath, Request, State},
    http::{HeaderMap, StatusCode, Uri, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use futures_util::{StreamExt, stream};
use openidconnect::{
    AuthorizationCode, ClientId, CsrfToken, EndpointMaybeSet, EndpointNotSet, EndpointSet,
    IssuerUrl, Nonce, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, TokenResponse,
    core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata},
    reqwest,
};
use std::{
    collections::HashMap,
    ffi::OsString,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use zipthink_core::{ErrorCode, PrincipalId, ProjectId, TraceId};
use zipthink_store::SqliteStore;

type Provider = CoreClient<
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;
const LOGIN: &str = "__Host-zt-login";
pub(crate) const SESSION: &str = "__Host-zt-session";
const PIN: &str = "x-zipthink-terminator";
type Hash = [u8; 32];
struct Pending {
    state: String,
    nonce: Nonce,
    verifier: PkceCodeVerifier,
    expires: i64,
}
#[derive(Clone)]
struct Session {
    principal: PrincipalId,
    expires: i64,
}

pub struct Remote {
    pub(crate) origin: String,
    provider: Provider,
    http: reqwest::Client,
    pin: Hash,
    access: Access,
    pending: Mutex<HashMap<Hash, Pending>>,
    sessions: Mutex<HashMap<Hash, Session>>,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(i64::MAX, |t| t.as_secs() as i64)
}
fn cookie(name: &str, value: &str, seconds: i64) -> String {
    format!("{name}={value}; Path=/; Max-Age={seconds}; Secure; HttpOnly; SameSite=Lax")
}
fn one<'a>(headers: &'a HeaderMap, name: &'static str) -> Option<&'a str> {
    let mut all = auth::cookies(headers, name);
    let first = all.next()?;
    all.next().is_none().then_some(first)
}

// Keep extractor diagnostics (including unrecognized submitted fields) out of
// control errors. Only apply this layer to our own identity endpoints.
async fn safe_error(
    axum::Extension(trace): axum::Extension<TraceId>,
    request: Request,
    next: Next,
) -> Response {
    let response = next.run(request).await;
    let code = match response.status() {
        StatusCode::BAD_REQUEST
        | StatusCode::UNSUPPORTED_MEDIA_TYPE
        | StatusCode::UNPROCESSABLE_ENTITY => ErrorCode::MalformedRequest,
        StatusCode::UNAUTHORIZED => ErrorCode::Unauthenticated,
        StatusCode::FORBIDDEN => ErrorCode::Denied,
        StatusCode::PAYLOAD_TOO_LARGE => ErrorCode::TooLarge,
        StatusCode::TOO_MANY_REQUESTS => ErrorCode::Capacity,
        StatusCode::SERVICE_UNAVAILABLE => ErrorCode::StoreUnavailable,
        _ => return response,
    };
    LocalError::new(code, &trace).into_response()
}

impl Remote {
    /// Validate all prerequisites before binding. No fallback to local login.
    pub async fn open(
        project: ProjectId,
        store: Arc<SqliteStore>,
        env: &dyn Fn(&str) -> Option<OsString>,
    ) -> Option<Self> {
        let setting = |key: &str| {
            env(key)?
                .into_string()
                .ok()
                .filter(|v| !v.trim().is_empty())
        };
        let origin = setting("ZIPTHINK_PUBLIC_ORIGIN")?;
        let url = reqwest::Url::parse(&origin).ok()?;
        if url.scheme() != "https" || url.origin().ascii_serialization() != origin {
            return None;
        }
        let pin = setting("ZIPTHINK_TERMINATOR_PIN")?;
        if pin.len() != 64 || !pin.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let issuer = IssuerUrl::new(setting("ZIPTHINK_OIDC_ISSUER")?).ok()?;
        if issuer.url().scheme() != "https"
            || issuer.url().query().is_some()
            || issuer.url().fragment().is_some()
        {
            return None;
        }
        let client = setting("ZIPTHINK_OIDC_CLIENT")?;
        let admin = setting("ZIPTHINK_ADMIN_SUBJECT")?;
        if admin.len() > 255 || admin.chars().any(char::is_control) {
            return None;
        }
        let mut builder = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10));
        if let Some(path) = env("ZIPTHINK_OIDC_CA") {
            builder = builder.add_root_certificate(
                reqwest::Certificate::from_pem(&std::fs::read(path).ok()?).ok()?,
            );
        }
        let http = builder.build().ok()?;
        let meta = CoreProviderMetadata::discover_async(issuer.clone(), &http)
            .await
            .ok()?;
        if meta.authorization_endpoint().url().scheme() != "https"
            || meta.token_endpoint()?.url().scheme() != "https"
        {
            return None;
        }
        let provider =
            CoreClient::from_provider_metadata(meta, ClientId::new(client.clone()), None)
                .set_redirect_uri(
                    RedirectUrl::new(format!("{origin}/zipthink/v1/oidc/callback")).ok()?,
                );
        let revoked = Arc::new(store.access_revocations().await.ok()?);
        let access = Access {
            project,
            store,
            revoked,
        };
        access
            .initialize(issuer.to_string(), client, admin)
            .await
            .ok()?;
        Some(Self {
            origin,
            provider,
            http,
            pin: digest(&pin),
            access,
            pending: Mutex::default(),
            sessions: Mutex::default(),
        })
    }

    pub(crate) fn trusted(&self, headers: &mut HeaderMap) -> bool {
        let valid = headers.get_all(PIN).iter().count() == 1
            && headers
                .remove(PIN)
                .and_then(|v| v.to_str().ok().map(|s| auth::matches(&self.pin, s)))
                == Some(true);
        valid
            && !headers.keys().any(|k| {
                k.as_str().starts_with("x-forwarded-")
                    || matches!(
                        k.as_str(),
                        "forwarded" | "x-remote-user" | "x-auth-request-user"
                    )
            })
    }

    pub(crate) fn routes(self: &Arc<Self>, site: &Arc<Site>, routes: Router) -> Router {
        let admin = Router::new()
            .route("/access", get(access::list).post(access::change))
            .with_state(self.access.clone());
        let session = Router::new()
            .route("/session", get(read).delete(logout))
            .with_state(self.clone());
        routes
            .merge(
                admin
                    .merge(session)
                    .route_layer(axum::middleware::from_fn(safe_error)),
            )
            .route_layer(axum::middleware::from_fn_with_state(
                site.clone(),
                auth::require_browser,
            ))
            .merge(
                Router::new()
                    .route("/oidc/login", get(login))
                    .route("/oidc/callback", get(callback))
                    .with_state(self.clone())
                    .route_layer(axum::middleware::from_fn(safe_error)),
            )
    }

    fn session(&self, id: &Hash) -> Option<Session> {
        self.sessions
            .lock()
            .ok()?
            .get(id)
            .filter(|s| s.expires > now())
            .cloned()
    }

    pub(crate) async fn guard(
        self: &Arc<Self>,
        mut request: Request,
        next: Next,
        native: bool,
        trace: &TraceId,
    ) -> Response {
        let refuse = |code| LocalError::new(code, trace).into_response();
        let headers = request.headers();
        let (principal, client, session) = if native {
            let Some(key) = auth::presented_key(headers) else {
                return refuse(ErrorCode::Unauthenticated);
            };
            let Some(id) = self.access.token(key).await else {
                return refuse(ErrorCode::Unauthenticated);
            };
            (id, Client::Native, None)
        } else {
            let Some(token) = one(headers, SESSION) else {
                return refuse(ErrorCode::Unauthenticated);
            };
            let hash = digest(token);
            let Some(s) = self.session(&hash) else {
                return refuse(ErrorCode::Unauthenticated);
            };
            if request.method() != "GET"
                && (!headers.contains_key(header::ORIGIN)
                    || headers
                        .get(auth::CSRF_HEADER)
                        .is_none_or(|v| v.as_bytes() != csrf_token(token).as_bytes()))
            {
                return refuse(ErrorCode::Denied);
            }
            (
                s.principal,
                Client::Browser {
                    session: u64::from_be_bytes(hash[..8].try_into().unwrap()),
                },
                Some(hash),
            )
        };
        let Some(grant) = self.access.grant(&principal).await else {
            return refuse(ErrorCode::Unauthenticated);
        };
        let path = request
            .extensions()
            .get::<MatchedPath>()
            .map_or("", MatchedPath::as_str);
        // Service credentials have a fixed execution scope, even on routes
        // that also accept a browser or a local key.
        if (native
            && !matches!(
                path,
                "/v1/messages" | "/v1/chat/completions" | "/v1/responses" | "/zipthink/v1/preview"
            ))
            || !grant.allows(request.method().as_str(), path)
            || (headers.contains_key("x-zipthink-bypass") && grant.role != "admin")
        {
            return refuse(ErrorCode::Denied);
        }
        request.extensions_mut().insert(Identity {
            project: self.access.project.clone(),
            principal,
            client,
        });
        request.extensions_mut().insert(grant.clone());
        let response = next.run(request).await;
        if response.status() == StatusCode::NO_CONTENT
            || response
                .extensions()
                .get::<access::Acknowledgement>()
                .is_some()
        {
            return response;
        }
        // Revalidate before releasing each frame, including buffered events.
        let remote = self.clone();
        let (parts, body) = response.into_parts();
        let checked = stream::unfold(body.into_data_stream(), move |mut body| {
            let remote = remote.clone();
            let id = grant.principal.clone();
            async move {
                loop {
                    let item = tokio::time::timeout(Duration::from_secs(1), body.next()).await;
                    if session.is_some_and(|s| remote.session(&s).is_none())
                        || remote.access.grant(&id).await.is_none()
                    {
                        return None;
                    }
                    if let Ok(frame) = item {
                        return Some((frame?, body));
                    }
                }
            }
        });
        Response::from_parts(parts, Body::from_stream(checked))
    }
}

async fn login(State(remote): State<Arc<Remote>>) -> Result<Response, StatusCode> {
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let (url, state, nonce) = remote
        .provider
        .authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .set_pkce_challenge(challenge)
        .url();
    let token = random_hex::<32>().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let mut pending = remote.pending.lock().unwrap();
    pending.retain(|_, p| p.expires > now());
    if pending.len() >= 512 {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    pending.insert(
        digest(&token),
        Pending {
            state: state.secret().clone(),
            nonce,
            verifier,
            expires: now() + 300,
        },
    );
    Ok((
        [(header::SET_COOKIE, cookie(LOGIN, &token, 300))],
        Redirect::to(url.as_str()),
    )
        .into_response())
}

async fn callback(
    State(remote): State<Arc<Remote>>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, StatusCode> {
    let denied = StatusCode::UNAUTHORIZED;
    let key = one(&headers, LOGIN).ok_or(denied)?;
    let pending = remote
        .pending
        .lock()
        .unwrap()
        .remove(&digest(key))
        .ok_or(denied)?;
    let mut query = HashMap::new();
    for (k, v) in form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        if query.insert(k, v).is_some() {
            return Err(denied);
        }
    }
    if query.contains_key("error")
        || pending.expires <= now()
        || query.get("state").is_none_or(|s| s != &pending.state)
    {
        return Err(denied);
    }
    let code = AuthorizationCode::new(query.remove("code").ok_or(denied)?.into_owned());
    let response = remote
        .provider
        .exchange_code(code)
        .map_err(|_| denied)?
        .set_pkce_verifier(pending.verifier)
        .request_async(&remote.http)
        .await
        .map_err(|_| denied)?;
    let claims = response
        .id_token()
        .ok_or(denied)?
        .claims(&remote.provider.id_token_verifier(), &pending.nonce)
        .map_err(|_| denied)?;
    if claims
        .authorized_party()
        .is_some_and(|party| party != remote.provider.client_id())
    {
        return Err(denied);
    }
    let principal = remote
        .access
        .member(claims.subject().as_str())
        .await
        .ok_or(denied)?;
    let expires = claims.expiration().timestamp().min(now() + 28800);
    let token = random_hex::<32>().ok_or(denied)?;
    let mut sessions = remote.sessions.lock().unwrap();
    sessions.retain(|_, s| s.expires > now());
    if let Some(old) = one(&headers, SESSION) {
        sessions.remove(&digest(old));
    }
    if sessions.len() >= 4096 || expires <= now() {
        return Err(denied);
    }
    sessions.insert(digest(&token), Session { principal, expires });
    Ok((
        [(header::SET_COOKIE, cookie(SESSION, &token, expires - now()))],
        Redirect::to("/setup"),
    )
        .into_response())
}

async fn read(
    State(remote): State<Arc<Remote>>,
    axum::Extension(grant): axum::Extension<access::Grant>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    if headers
        .get_all("sec-fetch-site")
        .iter()
        .any(|v| v != "same-origin")
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let token = one(&headers, SESSION).ok_or(StatusCode::UNAUTHORIZED)?;
    let s = remote
        .session(&digest(token))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    Ok(Json(serde_json::json!({
        "project_id": remote.access.project,
        "csrf_token": csrf_token(token),
        "expires_in_seconds": (s.expires.min(grant.expires)-now()).max(0),
        "remote_role": grant.role,
    }))
    .into_response())
}
async fn logout(State(remote): State<Arc<Remote>>, headers: HeaderMap) -> Response {
    if let Some(token) = one(&headers, SESSION) {
        remote.sessions.lock().unwrap().remove(&digest(token));
    }
    (
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, cookie(SESSION, "", 0))],
    )
        .into_response()
}
