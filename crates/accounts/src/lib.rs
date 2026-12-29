//! Manages local sign-in and streaming turns for the official `claude` and
//! `codex` CLIs.
//!
//! Each CLI runs with a cleared environment containing only `PATH`, `HOME`,
//! `LANG` and its own configuration directory under `<data>/accounts/`, so
//! connecting or disconnecting here never touches `~/.claude` or `~/.codex`.
//! No URL, authorization code, token, email address, prompt, answer or raw CLI
//! output is ever logged or included in an error message.

mod claude;
mod codex;
mod sanitize;

use std::{
    collections::HashMap,
    ffi::OsString,
    fmt,
    fs::{self, DirBuilder},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use rustix::process::{Pid, Signal, kill_process_group};
use serde::{Deserialize, Serialize};
use tokio::{
    process::{Child, Command},
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use url::Url;

pub use claude::CLAUDE_HOST;
pub use codex::CODEX_HOST;
pub use sanitize::sanitize_provider_message;

/// Default lifetime of an unfinished sign-in attempt.
pub const DEFAULT_ATTEMPT_TTL: Duration = Duration::from_secs(600);
/// Default timeout for short CLI RPC/status commands.
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
/// Default timeout for one streaming model step (10 minutes).
pub const DEFAULT_STEP_TIMEOUT: Duration = Duration::from_secs(600);

/// Environment override for the `claude` binary path (must be absolute).
pub const CLAUDE_BIN_ENV: &str = "ZIPTHINK_CLAUDE_BIN";
/// Environment override for the `codex` binary path (must be absolute).
pub const CODEX_BIN_ENV: &str = "ZIPTHINK_CODEX_BIN";

/// Which official CLI provider an account belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    Claude,
    Codex,
}

impl ProviderId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }
}

/// High-level state of a provider account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountState {
    NotInstalled,
    SignedOut,
    SigningIn,
    SignedIn,
    Blocked,
}

/// Sign-in method accepted by `start_login`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoginMethod {
    Browser,
    Code,
}

/// Model option exposed by a connected account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
}

/// Token counts reported by the provider CLI (never estimated).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnUsage {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
}

/// One event emitted by a streaming CLI turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnEvent {
    Delta(String),
    Done {
        text: String,
        model: Option<String>,
        usage: Option<TurnUsage>,
    },
}

/// Stable reason codes for a failed streaming turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnFailureReason {
    NotConnected,
    UsageLimit,
    ModelUnavailable,
    TimedOut,
    EmptyAnswer,
    Stopped,
    ProviderError,
}

impl TurnFailureReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotConnected => "not_connected",
            Self::UsageLimit => "usage_limit",
            Self::ModelUnavailable => "model_unavailable",
            Self::TimedOut => "timed_out",
            Self::EmptyAnswer => "empty_answer",
            Self::Stopped => "stopped",
            Self::ProviderError => "provider_error",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::NotConnected => {
                "That account is not connected. Connect it on the home screen and try again."
            }
            Self::UsageLimit => {
                "That account reached its usage limit. Wait for the limit to reset or switch to the other account."
            }
            Self::ModelUnavailable => {
                "That model is not available on this account. Choose another model and try again."
            }
            Self::TimedOut => {
                "That step did not finish in time. Try again with a shorter prompt or another model."
            }
            Self::EmptyAnswer => {
                "The model returned an empty answer. Try again or choose another model."
            }
            Self::Stopped => "The run was stopped.",
            Self::ProviderError => {
                "The provider reported an error. Check your account or try again."
            }
        }
    }
}

/// Failure from a streaming CLI turn.
#[derive(Clone, PartialEq, Eq)]
pub struct TurnError {
    pub reason: TurnFailureReason,
    pub message: String,
}

impl TurnError {
    pub fn from_reason(reason: TurnFailureReason) -> Self {
        Self {
            reason,
            message: reason.message().to_owned(),
        }
    }

    pub fn provider_error(raw: &str) -> Self {
        Self {
            reason: TurnFailureReason::ProviderError,
            message: sanitize_provider_message(raw),
        }
    }
}

impl fmt::Debug for TurnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnError")
            .field("reason", &self.reason)
            .finish()
    }
}

impl fmt::Display for TurnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason.as_str())
    }
}

impl std::error::Error for TurnError {}

/// Request to run one streaming turn on a connected provider CLI.
#[derive(Clone)]
pub struct TurnRequest {
    pub provider: ProviderId,
    pub model: String,
    pub instructions: String,
    pub input: String,
    /// When true (step 1 shorten), an empty answer completes with `text: ""`
    /// rather than failing with `EmptyAnswer`.
    pub allow_empty: bool,
}

impl fmt::Debug for TurnRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnRequest")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("instructions_len", &self.instructions.len())
            .field("input_len", &self.input.len())
            .field("allow_empty", &self.allow_empty)
            .finish()
    }
}

pub(crate) struct TurnCancel {
    cancel_tx: Option<oneshot::Sender<()>>,
    kill_pid: Option<Arc<std::sync::atomic::AtomicU32>>,
    done: Arc<std::sync::atomic::AtomicBool>,
    task: Option<JoinHandle<()>>,
}

impl TurnCancel {
    pub(crate) fn new(
        cancel_tx: oneshot::Sender<()>,
        kill_pid: Option<Arc<std::sync::atomic::AtomicU32>>,
        done: Arc<std::sync::atomic::AtomicBool>,
        task: JoinHandle<()>,
    ) -> Self {
        Self {
            cancel_tx: Some(cancel_tx),
            kill_pid,
            done,
            task: Some(task),
        }
    }

    fn trigger_sync(&mut self) {
        if self.done.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
        if let Some(pid_ref) = &self.kill_pid {
            let pid = pid_ref.load(std::sync::atomic::Ordering::Acquire);
            if pid > 0 {
                signal_kill_group(Some(pid));
            }
        }
    }

    async fn cancel_and_wait(mut self) {
        self.trigger_sync();
        if let Some(task) = self.task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
        }
    }
}

/// Active streaming turn. Dropping this stream cancels the underlying CLI call
/// immediately (killing the `claude` process group or sending `turn/interrupt`
/// to `codex`).
pub struct TurnStream {
    rx: mpsc::Receiver<Result<TurnEvent, TurnError>>,
    cancel: Option<TurnCancel>,
}

impl TurnStream {
    pub(crate) fn new(
        rx: mpsc::Receiver<Result<TurnEvent, TurnError>>,
        cancel: TurnCancel,
    ) -> Self {
        Self {
            rx,
            cancel: Some(cancel),
        }
    }

    pub async fn next(&mut self) -> Option<Result<TurnEvent, TurnError>> {
        self.rx.recv().await
    }

    pub async fn cancel(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel_and_wait().await;
        }
    }
}

impl Drop for TurnStream {
    fn drop(&mut self) {
        if let Some(mut cancel) = self.cancel.take() {
            cancel.trigger_sync();
        }
    }
}

/// Current snapshot for one provider account.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountStatus {
    pub id: ProviderId,
    pub state: AccountState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub models: Vec<ModelInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cheap: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smart: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl fmt::Debug for AccountStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountStatus")
            .field("id", &self.id)
            .field("state", &self.state)
            .field("has_email", &self.email.is_some())
            .field("model_count", &self.models.len())
            .field("cheap", &self.cheap)
            .field("smart", &self.smart)
            .field("has_login_id", &self.login_id.is_some())
            .field("has_error", &self.error.is_some())
            .finish()
    }
}

/// Result of starting a sign-in attempt.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginStart {
    pub login_id: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
}

impl fmt::Debug for LoginStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginStart")
            .field("login_id", &"<redacted>")
            .field("url", &"<redacted>")
            .field("has_user_code", &self.user_code.is_some())
            .finish()
    }
}

/// Errors returned by account operations. Messages never contain URLs, codes,
/// tokens, emails or raw CLI output.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AccountError {
    Blocked,
    NotInstalled,
    UnsupportedMethod,
    InvalidCode,
    NoActiveLogin,
    CodeRejected,
    UnexpectedHost,
    TimedOut,
    ProcessFailed,
}

impl AccountError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Blocked => "Accounts are blocked because privacy.local_only is enabled.",
            Self::NotInstalled => "The required command-line app is not installed.",
            Self::UnsupportedMethod => "That sign-in method is not supported for this provider.",
            Self::InvalidCode => "Enter the code shown by the provider.",
            Self::NoActiveLogin => "No sign-in attempt is active. Start again.",
            Self::CodeRejected => "The code was not accepted. Start again to try a new code.",
            Self::UnexpectedHost => "The sign-in address used an unexpected host and was refused.",
            Self::TimedOut => "Sign-in did not finish in time. Try again.",
            Self::ProcessFailed => "The command-line app did not complete the request.",
        }
    }
}

impl fmt::Display for AccountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl fmt::Debug for AccountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for AccountError {}

/// Configuration for [`Accounts`].
#[derive(Clone)]
pub struct AccountsConfig {
    pub data_dir: PathBuf,
    pub local_only: bool,
    pub attempt_ttl: Duration,
    pub command_timeout: Duration,
    pub step_timeout: Duration,
    pub claude_bin: Option<PathBuf>,
    pub codex_bin: Option<PathBuf>,
    pub base_env: HashMap<String, OsString>,
}

impl AccountsConfig {
    /// Builds configuration from the ZipThink data directory and an environment
    /// lookup function. Only `PATH`, `HOME`, `LANG`, `ZIPTHINK_CLAUDE_BIN` and
    /// `ZIPTHINK_CODEX_BIN` are captured; no provider keys are stored.
    pub fn from_env(
        data_dir: PathBuf,
        local_only: bool,
        env: &dyn Fn(&str) -> Option<OsString>,
    ) -> Self {
        let mut base_env = HashMap::new();
        for key in ["PATH", "HOME", "LANG"] {
            if let Some(value) = env(key) {
                base_env.insert(key.to_owned(), value);
            }
        }
        base_env
            .entry("LANG".to_owned())
            .or_insert_with(|| OsString::from("C.UTF-8"));
        let parse_bin = |name: &str| env(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        Self {
            data_dir,
            local_only,
            attempt_ttl: DEFAULT_ATTEMPT_TTL,
            command_timeout: DEFAULT_COMMAND_TIMEOUT,
            step_timeout: DEFAULT_STEP_TIMEOUT,
            claude_bin: parse_bin(CLAUDE_BIN_ENV),
            codex_bin: parse_bin(CODEX_BIN_ENV),
            base_env,
        }
    }
}

/// Coordinates Claude and Codex CLI sign-in and streaming turns under
/// ZipThink's data directory.
#[derive(Clone)]
pub struct Accounts {
    inner: Arc<AccountsInner>,
}

struct AccountsInner {
    local_only: bool,
    claude: claude::ClaudeManager,
    codex: codex::CodexManager,
}

impl Accounts {
    pub fn new(config: AccountsConfig) -> Self {
        let accounts_root = config.data_dir.join("accounts");
        let claude_dir = accounts_root.join("claude");
        let codex_dir = accounts_root.join("codex");
        let cwd_dir = accounts_root.join("cwd");
        let prompts_dir = accounts_root.join("prompts");
        let claude = claude::ClaudeManager::new(
            claude_dir,
            cwd_dir.clone(),
            prompts_dir,
            config.claude_bin,
            config.base_env.clone(),
            config.attempt_ttl,
            config.command_timeout,
            config.step_timeout,
        );
        let codex = codex::CodexManager::new(
            codex_dir,
            cwd_dir,
            config.codex_bin,
            config.base_env,
            config.attempt_ttl,
            config.command_timeout,
            config.step_timeout,
        );
        Self {
            inner: Arc::new(AccountsInner {
                local_only: config.local_only,
                claude,
                codex,
            }),
        }
    }

    pub fn is_blocked(&self) -> bool {
        self.inner.local_only
    }

    pub async fn list(&self) -> Vec<AccountStatus> {
        if self.inner.local_only {
            return vec![
                blocked_status(ProviderId::Claude),
                blocked_status(ProviderId::Codex),
            ];
        }
        let (claude, codex) = tokio::join!(self.inner.claude.status(), self.inner.codex.status());
        vec![claude, codex]
    }

    pub async fn start_login(
        &self,
        provider: ProviderId,
        method: LoginMethod,
    ) -> Result<LoginStart, AccountError> {
        if self.inner.local_only {
            return Err(AccountError::Blocked);
        }
        match provider {
            ProviderId::Claude => {
                if method != LoginMethod::Browser {
                    return Err(AccountError::UnsupportedMethod);
                }
                self.inner.claude.start_login().await
            }
            ProviderId::Codex => self.inner.codex.start_login(method).await,
        }
    }

    pub async fn submit_code(
        &self,
        provider: ProviderId,
        login_id: &str,
        code: &str,
    ) -> Result<(), AccountError> {
        if self.inner.local_only {
            return Err(AccountError::Blocked);
        }
        match provider {
            ProviderId::Claude => self.inner.claude.submit_code(login_id, code).await,
            ProviderId::Codex => Err(AccountError::UnsupportedMethod),
        }
    }

    pub async fn cancel_login(&self, provider: ProviderId) -> Result<(), AccountError> {
        if self.inner.local_only {
            return Err(AccountError::Blocked);
        }
        match provider {
            ProviderId::Claude => {
                self.inner.claude.cancel_login().await;
                Ok(())
            }
            ProviderId::Codex => {
                self.inner.codex.cancel_login().await;
                Ok(())
            }
        }
    }

    pub async fn logout(&self, provider: ProviderId) -> Result<(), AccountError> {
        if self.inner.local_only {
            return Err(AccountError::Blocked);
        }
        match provider {
            ProviderId::Claude => self.inner.claude.logout().await,
            ProviderId::Codex => self.inner.codex.logout().await,
        }
    }

    /// Starts one streaming model turn against the selected provider CLI.
    pub async fn start_turn(&self, req: TurnRequest) -> Result<TurnStream, TurnError> {
        if self.inner.local_only {
            return Err(TurnError::from_reason(TurnFailureReason::NotConnected));
        }
        match req.provider {
            ProviderId::Claude => self.inner.claude.start_turn(req).await,
            ProviderId::Codex => self.inner.codex.start_turn(req).await,
        }
    }

    /// Cancels active logins and stops the long-lived `codex app-server` child.
    pub async fn shutdown(&self) {
        let _ = tokio::join!(self.inner.claude.shutdown(), self.inner.codex.shutdown());
    }
}

fn blocked_status(id: ProviderId) -> AccountStatus {
    AccountStatus {
        id,
        state: AccountState::Blocked,
        email: None,
        models: Vec::new(),
        cheap: None,
        smart: None,
        login_id: None,
        error: None,
    }
}

pub(crate) fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        let mut builder = DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path)?;
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.is_file() && (meta.permissions().mode() & 0o111 != 0)
}

/// Resolves the CLI executable. If an explicit override was supplied, it must
/// be an absolute path to an executable file; otherwise we search `PATH` and
/// never fall back to anything else.
pub(crate) fn resolve_binary(
    override_bin: Option<&Path>,
    name: &str,
    base_env: &HashMap<String, OsString>,
) -> Option<PathBuf> {
    if let Some(path) = override_bin {
        return (path.is_absolute() && is_executable_file(path)).then(|| path.to_path_buf());
    }
    let path_var = base_env.get("PATH")?;
    for dir in std::env::split_paths(path_var) {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Prepares a child command with a cleared environment containing only `PATH`,
/// `HOME`, `LANG`, the provider's own config directory variable, and optional
/// extra variables (such as `BROWSER=/bin/true`).
pub(crate) fn build_command(
    program: &Path,
    cwd: &Path,
    base_env: &HashMap<String, OsString>,
    config_env_key: &str,
    config_dir: &Path,
    extra: &[(&str, &str)],
) -> Result<Command, AccountError> {
    ensure_private_dir(config_dir).map_err(|_| AccountError::ProcessFailed)?;
    ensure_private_dir(cwd).map_err(|_| AccountError::ProcessFailed)?;

    let mut command = Command::new(program);
    command.env_clear();
    for key in ["PATH", "HOME", "LANG"] {
        if let Some(value) = base_env.get(key) {
            command.env(key, value);
        }
    }
    command.env(config_env_key, config_dir);
    for (k, v) in extra {
        command.env(k, v);
    }
    command
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    Ok(command)
}

/// Accepts only `https://<expected_host>` on the default port with no userinfo.
pub(crate) fn validate_login_url(raw: &str, expected_host: &str) -> Result<String, AccountError> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|_| AccountError::UnexpectedHost)?;
    if parsed.scheme() != "https" {
        return Err(AccountError::UnexpectedHost);
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AccountError::UnexpectedHost);
    }
    if parsed.port().is_some() {
        return Err(AccountError::UnexpectedHost);
    }
    if parsed.host_str() != Some(expected_host) {
        return Err(AccountError::UnexpectedHost);
    }
    Ok(parsed.into())
}

pub(crate) fn random_login_id() -> Result<String, AccountError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| AccountError::ProcessFailed)?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

/// Sends `SIGKILL` to the child's entire process group synchronously.
pub(crate) fn signal_kill_group(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    if let Ok(raw) = i32::try_from(pid)
        && raw > 0
        && let Some(pgid) = Pid::from_raw(raw)
    {
        let _ = kill_process_group(pgid, Signal::KILL);
    }
}

/// Kills the child process group and waits for the child to exit.
pub(crate) async fn kill_and_reap(child: &mut Child) {
    signal_kill_group(child.id());
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
}

/// Guard wrapper that kills the child's process group when dropped if it was
/// not already reaped.
pub(crate) struct OwnedChild {
    child: Option<Child>,
}

impl OwnedChild {
    pub(crate) fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    pub(crate) async fn kill_and_reap(&mut self) {
        if let Some(mut child) = self.child.take() {
            kill_and_reap(&mut child).await;
        }
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            signal_kill_group(child.id());
            let _ = child.start_kill();
        }
    }
}
