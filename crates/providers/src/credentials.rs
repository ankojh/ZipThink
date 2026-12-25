//! What a configured connection may be asked to do, and its server credential.

use std::{collections::BTreeSet, ffi::OsString, fmt, sync::Arc};

#[cfg(feature = "http")]
use http::header::{AUTHORIZATION, HeaderName, HeaderValue};
use zipthink_core::{
    ErrorCode, Protocol, RetryClass, RunError, Stage, TraceId,
    config::{
        AuthKind, Connection, Endpoint, LOCAL_PROVIDER, LocalProfile, MOCK_PROVIDER, stays_local,
    },
    policy::{Alias, PolicyV1},
};

/// Reads one server variable. Injected so tests can see when it is called.
pub type SecretLookup = Arc<dyn Fn(&str) -> Option<OsString> + Send + Sync>;

/// The process environment.
pub fn environment_lookup() -> SecretLookup {
    Arc::new(|name| std::env::var_os(name))
}

/// The configured name of a connection.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConnectionId(Alias);

impl ConnectionId {
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Display for ConnectionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why nothing was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    UnsupportedProvider,
    UnsupportedAuth,
    /// The connection has no origin: an in-process mock.
    NoOrigin,
    HttpsRequired,
    UnsupportedProtocol,
    /// The caller expected another scheme, host or port.
    OriginMismatch,
    ConnectionNotAllowed,
    /// `privacy.local_only` is on and the destination is not on this machine.
    LocalOnly,
    ModelNotAllowed,
    DataClassNotAllowed,
    CredentialMissing,
    /// The value cannot be sent as a header.
    CredentialInvalid,
    /// The HTTP client could not be built, for example without trusted roots.
    ClientUnavailable,
}

impl Refusal {
    pub fn field(self) -> &'static str {
        match self {
            Self::UnsupportedProvider => "connection.provider",
            Self::UnsupportedAuth => "connection.auth",
            Self::NoOrigin | Self::HttpsRequired | Self::OriginMismatch => "connection.base_url",
            Self::UnsupportedProtocol => "protocol",
            Self::ConnectionNotAllowed => "policy.privacy.allowed_connections",
            Self::LocalOnly => "policy.privacy.local_only",
            Self::ModelNotAllowed => "model",
            Self::DataClassNotAllowed => "data_class",
            Self::CredentialMissing | Self::CredentialInvalid => "connection.credential",
            Self::ClientUnavailable => "connection",
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Self::UnsupportedProvider => "unsupported_provider",
            Self::UnsupportedAuth => "unsupported_auth",
            Self::NoOrigin => "no_origin",
            Self::HttpsRequired => "https_required",
            Self::UnsupportedProtocol => "unsupported_protocol",
            Self::OriginMismatch => "origin_mismatch",
            Self::ConnectionNotAllowed => "not_allowed_by_policy",
            Self::LocalOnly => "destination_is_not_local",
            Self::ModelNotAllowed => "model_not_allowed",
            Self::DataClassNotAllowed => "data_class_not_allowed",
            Self::CredentialMissing => "missing",
            Self::CredentialInvalid => "invalid",
            Self::ClientUnavailable => "client_unavailable",
        }
    }

    /// A run error that says nothing was sent.
    pub fn into_run_error(self, trace_id: TraceId) -> RunError {
        let (code, stage) = match self {
            Self::ConnectionNotAllowed
            | Self::LocalOnly
            | Self::ModelNotAllowed
            | Self::DataClassNotAllowed
            | Self::OriginMismatch
            | Self::HttpsRequired => (ErrorCode::Denied, Stage::Policy),
            Self::CredentialMissing | Self::CredentialInvalid => {
                (ErrorCode::Denied, Stage::Dispatch)
            }
            Self::UnsupportedProvider
            | Self::UnsupportedAuth
            | Self::NoOrigin
            | Self::UnsupportedProtocol
            | Self::ClientUnavailable => (ErrorCode::Unsupported, Stage::Dispatch),
        };
        RunError::new(code, trace_id)
            .with_stage(stage)
            .with_retry(RetryClass::Never)
            .with_field(self.field(), self.reason())
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field(), self.reason())
    }
}

impl std::error::Error for Refusal {}

/// What one dispatch wants from a destination.
#[derive(Clone, Copy)]
pub struct Ask<'a> {
    pub protocol: Protocol,
    /// The model as the client requested it.
    pub model: Option<&'a str>,
    pub data_class: &'a str,
    /// An origin the caller resolved earlier and requires again. It is only
    /// compared; it never chooses where bytes go.
    pub origin: Option<&'a str>,
}

/// One connection's fixed destination. It holds the name of the credential
/// variable, never its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    id: ConnectionId,
    provider: Alias,
    /// Missing only for an injected provider.
    origin: Option<Endpoint>,
    auth: AuthKind,
    env: Option<String>,
    models: BTreeSet<Alias>,
    data_classes: BTreeSet<Alias>,
    renderer_fields: Option<BTreeSet<Alias>>,
    api_version: Option<String>,
    local: Option<Arc<LocalProfile>>,
}

impl Destination {
    pub fn new(connection: &Connection) -> Result<Self, Refusal> {
        let destination = Self::injected(connection)?;
        match destination.origin {
            Some(_) => Ok(destination),
            None => Err(Refusal::NoOrigin),
        }
    }

    /// [`Destination::new`] for an injected provider, whose connection may name
    /// no origin.
    pub fn injected(connection: &Connection) -> Result<Self, Refusal> {
        if !matches!(
            connection.provider.as_str(),
            MOCK_PROVIDER | "anthropic" | "openai" | LOCAL_PROVIDER
        ) {
            return Err(Refusal::UnsupportedProvider);
        }
        if !connection.supports_auth() {
            return Err(Refusal::UnsupportedAuth);
        }
        if connection.endpoint_problem().is_some() {
            return Err(Refusal::HttpsRequired);
        }
        Ok(Self {
            id: ConnectionId(connection.alias.clone()),
            provider: connection.provider.clone(),
            origin: connection.base_url.clone(),
            auth: connection.auth,
            env: connection.env.clone(),
            models: connection.models.clone(),
            data_classes: connection.data_classes.clone(),
            renderer_fields: connection.renderer_fields.clone(),
            api_version: connection.api_version.clone(),
            local: connection.local.clone().map(Arc::new),
        })
    }

    pub fn is_mock(&self) -> bool {
        self.provider.as_str() == MOCK_PROVIDER
    }

    pub fn id(&self) -> &ConnectionId {
        &self.id
    }

    pub fn origin(&self) -> Option<&Endpoint> {
        self.origin.as_ref()
    }

    /// The approved runtime and model, of a local connection only.
    pub fn local(&self) -> Option<&Arc<LocalProfile>> {
        self.local.as_ref()
    }

    pub(crate) fn api_version(&self) -> Option<&str> {
        self.api_version.as_deref()
    }

    /// The fields of a decision a renderer here may be sent; `None` for all.
    pub fn renderer_fields(&self) -> Option<&BTreeSet<Alias>> {
        self.renderer_fields.as_ref()
    }

    /// Checks everything that needs no secret and returns the request path.
    /// The path comes from the protocol, never from the caller.
    pub fn permit(&self, ask: Ask<'_>, policy: &PolicyV1) -> Result<&'static str, Refusal> {
        // Each provider takes only its own protocols; the mock takes all.
        let takes = |provider| [MOCK_PROVIDER, provider].contains(&self.provider.as_str());
        let path = match ask.protocol {
            Protocol::AnthropicMessages if takes("anthropic") => "/v1/messages",
            Protocol::OpenaiChatCompletions
                if takes("openai") || self.provider.as_str() == LOCAL_PROVIDER =>
            {
                "/v1/chat/completions"
            }
            Protocol::OpenaiResponses if takes("openai") => "/v1/responses",
            _ => return Err(Refusal::UnsupportedProtocol),
        };
        if ask
            .origin
            .is_some_and(|text| self.origin.is_none() || Endpoint::parse(text) != self.origin)
        {
            return Err(Refusal::OriginMismatch);
        }
        let listed = |set: &BTreeSet<Alias>, name: &str| set.iter().any(|a| a.as_str() == name);
        if !ask.model.is_some_and(|model| listed(&self.models, model)) {
            return Err(Refusal::ModelNotAllowed);
        }
        if !listed(&self.data_classes, ask.data_class) {
            return Err(Refusal::DataClassNotAllowed);
        }
        if !policy.allowed_connections.contains(&self.id.0) {
            return Err(Refusal::ConnectionNotAllowed);
        }
        // Whatever the call is for: a helper or a fallback is asked the same.
        if policy.local_only && !stays_local(self.provider.as_str(), self.origin.as_ref()) {
            return Err(Refusal::LocalOnly);
        }
        Ok(path)
    }

    /// Reads the credential and forms its header. Call only after
    /// [`Destination::permit`].
    #[cfg(feature = "http")]
    pub(crate) fn credential(
        &self,
        lookup: &SecretLookup,
    ) -> Result<Option<(HeaderName, HeaderValue)>, Refusal> {
        let (name, prefix) = match self.auth {
            AuthKind::None => return Ok(None),
            AuthKind::ApiKey => (HeaderName::from_static("x-api-key"), ""),
            AuthKind::Bearer => (AUTHORIZATION, "Bearer "),
            AuthKind::Unsupported => return Err(Refusal::UnsupportedAuth),
        };
        let secret = self
            .env
            .as_deref()
            .and_then(|env| lookup(env))
            .filter(|value| !value.is_empty())
            .ok_or(Refusal::CredentialMissing)?;
        let secret = secret.to_str().ok_or(Refusal::CredentialInvalid)?;
        let mut value = HeaderValue::from_str(&format!("{prefix}{secret}"))
            .map_err(|_| Refusal::CredentialInvalid)?;
        value.set_sensitive(true);
        Ok(Some((name, value)))
    }
}
