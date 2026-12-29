//! Claude Code CLI adapter (`claude auth status/login/logout` and `-p` streaming).
//!
//! Uses `--console` exclusively (never `--claudeai`). Accepts authorization
//! addresses only on `https://platform.claude.com`. For streaming turns, the
//! prompt goes on stdin and system instructions live in a private 0600 file
//! deleted immediately after the step ends.

use std::{
    collections::HashMap,
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

use serde::Deserialize;
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
    sync::{Mutex, mpsc, oneshot, watch},
    task::JoinHandle,
    time::Instant,
};

use crate::{
    AccountError, AccountState, AccountStatus, LoginStart, ModelInfo, ProviderId, TurnCancel,
    TurnError, TurnEvent, TurnFailureReason, TurnRequest, TurnStream, TurnUsage, build_command,
    ensure_private_dir, kill_and_reap, random_login_id, resolve_binary,
    sanitize::classify_provider_error, signal_kill_group, validate_login_url,
};

/// Only allowed host for Claude Console sign-in URLs.
pub const CLAUDE_HOST: &str = "platform.claude.com";

const CONFIG_ENV_KEY: &str = "CLAUDE_CONFIG_DIR";
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_STDERR_BYTES: usize = 8 * 1024;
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

/// Removes the private system-prompt file whenever dropped.
struct PromptFileGuard {
    path: PathBuf,
}

impl PromptFileGuard {
    fn create(dir: &Path, content: &str) -> Result<Self, TurnError> {
        ensure_private_dir(dir)
            .map_err(|_| TurnError::from_reason(TurnFailureReason::ProviderError))?;
        let name = random_login_id()
            .map_err(|_| TurnError::from_reason(TurnFailureReason::ProviderError))?;
        let path = dir.join(format!("{name}.md"));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|_| TurnError::from_reason(TurnFailureReason::ProviderError))?;
        file.write_all(content.as_bytes()).map_err(|_| {
            let _ = fs::remove_file(&path);
            TurnError::from_reason(TurnFailureReason::ProviderError)
        })?;
        file.flush().map_err(|_| {
            let _ = fs::remove_file(&path);
            TurnError::from_reason(TurnFailureReason::ProviderError)
        })?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PromptFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub(crate) struct ClaudeManager {
    config_dir: PathBuf,
    cwd: PathBuf,
    prompts_dir: PathBuf,
    override_bin: Option<PathBuf>,
    base_env: HashMap<String, OsString>,
    attempt_ttl: Duration,
    command_timeout: Duration,
    step_timeout: Duration,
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
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        config_dir: PathBuf,
        cwd: PathBuf,
        prompts_dir: PathBuf,
        override_bin: Option<PathBuf>,
        base_env: HashMap<String, OsString>,
        attempt_ttl: Duration,
        command_timeout: Duration,
        step_timeout: Duration,
    ) -> Self {
        Self {
            config_dir,
            cwd,
            prompts_dir,
            override_bin,
            base_env,
            attempt_ttl,
            command_timeout,
            step_timeout,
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

    pub(crate) async fn start_turn(&self, req: TurnRequest) -> Result<TurnStream, TurnError> {
        let Some(program) = self.binary() else {
            return Err(TurnError::from_reason(TurnFailureReason::NotConnected));
        };
        let prompt_file = PromptFileGuard::create(&self.prompts_dir, &req.instructions)?;
        let mut command = build_command(
            &program,
            &self.cwd,
            &self.base_env,
            CONFIG_ENV_KEY,
            &self.config_dir,
            &[],
        )
        .map_err(|_| TurnError::from_reason(TurnFailureReason::ProviderError))?;
        // Prompt goes strictly on stdin; instructions go in a private 0600 file.
        command.args([
            "-p",
            "--model",
            &req.model,
            "--tools",
            "",
            "--system-prompt-file",
        ]);
        command.arg(prompt_file.path());
        command.args([
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--verbose",
            "--setting-sources",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--disable-slash-commands",
        ]);
        let mut child = command.spawn().map_err(|error| match error.kind() {
            ErrorKind::NotFound | ErrorKind::PermissionDenied => {
                TurnError::from_reason(TurnFailureReason::NotConnected)
            }
            _ => TurnError::from_reason(TurnFailureReason::ProviderError),
        })?;
        let pid_atomic = Arc::new(AtomicU32::new(child.id().unwrap_or(0)));
        let done_flag = Arc::new(AtomicBool::new(false));
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| TurnError::from_reason(TurnFailureReason::ProviderError))?;
        let stderr = child.stderr.take();

        let (tx, rx) = mpsc::channel(64);
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let timeout = self.step_timeout;
        let input = req.input;
        let allow_empty = req.allow_empty;
        let task_done = done_flag.clone();
        let task_pid = pid_atomic.clone();
        let task = tokio::spawn(async move {
            run_claude_turn(
                child,
                task_pid,
                stdin,
                stdout,
                stderr,
                prompt_file,
                input,
                allow_empty,
                timeout,
                tx,
                cancel_rx,
            )
            .await;
            task_done.store(true, Ordering::Release);
        });

        Ok(TurnStream::new(
            rx,
            TurnCancel::new(cancel_tx, Some(pid_atomic), done_flag, task),
        ))
    }

    pub(crate) async fn shutdown(&self) {
        self.cancel_login().await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_claude_turn(
    mut child: Child,
    pid_atomic: Arc<AtomicU32>,
    stdin: Option<ChildStdin>,
    stdout: ChildStdout,
    stderr: Option<tokio::process::ChildStderr>,
    _prompt_file: PromptFileGuard,
    input: String,
    allow_empty: bool,
    timeout: Duration,
    tx: mpsc::Sender<Result<TurnEvent, TurnError>>,
    mut cancel_rx: oneshot::Receiver<()>,
) {
    let mut writer_task = stdin.map(|mut w| {
        tokio::spawn(async move {
            let _ = w.write_all(input.as_bytes()).await;
            let _ = w.flush().await;
            drop(w);
        })
    });
    let stderr_task = tokio::spawn(read_capped_limit(stderr, MAX_STDERR_BYTES));
    let mut lines = BufReader::new(stdout).lines();

    let mut accumulated = String::new();
    let mut saw_result = false;
    let mut reported_model: Option<String> = None;
    let mut reported_usage: Option<TurnUsage> = None;
    let mut result_text: Option<String> = None;
    let mut result_error: Option<TurnError> = None;

    let deadline = Instant::now() + timeout;
    let outcome: Result<(), TurnError> = loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                kill_and_reap(&mut child).await;
                pid_atomic.store(0, Ordering::Release);
                if let Some(t) = writer_task.take() { t.abort(); }
                stderr_task.abort();
                return;
            }
            _ = tokio::time::sleep_until(deadline) => {
                kill_and_reap(&mut child).await;
                pid_atomic.store(0, Ordering::Release);
                if let Some(t) = writer_task.take() { t.abort(); }
                stderr_task.abort();
                break Err(TurnError::from_reason(TurnFailureReason::TimedOut));
            }
            next_line = lines.next_line() => {
                match next_line {
                    Ok(Some(line)) => {
                        let Ok(value) = serde_json::from_str::<Value>(&line) else {
                            continue;
                        };
                        match value.get("type").and_then(Value::as_str) {
                            Some("stream_event") => {
                                if let Some(delta) = extract_claude_delta(&value) {
                                    accumulated.push_str(delta);
                                    if tx.send(Ok(TurnEvent::Delta(delta.to_owned()))).await.is_err() {
                                        kill_and_reap(&mut child).await;
                                        pid_atomic.store(0, Ordering::Release);
                                        if let Some(t) = writer_task.take() { t.abort(); }
                                        stderr_task.abort();
                                        return;
                                    }
                                }
                            }
                            Some("result") => {
                                saw_result = true;
                                reported_usage = parse_claude_usage(value.get("usage"));
                                reported_model = parse_claude_model(value.get("modelUsage"));
                                let is_error = value
                                    .get("is_error")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false);
                                if is_error {
                                    let msg = extract_claude_error_text(&value);
                                    result_error = Some(classify_provider_error(&msg, None));
                                } else if let Some(text) = value.get("result").and_then(Value::as_str) {
                                    result_text = Some(text.to_owned());
                                }
                            }
                            _ => {
                                // Ignore unknown line types.
                            }
                        }
                    }
                    Ok(None) => break Ok(()),
                    Err(_) => break Err(TurnError::from_reason(TurnFailureReason::ProviderError)),
                }
            }
        }
    };

    if let Some(t) = writer_task {
        let _ = tokio::time::timeout(Duration::from_secs(1), t).await;
    }

    if let Err(err) = outcome {
        if pid_atomic.load(Ordering::Acquire) != 0 {
            kill_and_reap(&mut child).await;
            pid_atomic.store(0, Ordering::Release);
        }
        let _ = tx.send(Err(err)).await;
        return;
    }

    let status = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
    if matches!(status, Ok(Ok(_))) {
        pid_atomic.store(0, Ordering::Release);
    } else {
        kill_and_reap(&mut child).await;
        pid_atomic.store(0, Ordering::Release);
    }
    let stderr_bytes = tokio::time::timeout(Duration::from_secs(1), stderr_task)
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(Result::ok)
        .unwrap_or_default();

    if let Some(err) = result_error {
        let _ = tx.send(Err(err)).await;
        return;
    }

    let exited_ok = matches!(status, Ok(Ok(exit)) if exit.success());
    if !exited_ok && !saw_result {
        let stderr_text = String::from_utf8_lossy(&stderr_bytes);
        let err = if stderr_text.trim().is_empty() {
            TurnError::from_reason(TurnFailureReason::ProviderError)
        } else {
            classify_provider_error(&stderr_text, None)
        };
        let _ = tx.send(Err(err)).await;
        return;
    }
    if !exited_ok {
        let stderr_text = String::from_utf8_lossy(&stderr_bytes);
        let err = classify_provider_error(&stderr_text, None);
        let _ = tx.send(Err(err)).await;
        return;
    }

    let final_text = if accumulated.is_empty() {
        result_text.unwrap_or_default()
    } else {
        accumulated
    };
    if final_text.trim().is_empty() && !allow_empty {
        let _ = tx
            .send(Err(TurnError::from_reason(TurnFailureReason::EmptyAnswer)))
            .await;
        return;
    }
    let _ = tx
        .send(Ok(TurnEvent::Done {
            text: final_text,
            model: reported_model,
            usage: reported_usage,
        }))
        .await;
}

fn extract_claude_delta(value: &Value) -> Option<&str> {
    let event = value.get("event")?;
    if event.get("type").and_then(Value::as_str) != Some("content_block_delta") {
        return None;
    }
    let delta = event.get("delta")?;
    if delta.get("type").and_then(Value::as_str) != Some("text_delta") {
        return None;
    }
    delta.get("text").and_then(Value::as_str)
}

fn parse_claude_usage(usage: Option<&Value>) -> Option<TurnUsage> {
    let obj = usage?.as_object()?;
    let input = obj.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let cache_read = obj
        .get("cache_read_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_create = obj
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = obj
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Some(TurnUsage {
        input_tokens: input
            .saturating_add(cache_read)
            .saturating_add(cache_create),
        cached_input_tokens: cache_read,
        output_tokens: output,
    })
}

fn parse_claude_model(model_usage: Option<&Value>) -> Option<String> {
    let map = model_usage?.as_object()?;
    if map.is_empty() {
        return None;
    }
    if map.len() == 1 {
        return map.keys().next().cloned();
    }
    map.iter()
        .max_by_key(|(_, v)| {
            v.get("outputTokens")
                .or_else(|| v.get("output_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
        })
        .map(|(k, _)| k.clone())
}

fn extract_claude_error_text(value: &Value) -> String {
    if let Some(text) = value.get("result").and_then(Value::as_str)
        && !text.trim().is_empty()
    {
        return text.to_owned();
    }
    if let Some(text) = value.get("error").and_then(Value::as_str)
        && !text.trim().is_empty()
    {
        return text.to_owned();
    }
    if let Some(arr) = value.get("errors").and_then(Value::as_array) {
        let joined: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
        if !joined.is_empty() {
            return joined.join("; ");
        }
    }
    String::new()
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
    read_capped_limit(stream, MAX_OUTPUT_BYTES).await
}

async fn read_capped_limit<R: AsyncReadExt + Unpin>(
    stream: Option<R>,
    limit: usize,
) -> std::io::Result<Vec<u8>> {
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
        let room = limit.saturating_sub(out.len());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn claude_turn_zeros_pid_after_reap() {
        let pid_atomic = Arc::new(AtomicU32::new(0));
        let done_flag = Arc::new(AtomicBool::new(false));
        let (tx, mut rx) = mpsc::channel(8);
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let dir = std::env::temp_dir().join(format!("zt-pid-test-{}", random_login_id().unwrap()));
        let prompt_file = PromptFileGuard::create(&dir, "inst").unwrap();
        let mut command = tokio::process::Command::new("sh");
        command
            .args([
                "-c",
                r#"printf '%s\n' '{"type":"result","is_error":false,"result":"ok"}'"#,
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        let mut child = command.spawn().unwrap();
        pid_atomic.store(child.id().unwrap(), Ordering::Release);
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take();
        let pid_check = pid_atomic.clone();
        let done_check = done_flag.clone();
        let handle = tokio::spawn(async move {
            run_claude_turn(
                child,
                pid_check,
                stdin,
                stdout,
                stderr,
                prompt_file,
                "hi".to_owned(),
                false,
                Duration::from_secs(5),
                tx,
                cancel_rx,
            )
            .await;
            done_check.store(true, Ordering::Release);
        });
        let cancel = TurnCancel::new(cancel_tx, Some(pid_atomic.clone()), done_flag, handle);
        let ev = rx.recv().await.expect("event").expect("ok");
        assert!(matches!(ev, TurnEvent::Done { .. }));
        assert_eq!(
            pid_atomic.load(Ordering::Acquire),
            0,
            "pid_atomic must be 0 immediately after child is waited for"
        );
        drop(cancel);
        let _ = fs::remove_dir_all(&dir);
    }
}
