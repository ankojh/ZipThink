//! Claude Code CLI adapter (`claude auth status/login/logout`).
//!
//! Uses `--console` exclusively (never `--claudeai`). Accepts authorization
//! addresses only on `https://platform.claude.com`.

use std::{
    collections::HashMap, ffi::OsString, io::ErrorKind, path::PathBuf, sync::Arc, time::Duration,
};

use serde::Deserialize;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, ChildStdout},
    sync::{Mutex, oneshot, watch},
    task::JoinHandle,
    time::Instant,
};

use crate::{
    AccountError, AccountState, AccountStatus, LoginStart, ModelInfo, ProviderId, build_command,
    kill_and_reap, random_login_id, resolve_binary, signal_kill_group, validate_login_url,
};

/// Only allowed host for Claude Console sign-in URLs.
pub const CLAUDE_HOST: &str = "platform.claude.com";

const CONFIG_ENV_KEY: &str = "CLAUDE_CONFIG_DIR";
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_CODE_BYTES: usize = 4096;

#[derive(Deserialize)]
struct ClaudeAuthStatus {
    #[serde(rename = "loggedIn", default)]
    logged_in: bool,
    #[serde(default)]
    email: Option<String>,
}

struct ActiveAttempt {
    login_id: String,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    cancel_tx: Option<oneshot::Sender<()>>,
    done_rx: watch::Receiver<Option<AttemptOutcome>>,
    waiter: Option<JoinHandle<()>>,
    child_pid: Option<u32>,
}

impl Drop for ActiveAttempt {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel_tx.take() {
            let _ = cancel.send(());
        }
        if let Some(handle) = self.waiter.take() {
            handle.abort();
        }
        signal_kill_group(self.child_pid);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttemptOutcome {
    ExitedOk,
    ExitedErr,
    Cancelled,
    Expired,
}

#[derive(Default)]
struct ClaudeState {
    active: Option<ActiveAttempt>,
    last_error: Option<AccountError>,
}

pub(crate) struct ClaudeManager {
    config_dir: PathBuf,
    cwd: PathBuf,
    override_bin: Option<PathBuf>,
    base_env: HashMap<String, OsString>,
    attempt_ttl: Duration,
    command_timeout: Duration,
    state: Arc<Mutex<ClaudeState>>,
}

fn claude_models() -> Vec<ModelInfo> {
    vec![
        ModelInfo {
            id: "haiku".to_owned(),
            name: "Claude Haiku".to_owned(),
        },
        ModelInfo {
            id: "sonnet".to_owned(),
            name: "Claude Sonnet".to_owned(),
        },
        ModelInfo {
            id: "opus".to_owned(),
            name: "Claude Opus".to_owned(),
        },
    ]
}

impl ClaudeManager {
    pub(crate) fn new(
        config_dir: PathBuf,
        cwd: PathBuf,
        override_bin: Option<PathBuf>,
        base_env: HashMap<String, OsString>,
        attempt_ttl: Duration,
        command_timeout: Duration,
    ) -> Self {
        Self {
            config_dir,
            cwd,
            override_bin,
            base_env,
            attempt_ttl,
            command_timeout,
            state: Arc::new(Mutex::new(ClaudeState::default())),
        }
    }

    fn binary(&self) -> Option<PathBuf> {
        resolve_binary(self.override_bin.as_deref(), "claude", &self.base_env)
    }

    async fn read_auth_status(&self) -> Result<(bool, Option<String>), AccountError> {
        let Some(program) = self.binary() else {
            return Err(AccountError::NotInstalled);
        };
        let mut command = build_command(
            &program,
            &self.cwd,
            &self.base_env,
            CONFIG_ENV_KEY,
            &self.config_dir,
            &[],
        )?;
        command.args(["auth", "status", "--json"]);
        let mut child = command.spawn().map_err(map_spawn_error)?;
        drop(child.stdin.take());
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stderr_drain = tokio::spawn(drain_stream(stderr));
        let output = tokio::time::timeout(self.command_timeout, read_capped(stdout)).await;
        let status = tokio::time::timeout(self.command_timeout, child.wait()).await;
        stderr_drain.abort();
        let bytes = match output {
            Ok(Ok(bytes)) => bytes,
            _ => {
                kill_and_reap(&mut child).await;
                return Err(AccountError::TimedOut);
            }
        };
        if status.is_err() {
            kill_and_reap(&mut child).await;
            return Err(AccountError::TimedOut);
        }
        // `claude auth status --json` exits 1 when signed out, so trust the JSON.
        let parsed: ClaudeAuthStatus =
            serde_json::from_slice(&bytes).map_err(|_| AccountError::ProcessFailed)?;
        Ok((
            parsed.logged_in,
            parsed.logged_in.then_some(parsed.email).flatten(),
        ))
    }

    pub(crate) async fn status(&self) -> AccountStatus {
        // Reap a finished active attempt first so the state stays fresh.
        {
            let mut guard = self.state.lock().await;
            if let Some(active) = guard.active.as_ref()
                && active.done_rx.borrow().is_some()
            {
                let mut finished = guard.active.take().expect("checked");
                let outcome = *finished.done_rx.borrow();
                if let Some(waiter) = finished.waiter.take() {
                    let _ = waiter.await;
                }
                guard.last_error = match outcome {
                    Some(AttemptOutcome::ExitedErr) => Some(AccountError::CodeRejected),
                    Some(AttemptOutcome::Expired) => Some(AccountError::TimedOut),
                    _ => None,
                };
            }
        }

        if self.binary().is_none() {
            self.cancel_login().await;
            return AccountStatus {
                id: ProviderId::Claude,
                state: AccountState::NotInstalled,
                email: None,
                models: Vec::new(),
                cheap: None,
                smart: None,
                login_id: None,
                error: None,
            };
        }

        let (active_login_id, last_error) = {
            let guard = self.state.lock().await;
            (
                guard.active.as_ref().map(|a| a.login_id.clone()),
                guard.last_error.map(|e| e.message().to_owned()),
            )
        };

        if let Some(login_id) = active_login_id {
            return AccountStatus {
                id: ProviderId::Claude,
                state: AccountState::SigningIn,
                email: None,
                models: Vec::new(),
                cheap: None,
                smart: None,
                login_id: Some(login_id),
                error: None,
            };
        }

        match self.read_auth_status().await {
            Ok((true, email)) => AccountStatus {
                id: ProviderId::Claude,
                state: AccountState::SignedIn,
                email,
                models: claude_models(),
                cheap: Some("haiku".to_owned()),
                smart: Some("opus".to_owned()),
                login_id: None,
                error: None,
            },
            Ok((false, _)) => AccountStatus {
                id: ProviderId::Claude,
                state: AccountState::SignedOut,
                email: None,
                models: Vec::new(),
                cheap: None,
                smart: None,
                login_id: None,
                error: last_error,
            },
            Err(AccountError::NotInstalled) => AccountStatus {
                id: ProviderId::Claude,
                state: AccountState::NotInstalled,
                email: None,
                models: Vec::new(),
                cheap: None,
                smart: None,
                login_id: None,
                error: None,
            },
            Err(err) => AccountStatus {
                id: ProviderId::Claude,
                state: AccountState::SignedOut,
                email: None,
                models: Vec::new(),
                cheap: None,
                smart: None,
                login_id: None,
                error: Some(err.message().to_owned()),
            },
        }
    }

    pub(crate) async fn start_login(&self) -> Result<LoginStart, AccountError> {
        self.cancel_login().await;
        let Some(program) = self.binary() else {
            return Err(AccountError::NotInstalled);
        };
        let mut command = build_command(
            &program,
            &self.cwd,
            &self.base_env,
            CONFIG_ENV_KEY,
            &self.config_dir,
            &[("BROWSER", "/bin/true")],
        )?;
        // Always use Anthropic Console sign-in; never `--claudeai`.
        command.args(["auth", "login", "--console"]);
        let mut child = command.spawn().map_err(map_spawn_error)?;
        let child_pid = child.id();
        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().ok_or(AccountError::ProcessFailed)?;
        let stderr = child.stderr.take();
        let stderr_drain = tokio::spawn(drain_stream(stderr));

        let url_result =
            tokio::time::timeout(self.command_timeout, read_login_url(&mut stdout)).await;
        let raw_url = match url_result {
            Ok(Ok(url)) => url,
            Ok(Err(err)) => {
                stderr_drain.abort();
                kill_and_reap(&mut child).await;
                return Err(err);
            }
            Err(_) => {
                stderr_drain.abort();
                kill_and_reap(&mut child).await;
                return Err(AccountError::TimedOut);
            }
        };

        let url = match validate_login_url(&raw_url, CLAUDE_HOST) {
            Ok(valid) => valid,
            Err(err) => {
                stderr_drain.abort();
                kill_and_reap(&mut child).await;
                return Err(err);
            }
        };

        let login_id = random_login_id()?;
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (done_tx, done_rx) = watch::channel(None);
        let state = self.state.clone();
        let deadline = Instant::now() + self.attempt_ttl;
        let my_login_id = login_id.clone();

        let waiter = tokio::spawn(async move {
            let outcome =
                wait_for_claude_login(child, stdout, stderr_drain, cancel_rx, deadline).await;
            let _ = done_tx.send(Some(outcome));
            let mut guard = state.lock().await;
            if guard
                .active
                .as_ref()
                .is_some_and(|a| a.login_id == my_login_id)
            {
                guard.active.take();
                guard.last_error = match outcome {
                    AttemptOutcome::ExitedErr => Some(AccountError::CodeRejected),
                    AttemptOutcome::Expired => Some(AccountError::TimedOut),
                    AttemptOutcome::ExitedOk | AttemptOutcome::Cancelled => None,
                };
            }
        });

        let mut guard = self.state.lock().await;
        guard.last_error = None;
        guard.active = Some(ActiveAttempt {
            login_id: login_id.clone(),
            stdin: Arc::new(Mutex::new(stdin)),
            cancel_tx: Some(cancel_tx),
            done_rx,
            waiter: Some(waiter),
            child_pid,
        });

        Ok(LoginStart {
            login_id,
            url,
            user_code: None,
        })
    }

    pub(crate) async fn submit_code(&self, login_id: &str, code: &str) -> Result<(), AccountError> {
        let trimmed = code.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_CODE_BYTES
            || trimmed.contains(['\r', '\n', '\0'])
        {
            return Err(AccountError::InvalidCode);
        }

        let (stdin, mut done_rx) = {
            let guard = self.state.lock().await;
            let Some(active) = guard.active.as_ref() else {
                return Err(AccountError::NoActiveLogin);
            };
            if active.login_id != login_id {
                return Err(AccountError::NoActiveLogin);
            }
            (active.stdin.clone(), active.done_rx.clone())
        };

        let mut writer = {
            let mut stdin_guard = stdin.lock().await;
            stdin_guard.take().ok_or(AccountError::NoActiveLogin)?
        };
        let mut payload = String::with_capacity(trimmed.len() + 1);
        payload.push_str(trimmed);
        payload.push('\n');
        if writer.write_all(payload.as_bytes()).await.is_err() || writer.flush().await.is_err() {
            drop(writer);
            self.cancel_login().await;
            let mut guard = self.state.lock().await;
            guard.last_error = Some(AccountError::ProcessFailed);
            return Err(AccountError::ProcessFailed);
        }
        drop(writer);

        let wait = tokio::time::timeout(self.command_timeout, async move {
            loop {
                if let Some(outcome) = *done_rx.borrow() {
                    return outcome;
                }
                if done_rx.changed().await.is_err() {
                    return AttemptOutcome::Cancelled;
                }
            }
        })
        .await;

        match wait {
            Ok(AttemptOutcome::ExitedOk) => {
                // Confirm with `claude auth status --json` as required.
                match self.read_auth_status().await {
                    Ok((true, _)) => Ok(()),
                    _ => Err(AccountError::CodeRejected),
                }
            }
            Ok(AttemptOutcome::ExitedErr) => Err(AccountError::CodeRejected),
            Ok(AttemptOutcome::Expired) => Err(AccountError::TimedOut),
            Ok(AttemptOutcome::Cancelled) => Err(AccountError::NoActiveLogin),
            Err(_) => {
                self.cancel_login().await;
                let mut guard = self.state.lock().await;
                guard.last_error = Some(AccountError::TimedOut);
                Err(AccountError::TimedOut)
            }
        }
    }

    pub(crate) async fn cancel_login(&self) {
        let active = {
            let mut guard = self.state.lock().await;
            guard.last_error = None;
            guard.active.take()
        };
        if let Some(mut attempt) = active {
            if let Some(cancel) = attempt.cancel_tx.take() {
                let _ = cancel.send(());
            }
            if let Some(waiter) = attempt.waiter.take() {
                let _ = tokio::time::timeout(Duration::from_secs(4), waiter).await;
            }
            signal_kill_group(attempt.child_pid);
        }
    }

    pub(crate) async fn logout(&self) -> Result<(), AccountError> {
        self.cancel_login().await;
        let Some(program) = self.binary() else {
            return Err(AccountError::NotInstalled);
        };
        let mut command = build_command(
            &program,
            &self.cwd,
            &self.base_env,
            CONFIG_ENV_KEY,
            &self.config_dir,
            &[],
        )?;
        command.args(["auth", "logout"]);
        let mut child = command.spawn().map_err(map_spawn_error)?;
        drop(child.stdin.take());
        let stdout_drain = tokio::spawn(drain_stream(child.stdout.take()));
        let stderr_drain = tokio::spawn(drain_stream(child.stderr.take()));
        let status = tokio::time::timeout(self.command_timeout, child.wait()).await;
        stdout_drain.abort();
        stderr_drain.abort();
        match status {
            Ok(Ok(exit)) if exit.success() => Ok(()),
            Ok(Ok(_)) => Err(AccountError::ProcessFailed),
            Ok(Err(_)) => Err(AccountError::ProcessFailed),
            Err(_) => {
                kill_and_reap(&mut child).await;
                Err(AccountError::TimedOut)
            }
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.cancel_login().await;
    }
}

async fn wait_for_claude_login(
    mut child: Child,
    stdout: ChildStdout,
    stderr_drain: JoinHandle<()>,
    cancel_rx: oneshot::Receiver<()>,
    deadline: Instant,
) -> AttemptOutcome {
    let stdout_drain = tokio::spawn(drain_stream(Some(stdout)));
    let outcome = tokio::select! {
        status = child.wait() => {
            match status {
                Ok(exit) if exit.success() => AttemptOutcome::ExitedOk,
                _ => AttemptOutcome::ExitedErr,
            }
        }
        _ = cancel_rx => {
            kill_and_reap(&mut child).await;
            AttemptOutcome::Cancelled
        }
        _ = tokio::time::sleep_until(deadline) => {
            kill_and_reap(&mut child).await;
            AttemptOutcome::Expired
        }
    };
    stdout_drain.abort();
    stderr_drain.abort();
    outcome
}

async fn read_login_url(stdout: &mut ChildStdout) -> Result<String, AccountError> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let n = stdout
            .read(&mut chunk)
            .await
            .map_err(|_| AccountError::ProcessFailed)?;
        if n == 0 {
            if let Some(url) = extract_url(&buffer, true) {
                return Ok(url);
            }
            return Err(AccountError::ProcessFailed);
        }
        if buffer.len() + n > MAX_OUTPUT_BYTES {
            return Err(AccountError::ProcessFailed);
        }
        buffer.extend_from_slice(&chunk[..n]);
        if let Some(url) = extract_url(&buffer, false) {
            return Ok(url);
        }
    }
}

/// Extracts the first `https://` or `http://` token from `claude auth login`
/// output once a trailing whitespace character confirms the URL is complete
/// (or at EOF).
fn extract_url(buffer: &[u8], eof: bool) -> Option<String> {
    let text = String::from_utf8_lossy(buffer);
    let start = text
        .find("https://")
        .into_iter()
        .chain(text.find("http://"))
        .min()?;
    let rest = &text[start..];
    if let Some(end) = rest.find(|c: char| c.is_whitespace()) {
        return Some(rest[..end].to_owned());
    }
    eof.then(|| rest.to_owned())
}

async fn read_capped<R: AsyncReadExt + Unpin>(stream: Option<R>) -> std::io::Result<Vec<u8>> {
    let Some(mut reader) = stream else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        let room = MAX_OUTPUT_BYTES.saturating_sub(out.len());
        if room == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n.min(room)]);
    }
    Ok(out)
}

async fn drain_stream<R: AsyncReadExt + Unpin>(stream: Option<R>) {
    let Some(mut reader) = stream else {
        return;
    };
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
}

fn map_spawn_error(error: std::io::Error) -> AccountError {
    match error.kind() {
        ErrorKind::NotFound | ErrorKind::PermissionDenied => AccountError::NotInstalled,
        _ => AccountError::ProcessFailed,
    }
}
