//! The installation settings file: its location, safe loading and parsing.
//!
//! The format is strict: unknown keys are rejected, so a later component adds
//! only optional keys, and every file that loads today keeps loading. Errors
//! name a field and never quote the input. The file holds no secret, only the
//! names of server environment variables.

mod readiness;

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs::{File, Metadata, OpenOptions},
    io::{ErrorKind, Read},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use crate::{
    capability::{Document, Registry, RegistryError},
    error::FieldError,
    id::ProjectId,
    policy::{
        Alias, EffectivePolicy, Fraction, PartialPolicy, Usd, compile_policy,
        document::{self, Node, Step},
        known_path as policy_path,
    },
};
pub use readiness::{ConnectionReadiness, CredentialStatus};

/// The only settings file version.
pub const CONFIG_VERSION: u32 = 1;

/// The settings written by `zipthink init`, from `config/example.yaml`.
pub const EXAMPLE_CONFIG: &str = include_str!("../../../config/example.yaml");

/// The provider name of the scripted mock.
pub const MOCK_PROVIDER: &str = "mock";
/// The provider of the OpenAI protocols, the only ones it takes.
pub const OPENAI_PROVIDER: &str = "openai";
/// The most provider connections that may be open at once: the default of each
/// concurrency limit, which a setting may only lower.
pub const MAX_CONCURRENCY: usize = 64;
/// A `llama-server` that the operator runs on this machine.
pub const LOCAL_PROVIDER: &str = "local";
/// Starts the rate version of a call to a [`LOCAL_PROVIDER`] connection, which
/// is never priced: `local:<connection>@<model digest>`.
pub const LOCAL_RATE_PREFIX: &str = "local:";

/// The data class of content nobody has classified, and the only one a
/// connection accepts unless it lists others.
pub const DEFAULT_DATA_CLASS: &str = "general";

const DEFAULT_LISTEN: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8787);
const MAX_CONNECTIONS: usize = 32;
const MAX_SUITES: usize = 16;

macro_rules! embedded {
    ($($path:literal),* $(,)?) => {
        &[$(Document { path: $path, text: include_str!(concat!("../../../", $path)) }),*]
    };
}

/// Every file under `config/capabilities/`, compiled into the binary.
pub const CAPABILITY_DOCUMENTS: &[Document<'static>] = embedded![
    "config/capabilities/betas.json",
    "config/capabilities/mock.json",
    "config/capabilities/fixtures/mock-text.json",
    "config/capabilities/fixtures/mock-image.json",
    "config/capabilities/fixtures/mock-image-text.json",
    "config/capabilities/fixtures/mock-signed-text.json",
    "config/capabilities/fixtures/mock-tool-loop.json",
    "config/capabilities/fixtures/mock-signed-tool-loop.json",
    "config/capabilities/fixtures/mock-chat-text.json",
    "config/capabilities/fixtures/mock-responses-text.json",
];

/// The registry compiled into the binary.
pub fn builtin_registry() -> Result<Registry, RegistryError> {
    Registry::load(CAPABILITY_DOCUMENTS)
}

/// How a connection authenticates to its provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthKind {
    None,
    ApiKey,
    Bearer,
    /// A kind this version does not know. Its text is not kept.
    Unsupported,
}

impl AuthKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ApiKey => "api_key",
            Self::Bearer => "bearer",
            Self::Unsupported => "unsupported",
        }
    }
}

/// How a connection's use is accounted for. It changes no dispatch and grants
/// no spend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountBasis {
    /// Priced per use from rate sheets and held by the ledger.
    #[default]
    Metered,
    /// A flat plan. Never priced; its allowance is observed, not measured.
    Subscription,
    /// Local hardware. Never priced; compute time is not money.
    Local,
}

/// A provider origin: scheme, host and port, with no path or credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub https: bool,
    /// Lower case. An IPv6 address has no brackets.
    pub host: String,
    pub port: u16,
}

impl Endpoint {
    /// Reads `http` or `https`, a lower-case host and an optional port. Anything
    /// else, including a path or user information, is refused.
    pub fn parse(text: &str) -> Option<Self> {
        let (https, rest) = match text.split_once("://")? {
            ("https", rest) => (true, rest),
            ("http", rest) => (false, rest),
            _ => return None,
        };
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let (host, port) = if let Some(rest) = rest.strip_prefix('[') {
            let (host, port) = rest.split_once(']')?;
            host.parse::<std::net::Ipv6Addr>().ok()?;
            (host, port)
        } else {
            let (host, port) = rest.split_at(rest.find(':').unwrap_or(rest.len()));
            let valid = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-".contains(&b);
            if host.is_empty() || !host.bytes().all(valid) {
                return None;
            }
            (host, port)
        };
        let port = match port.strip_prefix(':') {
            Some(port) if port.bytes().all(|b| b.is_ascii_digit()) => {
                port.parse().ok().filter(|&port| port != 0)?
            }
            None if port.is_empty() => {
                if https {
                    443
                } else {
                    80
                }
            }
            _ => return None,
        };
        Some(Self {
            https,
            host: host.into(),
            port,
        })
    }

    pub fn is_loopback(&self) -> bool {
        self.host == "localhost" || self.is_loopback_address()
    }

    /// A loopback IP literal. A name, even `localhost`, can resolve elsewhere.
    pub fn is_loopback_address(&self) -> bool {
        self.host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }
}

/// The names [`Connection::renderer_fields`] takes: a decision record's fields
/// and its status.
pub const RENDERER_FIELDS: [&str; 8] = [
    "status",
    "findings",
    "exceptions",
    "recommendations",
    "actions_taken",
    "unknowns",
    "needs_context",
    "artifacts",
];

/// One named destination. `alias` is the profile name that policies use.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Connection {
    pub alias: Alias,
    pub provider: Alias,
    /// Only the mock, which then runs in process, and a connection that is not
    /// metered may omit it.
    pub base_url: Option<Endpoint>,
    pub auth: AuthKind,
    /// The server environment variable that holds the credential.
    pub env: Option<String>,
    /// The model IDs this connection may be asked for.
    pub models: BTreeSet<Alias>,
    /// The data classes this connection may receive. An omitted key means
    /// [`DEFAULT_DATA_CLASS`] only; an empty list means none.
    pub data_classes: BTreeSet<Alias>,
    /// The fields of a decision that a renderer at this connection may be sent,
    /// from [`RENDERER_FIELDS`]. `None`, an omitted key, means all of them; an
    /// empty list means none.
    pub renderer_fields: Option<BTreeSet<Alias>>,
    /// The `anthropic-version` to send when the caller gives none.
    pub api_version: Option<String>,
    /// `metered` when the key is omitted.
    pub accounting: AccountBasis,
    /// The provider may keep responses of this connection, and they may be
    /// continued. Without it, only stateless requests are sent.
    pub allow_stored_responses: bool,
    /// Set for [`LOCAL_PROVIDER`], and only for it.
    pub local: Option<LocalProfile>,
}

/// The one runtime and model that a local connection is approved for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalProfile {
    /// The `build_info` that the runtime reports.
    pub runtime_build: String,
    /// The absolute path that the runtime was started with.
    pub model_file: String,
    /// `sha256:` and the hex digest of that file.
    pub model_digest: String,
    /// The most tokens of one request and its answer.
    pub context_limit: u64,
    /// Streamed answers were checked with this runtime and model.
    pub streaming: bool,
    /// `response_format` was checked with this runtime and model.
    pub structured_output: bool,
}

/// Whether data sent to this destination stays on this machine: a local
/// runtime, or a mock that is in process or on loopback. Everything that sends
/// data under `privacy.local_only` asks this.
pub fn stays_local(provider: &str, origin: Option<&Endpoint>) -> bool {
    match provider {
        LOCAL_PROVIDER => origin.is_some_and(Endpoint::is_loopback_address),
        MOCK_PROVIDER => origin.is_none_or(Endpoint::is_loopback),
        _ => false,
    }
}

impl Connection {
    /// Whether the provider is known and takes this auth kind. A mock may take
    /// a key, so that credential handling can be checked against it.
    pub fn supports_auth(&self) -> bool {
        match self.provider.as_str() {
            MOCK_PROVIDER => self.auth != AuthKind::Unsupported,
            "anthropic" => matches!(self.auth, AuthKind::ApiKey | AuthKind::Bearer),
            OPENAI_PROVIDER => self.auth == AuthKind::Bearer,
            LOCAL_PROVIDER => matches!(self.auth, AuthKind::None | AuthKind::Bearer),
            _ => false,
        }
    }

    /// Why the origin may not be used, if it may not. Plain HTTP is for a
    /// mock or a local runtime on loopback only, and a local runtime is at a
    /// loopback IP address.
    pub fn endpoint_problem(&self) -> Option<&'static str> {
        if self.provider.as_str() == LOCAL_PROVIDER {
            let url = self.base_url.as_ref();
            return url
                .filter(|url| !url.is_loopback_address())
                .map(|_| "loopback_address_required");
        }
        let local_mock =
            |url: &Endpoint| self.provider.as_str() == MOCK_PROVIDER && url.is_loopback();
        self.base_url
            .as_ref()
            .filter(|url| !url.https && !local_mock(url))
            .map(|_| "https_required")
    }
}

/// An evaluation suite that may be listed and run, at the digest it had when
/// it was approved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedSuite {
    /// Its directory. A relative one is beside the settings file.
    pub path: String,
    pub digest: String,
}

/// The optional judge of comparison answers. Off unless all three are set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeConfig {
    /// One of the selected connection's.
    pub model: Alias,
    /// The agreement with reviewers below which its labels are never applied.
    pub min_agreement: Fraction,
    /// The most one job may spend on it, inside the job's cap.
    pub budget: Usd,
}

/// Lower limits on provider connections open at once. `None` keeps the
/// default, [`MAX_CONCURRENCY`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConcurrencyLimits {
    pub global: Option<usize>,
    pub project: Option<usize>,
    pub provider: Option<usize>,
}

/// A validated settings file.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct InstallationConfig {
    /// Local metadata export is disabled unless explicitly granted.
    pub export_grant: Option<Alias>,
    pub project: ProjectId,
    /// The alias of the connection that must be usable.
    pub selected: Alias,
    /// The connection that serves the OpenAI protocols, if one does.
    pub openai: Option<Alias>,
    /// Always a loopback address.
    pub listen: SocketAddr,
    /// The server environment variable that holds the project API key for
    /// native clients. Without it, native routes refuse every request.
    pub api_key_env: Option<String>,
    /// The server environment variable that holds the content capture key.
    pub capture_key_env: Option<String>,
    /// The most the project may ever spend. Zero, the default, denies every
    /// paid call. Only this installation file grants spend.
    pub project_spend_limit: Usd,
    pub limits: ConcurrencyLimits,
    /// Whether the metrics pull endpoint is served. Off unless set.
    pub metrics_export: bool,
    pub connections: Vec<Connection>,
    /// The only suites a comparison job may use. Empty unless listed.
    pub approved_suites: Vec<ApprovedSuite>,
    /// The model comparison jobs ask for. One of the selected connection's.
    pub main_model: Option<Alias>,
    pub judge: Option<JudgeConfig>,
    /// The only model a model-change comparison may ask for instead. Never
    /// chosen by default.
    pub cheap_model: Option<Alias>,
    /// The installation policy layer.
    pub policy: PartialPolicy,
    effective: EffectivePolicy,
}

/// `$XDG_CONFIG_HOME/zipthink/config.yaml`, else under `$HOME/.config`.
/// Relative values are ignored, so a working directory cannot supply settings.
pub fn default_config_path(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |name| env(name).map(PathBuf::from).filter(|p| p.is_absolute());
    absolute("XDG_CONFIG_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".config")))
        .map(|base| base.join("zipthink/config.yaml"))
}

/// Whether the current user owns the file or directory.
pub fn owned_by_current_user(metadata: &Metadata) -> bool {
    metadata.uid() == rustix::process::geteuid().as_raw()
}

fn error(field: impl Into<String>, reason: &str) -> FieldError {
    FieldError {
        field: field.into(),
        reason: reason.into(),
    }
}

/// Opens a regular file that only the current user can change. A symlink is
/// refused.
fn open(path: &Path) -> Result<(File, Metadata), FieldError> {
    use rustix::fs::OFlags;
    let fail = |reason| error("$", reason);
    // Non-blocking, so that a FIFO cannot stall the caller.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)
        .map_err(|e| {
            if path.is_symlink() {
                fail("symlink")
            } else if e.kind() == ErrorKind::NotFound {
                fail("not_found")
            } else {
                fail("unreadable")
            }
        })?;
    let metadata = file.metadata().map_err(|_| fail("unreadable"))?;
    if !metadata.is_file() {
        Err(fail("not_a_file"))
    } else if !owned_by_current_user(&metadata) {
        Err(fail("wrong_owner"))
    } else if metadata.mode() & 0o022 != 0 {
        Err(fail("writable_by_others"))
    } else {
        Ok((file, metadata))
    }
}

impl InstallationConfig {
    /// Loads a settings file that only the current user can change.
    pub fn load(path: &Path) -> Result<Self, FieldError> {
        let (file, _) = open(path)?;
        let mut bytes = Vec::new();
        file.take(document::MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| error("$", "unreadable"))?;
        Self::from_yaml(&bytes)
    }

    pub fn from_yaml(bytes: &[u8]) -> Result<Self, FieldError> {
        if bytes.len() > document::MAX_BYTES {
            return Err(error("$", "too_large"));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| error("$", "not_utf8"))?;
        let root = document::yaml(text).map_err(|e| error(known_path(&e.path), e.reason))?;
        read(&root)
    }

    /// The installation layer compiled over the safe defaults.
    pub fn effective_policy(&self) -> &EffectivePolicy {
        &self.effective
    }

    pub fn connection(&self, alias: &str) -> Option<&Connection> {
        self.connections.iter().find(|c| c.alias.as_str() == alias)
    }
}

/// The longest prefix of a rejected path made of known names.
fn known_path(path: &[Step]) -> String {
    const PATHS: &[&str] = &[
        "version",
        "project",
        "export",
        "export.grant",
        "selected",
        "openai",
        "server",
        "server.listen",
        "server.api_key_env",
        "server.capture_key_env",
        "spending",
        "spending.project_limit_usd",
        "limits",
        "limits.global",
        "limits.project",
        "limits.provider",
        "metrics",
        "metrics.export",
        "connections",
        "connections.alias",
        "connections.provider",
        "connections.base_url",
        "connections.auth",
        "connections.auth.kind",
        "connections.auth.env",
        "connections.models",
        "connections.data_classes",
        "connections.renderer_fields",
        "connections.api_version",
        "connections.accounting",
        "connections.allow_stored_responses",
        "connections.local",
        "connections.local.runtime_build",
        "connections.local.model_file",
        "connections.local.model_digest",
        "connections.local.context_limit",
        "connections.local.streaming",
        "connections.local.structured_output",
        "evaluation",
        "evaluation.main_model",
        "evaluation.cheap_model",
        "evaluation.judge",
        "evaluation.judge.model",
        "evaluation.judge.min_agreement",
        "evaluation.judge.budget_usd",
        "evaluation.suites",
        "evaluation.suites.path",
        "evaluation.suites.digest",
        "policy",
    ];
    if let [Step::Key(first), rest @ ..] = path
        && first == "policy"
    {
        return nested("policy", &policy_path(rest));
    }
    let (mut shown, mut names) = (String::new(), String::new());
    for step in path {
        match step {
            Step::Key(key) => {
                let next = nested(&names, key);
                if key.contains('.') || !PATHS.contains(&next.as_str()) {
                    break;
                }
                names = next;
                shown = nested(&shown, key);
            }
            Step::Index(index) if !shown.is_empty() => shown = format!("{shown}[{index}]"),
            Step::Index(_) => break,
        }
    }
    if shown.is_empty() { "$".into() } else { shown }
}

fn nested(parent: &str, child: &str) -> String {
    match (parent, child) {
        ("", _) => child.into(),
        (_, "$") => parent.into(),
        _ => format!("{parent}.{child}"),
    }
}

/// One mapping with a fixed set of keys.
struct Section<'a> {
    path: String,
    entries: &'a [(String, Node)],
}

impl<'a> Section<'a> {
    fn new(path: &str, node: &'a Node, keys: &[&str]) -> Result<Self, FieldError> {
        let name = if path.is_empty() { "$" } else { path };
        let Node::Map(entries) = node else {
            return Err(error(name, "expected_object"));
        };
        if entries.iter().any(|(k, _)| !keys.contains(&k.as_str())) {
            return Err(error(name, "unknown_key"));
        }
        Ok(Self {
            path: path.into(),
            entries,
        })
    }

    fn field(&self, key: &str) -> String {
        nested(&self.path, key)
    }

    fn get(&self, key: &str) -> Option<&'a Node> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, n)| n)
    }

    fn need(&self, key: &str) -> Result<&'a Node, FieldError> {
        self.get(key)
            .ok_or_else(|| error(self.field(key), "required"))
    }

    fn text(&self, key: &str) -> Result<&'a str, FieldError> {
        text(self.need(key)?, &self.field(key))
    }

    fn alias(&self, key: &str) -> Result<Alias, FieldError> {
        alias(self.need(key)?, &self.field(key))
    }
}

fn text<'a>(node: &'a Node, field: &str) -> Result<&'a str, FieldError> {
    match node {
        Node::Text(text) => Ok(text),
        _ => Err(error(field, "expected_string")),
    }
}

fn alias(node: &Node, field: &str) -> Result<Alias, FieldError> {
    Alias::new(text(node, field)?).ok_or_else(|| error(field, "invalid_alias"))
}

fn list<'a>(node: &'a Node, field: &str, max: usize) -> Result<&'a [Node], FieldError> {
    match node {
        Node::List(items) if items.len() <= max => Ok(items),
        Node::List(_) => Err(error(field, "too_many_items")),
        _ => Err(error(field, "expected_list")),
    }
}

fn read(root: &Node) -> Result<InstallationConfig, FieldError> {
    // The version comes first: a newer shape reports its version.
    if let Node::Map(entries) = root {
        match entries.iter().find(|(key, _)| key == "version") {
            None => return Err(error("version", "required")),
            Some((_, Node::Number(n))) if *n == CONFIG_VERSION.to_string() => {}
            Some(_) => return Err(error("version", "unsupported_version")),
        }
    }
    let keys = [
        "version",
        "project",
        "export",
        "selected",
        "openai",
        "server",
        "spending",
        "limits",
        "metrics",
        "connections",
        "evaluation",
        "policy",
    ];
    let top = Section::new("", root, &keys)?;
    let project =
        ProjectId::new(top.text("project")?).map_err(|_| error("project", "invalid_identifier"))?;
    let selected = top.alias("selected")?;

    let mut listen = DEFAULT_LISTEN;
    let mut api_key_env = None;
    let mut capture_key_env = None;
    if let Some(node) = top.get("server") {
        let keys = ["listen", "api_key_env", "capture_key_env"];
        let server = Section::new("server", node, &keys)?;
        if server.get("capture_key_env").is_some() {
            capture_key_env = Some(env_name(&server, "capture_key_env")?);
        }
        if server.get("api_key_env").is_some() {
            api_key_env = Some(env_name(&server, "api_key_env")?);
        }
        if server.get("listen").is_some() {
            listen = server
                .text("listen")?
                .parse()
                .map_err(|_| error("server.listen", "invalid_address"))?;
        }
        if !listen.ip().is_loopback() {
            return Err(error("server.listen", "not_loopback"));
        }
    }

    let mut project_spend_limit = Usd::default();
    if let Some(node) = top.get("spending") {
        let spending = Section::new("spending", node, &["project_limit_usd"])?;
        project_spend_limit = Usd::parse(spending.text("project_limit_usd")?)
            .ok_or_else(|| error("spending.project_limit_usd", "invalid_amount"))?;
    }

    let mut limits = ConcurrencyLimits::default();
    if let Some(node) = top.get("limits") {
        let section = Section::new("limits", node, &["global", "project", "provider"])?;
        let read = |key: &str| match section.get(key) {
            None => Ok(None),
            Some(Node::Number(n)) => n
                .parse()
                .ok()
                .filter(|n| (1..=MAX_CONCURRENCY).contains(n))
                .map(Some)
                .ok_or_else(|| error(section.field(key), "out_of_range")),
            Some(_) => Err(error(section.field(key), "expected_number")),
        };
        limits = ConcurrencyLimits {
            global: read("global")?,
            project: read("project")?,
            provider: read("provider")?,
        };
    }
    let mut metrics_export = false;
    if let Some(node) = top.get("metrics") {
        let section = Section::new("metrics", node, &["export"])?;
        metrics_export = match section.need("export")? {
            Node::Bool(on) => *on,
            _ => return Err(error("metrics.export", "expected_boolean")),
        };
    }

    let mut connections: Vec<Connection> = Vec::new();
    let items = list(top.need("connections")?, "connections", MAX_CONNECTIONS)?;
    for (index, node) in items.iter().enumerate() {
        let connection = read_connection(&format!("connections[{index}]"), node)?;
        if connections.iter().any(|c| c.alias == connection.alias) {
            let field = format!("connections[{index}].alias");
            return Err(error(field, "duplicate_alias"));
        }
        connections.push(connection);
    }
    // A client key must never double as a provider credential.
    if api_key_env.is_some() && connections.iter().any(|c| c.env == api_key_env) {
        return Err(error("server.api_key_env", "reused_variable"));
    }
    // Nor may the capture key be a credential that others are given.
    if capture_key_env.is_some()
        && (capture_key_env == api_key_env || connections.iter().any(|c| c.env == capture_key_env))
    {
        return Err(error("server.capture_key_env", "reused_variable"));
    }
    if !connections.iter().any(|c| c.alias == selected) {
        return Err(error("selected", "unknown_connection"));
    }
    let openai = match top.get("openai") {
        Some(_) => Some(top.alias("openai")?),
        None => None,
    };
    if let Some(named) = &openai {
        match connections.iter().find(|c| &c.alias == named) {
            None => return Err(error("openai", "unknown_connection")),
            Some(c)
                if ![OPENAI_PROVIDER, MOCK_PROVIDER, LOCAL_PROVIDER]
                    .contains(&c.provider.as_str()) =>
            {
                return Err(error("openai", "not_an_openai_connection"));
            }
            Some(_) => {}
        }
    }

    let mut approved_suites = Vec::new();
    let (mut main_model, mut cheap_model) = (None, None);
    let mut judge = None;
    if let Some(node) = top.get("evaluation") {
        let keys = ["suites", "main_model", "cheap_model", "judge"];
        let evaluation = Section::new("evaluation", node, &keys)?;
        // Only a model the selected connection lists is authorized.
        let model = |key: &str| {
            if evaluation.get(key).is_none() {
                return Ok(None);
            }
            let model = evaluation.alias(key)?;
            let mut of_selected = connections.iter().filter(|c| c.alias == selected);
            if !of_selected.any(|c| c.models.contains(&model)) {
                return Err(error(evaluation.field(key), "not_a_connection_model"));
            }
            Ok(Some(model))
        };
        (main_model, cheap_model) = (model("main_model")?, model("cheap_model")?);
        if let Some(node) = evaluation.get("judge") {
            let keys = ["model", "min_agreement", "budget_usd"];
            let section = Section::new("evaluation.judge", node, &keys)?;
            let name = section.alias("model")?;
            let mut of_selected = connections.iter().filter(|c| c.alias == selected);
            if !of_selected.any(|c| c.models.contains(&name)) {
                return Err(error(section.field("model"), "not_a_connection_model"));
            }
            let min_agreement = Fraction::parse(section.text("min_agreement")?)
                .ok_or_else(|| error(section.field("min_agreement"), "invalid_fraction"))?;
            let budget = Usd::parse(section.text("budget_usd")?)
                .ok_or_else(|| error(section.field("budget_usd"), "invalid_amount"))?;
            judge = Some(JudgeConfig {
                model: name,
                min_agreement,
                budget,
            });
        }
        let items = list(evaluation.need("suites")?, "evaluation.suites", MAX_SUITES)?;
        for (index, node) in items.iter().enumerate() {
            let path = format!("evaluation.suites[{index}]");
            approved_suites.push(read_suite(&path, node)?);
        }
    }

    let in_policy = |e: FieldError| error(nested("policy", &e.field), &e.reason);
    let policy = PartialPolicy::from_node(top.need("policy")?).map_err(in_policy)?;
    let none = PartialPolicy::default();
    let effective = compile_policy(&policy, &none, &none, &none).map_err(in_policy)?;
    let allowed = &effective.policy().allowed_connections;
    if !allowed
        .iter()
        .all(|alias| connections.iter().any(|c| &c.alias == alias))
    {
        let field = "policy.privacy.allowed_connections";
        return Err(error(field, "unknown_connection"));
    }

    let export_grant = top
        .get("export")
        .map(|node| Section::new("export", node, &["grant"])?.alias("grant"))
        .transpose()?;
    Ok(InstallationConfig {
        export_grant,
        project,
        selected,
        openai,
        listen,
        api_key_env,
        capture_key_env,
        project_spend_limit,
        limits,
        metrics_export,
        connections,
        approved_suites,
        main_model,
        cheap_model,
        judge,
        policy,
        effective,
    })
}

fn read_suite(path: &str, node: &Node) -> Result<ApprovedSuite, FieldError> {
    let suite = Section::new(path, node, &["path", "digest"])?;
    let digest = digest(&suite, "digest")?;
    let directory = suite.text("path")?;
    if directory.is_empty() {
        return Err(error(suite.field("path"), "empty"));
    }
    Ok(ApprovedSuite {
        path: directory.into(),
        digest,
    })
}

/// Upper case only: a pasted key must not pass as a name and be shown.
fn env_name(section: &Section, key: &str) -> Result<String, FieldError> {
    let name = section.text(key)?;
    let valid = (1..=128).contains(&name.len())
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    if valid {
        Ok(name.into())
    } else {
        Err(error(section.field(key), "invalid_env_name"))
    }
}

fn read_connection(path: &str, node: &Node) -> Result<Connection, FieldError> {
    let keys = [
        "alias",
        "provider",
        "base_url",
        "auth",
        "models",
        "data_classes",
        "renderer_fields",
        "api_version",
        "accounting",
        "allow_stored_responses",
        "local",
    ];
    let section = Section::new(path, node, &keys)?;
    let provider = section.alias("provider")?;
    let on_this_machine = provider.as_str() == LOCAL_PROVIDER;

    let accounting = match section.get("accounting") {
        None if on_this_machine => AccountBasis::Local,
        None => AccountBasis::Metered,
        Some(_) => match section.text("accounting")? {
            "metered" => AccountBasis::Metered,
            "subscription" => AccountBasis::Subscription,
            "local" => AccountBasis::Local,
            _ => return Err(error(section.field("accounting"), "invalid_basis")),
        },
    };
    // The calls to these providers are priced, so they are metered.
    if accounting != AccountBasis::Metered
        && matches!(
            provider.as_str(),
            MOCK_PROVIDER | "anthropic" | OPENAI_PROVIDER
        )
    {
        return Err(error(section.field("accounting"), "provider_is_priced"));
    }
    if on_this_machine && accounting != AccountBasis::Local {
        return Err(error(section.field("accounting"), "provider_is_local"));
    }

    let base_url = match section.get("base_url") {
        Some(_) => Some(
            Endpoint::parse(section.text("base_url")?)
                .ok_or_else(|| error(section.field("base_url"), "invalid_origin"))?,
        ),
        None if !on_this_machine
            && (provider.as_str() == MOCK_PROVIDER || accounting != AccountBasis::Metered) =>
        {
            None
        }
        None => return Err(error(section.field("base_url"), "required")),
    };
    if on_this_machine && let Some(url) = &base_url {
        // The port is written out, so that none is assumed.
        let text = section.text("base_url")?;
        let text = text.strip_suffix('/').unwrap_or(text);
        if !url.is_loopback_address() {
            return Err(error(
                section.field("base_url"),
                "loopback_address_required",
            ));
        }
        if !text.ends_with(&format!(":{}", url.port)) {
            return Err(error(section.field("base_url"), "port_required"));
        }
    }
    let local = match section.get("local") {
        Some(node) if on_this_machine => Some(read_local(&section.field("local"), node)?),
        Some(_) => return Err(error(section.field("local"), "not_allowed")),
        None if on_this_machine => return Err(error(section.field("local"), "required")),
        None => None,
    };

    let auth_path = section.field("auth");
    let auth_section = Section::new(&auth_path, section.need("auth")?, &["kind", "env"])?;
    let auth = match auth_section.text("kind")? {
        "none" => AuthKind::None,
        "api_key" => AuthKind::ApiKey,
        "bearer" => AuthKind::Bearer,
        _ => AuthKind::Unsupported,
    };
    // No login data of a subscription account is ever configured.
    if accounting == AccountBasis::Subscription && auth != AuthKind::None {
        return Err(error(auth_section.field("kind"), "not_allowed"));
    }
    let env = match auth_section.get("env") {
        Some(_) if auth == AuthKind::None => {
            return Err(error(auth_section.field("env"), "not_allowed"));
        }
        Some(_) => Some(env_name(&auth_section, "env")?),
        None if matches!(auth, AuthKind::ApiKey | AuthKind::Bearer) => {
            return Err(error(auth_section.field("env"), "required"));
        }
        None => None,
    };

    let models = aliases(&section, "models")?.unwrap_or_default();
    let data_classes = aliases(&section, "data_classes")?
        .unwrap_or_else(|| Alias::new(DEFAULT_DATA_CLASS).into_iter().collect());
    let renderer_fields = aliases(&section, "renderer_fields")?;
    let known = |name: &Alias| RENDERER_FIELDS.contains(&name.as_str());
    if renderer_fields.iter().flatten().any(|name| !known(name)) {
        return Err(error(section.field("renderer_fields"), "unknown_field"));
    }
    let api_version = match section.get("api_version") {
        Some(_) => {
            let version = section.text("api_version")?;
            let dated = version.len() == 10
                && version.bytes().enumerate().all(|(i, b)| match i {
                    4 | 7 => b == b'-',
                    _ => b.is_ascii_digit(),
                });
            if !dated {
                return Err(error(section.field("api_version"), "invalid_version"));
            }
            Some(version.into())
        }
        None => None,
    };

    let allow_stored_responses = match section.get("allow_stored_responses") {
        None => false,
        Some(Node::Bool(allowed)) => *allowed,
        Some(_) => {
            return Err(error(
                section.field("allow_stored_responses"),
                "not_a_boolean",
            ));
        }
    };

    Ok(Connection {
        alias: section.alias("alias")?,
        provider,
        base_url,
        auth,
        env,
        models,
        data_classes,
        renderer_fields,
        api_version,
        accounting,
        allow_stored_responses,
        local,
    })
}

fn read_local(path: &str, node: &Node) -> Result<LocalProfile, FieldError> {
    let keys = [
        "runtime_build",
        "model_file",
        "model_digest",
        "context_limit",
        "streaming",
        "structured_output",
    ];
    let section = Section::new(path, node, &keys)?;
    let runtime_build = section.text("runtime_build")?;
    if runtime_build.is_empty() {
        return Err(error(section.field("runtime_build"), "empty"));
    }
    let model_file = section.text("model_file")?;
    if !Path::new(model_file).is_absolute() {
        return Err(error(section.field("model_file"), "not_absolute"));
    }
    let context_limit = match section.need("context_limit")? {
        Node::Number(text) => text.parse().ok().filter(|&limit: &u64| limit > 0),
        _ => None,
    };
    let flag = |key| match section.get(key) {
        None => Ok(false),
        Some(Node::Bool(on)) => Ok(*on),
        Some(_) => Err(error(section.field(key), "not_a_boolean")),
    };
    Ok(LocalProfile {
        runtime_build: runtime_build.into(),
        model_file: model_file.into(),
        model_digest: digest(&section, "model_digest")?,
        context_limit: context_limit
            .ok_or_else(|| error(section.field("context_limit"), "not_a_positive_integer"))?,
        streaming: flag("streaming")?,
        structured_output: flag("structured_output")?,
    })
}

/// `sha256:` and 64 lower-case hex digits.
fn digest(section: &Section, key: &str) -> Result<String, FieldError> {
    let digest = section.text(key)?;
    let hex = digest.strip_prefix("sha256:").unwrap_or("");
    let lower = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    if hex.len() != 64 || !hex.bytes().all(lower) {
        return Err(error(section.field(key), "invalid_digest"));
    }
    Ok(digest.into())
}

/// An optional list of names.
fn aliases(section: &Section, key: &str) -> Result<Option<BTreeSet<Alias>>, FieldError> {
    let Some(node) = section.get(key) else {
        return Ok(None);
    };
    let field = section.field(key);
    let items = list(node, &field, 256)?.iter().enumerate();
    items
        .map(|(index, item)| alias(item, &format!("{field}[{index}]")))
        .collect::<Result<_, _>>()
        .map(Some)
}
