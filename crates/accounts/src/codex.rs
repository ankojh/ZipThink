//! Codex app-server adapter (`codex app-server`, JSON lines over stdio).
//!
//! Keeps one long-lived `codex app-server` child started on first use and
//! restarts it automatically if it exits. Accepts login URLs only on
//! `https://auth.openai.com`. Routes turn notifications strictly by `threadId`
//! so concurrent runs share one app-server safely.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    io::ErrorKind,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::ChildStdin,
    sync::{Mutex, mpsc, oneshot},
    task::JoinHandle,
    time::Instant,
};

use crate::{
    AccountError, AccountState, AccountStatus, LoginMethod, LoginStart, ModelInfo, OwnedChild,
    ProviderId, TurnCancel, TurnError, TurnEvent, TurnFailureReason, TurnRequest, TurnStream,
    TurnUsage, build_command, resolve_binary, sanitize::classify_provider_error,
    validate_login_url,
};

/// Only allowed host for Codex ChatGPT and device-code sign-in URLs.
pub const CODEX_HOST: &str = "auth.openai.com";

const CONFIG_ENV_KEY: &str = "CODEX_HOME";

/// Flags verified against `codex-cli 0.180.0` with `--strict-config` while
/// signed out to disable apps, plugins, skills discovery, web search, shell
/// tools, and extra injected instruction sections.
const CODEX_APP_SERVER_ARGS: &[&str] = &[
    "app-server",
    "--enable",
    "skip_host_skill_discovery",
    "--enable",
    "omit_skill_descriptions",
    "--disable",
    "apps",
    "--disable",
    "plugins",
    "--disable",
    "remote_plugin",
    "--disable",
    "shell_tool",
    "--disable",
    "shell_snapshot",
    "--disable",
    "unified_exec",
    "--disable",
    "unified_exec_tty",
    "--disable",
    "incremental_exec_tools",
    "--disable",
    "incremental_tools",
    "--disable",
    "incremental_tools_legacy",
    "--disable",
    "multi_agent",
    "--disable",
    "browser_use",
    "--disable",
    "browser_use_external",
    "--disable",
    "computer_use",
    "--disable",
    "image_generation",
    "--disable",
    "view_image",
    "--disable",
    "tool_suggest",
    "--disable",
    "skill_mcp_dependency_install",
    "--disable",
    "hooks",
    "--disable",
    "goals",
    "--disable",
    "pets",
    "--disable",
    "sleep_tool",
    "-c",
    "web_search=\"disabled\"",
    "-c",
    "include_apps_instructions=false",
    "-c",
    "include_collaboration_mode_instructions=false",
    "-c",
    "include_environment_context=false",
    "-c",
    "include_environment_context_time=false",
    "-c",
    "include_permissions_instructions=false",
    "-c",
    "allow_login_shell=false",
    "-c",
    "project_doc_max_bytes=0",
    "-c",
    "analytics.enabled=false",
];

#[derive(Deserialize)]
struct GetAccountResponse {
    #[serde(default)]
    account: Option<CodexAccount>,
}

#[derive(Deserialize)]
struct CodexAccount {
    #[serde(default)]
    email: Option<String>,
}

#[derive(Deserialize)]
struct ModelListResponse {
    #[serde(default)]
    data: Vec<CodexModel>,
}

#[derive(Deserialize)]
struct CodexModel {
    id: String,
    #[serde(rename = "displayName")]
    display_name: String,
    #[serde(rename = "isDefault", default)]
    is_default: bool,
    #[serde(default)]
    hidden: bool,
}

#[derive(Deserialize)]
struct LoginCompletedParams {
    #[serde(rename = "loginId", default)]
    login_id: Option<String>,
    #[serde(default)]
    success: bool,
}

struct ActiveLogin {
    login_id: String,
    expiry: JoinHandle<()>,
}

impl Drop for ActiveLogin {
    fn drop(&mut self) {
        self.expiry.abort();
    }
}

#[derive(Default)]
struct LoginState {
    active: Option<ActiveLogin>,
    last_error: Option<AccountError>,
}

struct RpcCallError {
    kind: AccountError,
    detail: Option<String>,
}

impl RpcCallError {
    fn plain(kind: AccountError) -> Self {
        Self { kind, detail: None }
    }
}

type PendingMap = HashMap<u64, oneshot::Sender<Result<Value, RpcCallError>>>;

enum ThreadNotification {
    TurnStarted {
        turn_id: String,
    },
    ItemStarted {
        turn_id: Option<String>,
        item_id: String,
        is_commentary: bool,
    },
    ItemCompleted {
        turn_id: Option<String>,
        item_id: Option<String>,
        item_type: Option<String>,
        is_commentary: bool,
        text: Option<String>,
    },
    Delta {
        turn_id: Option<String>,
        item_id: Option<String>,
        text: String,
    },
    TokenUsage {
        turn_id: Option<String>,
        usage: TurnUsage,
    },
    Error {
        turn_id: Option<String>,
        will_retry: bool,
        error: Value,
    },
    TurnCompleted {
        turn_id: Option<String>,
        status: String,
        error: Option<Value>,
        items: Option<Vec<Value>>,
    },
    ProcessDied,
}

type ThreadListenerMap = HashMap<String, mpsc::UnboundedSender<ThreadNotification>>;

/// Maps `thread_id` -> `Some(turn_id)` once `turn/interrupt` has been sent
/// (or `None` while waiting for `turn/start` or `turn/started` to reveal the id).
type InterruptOnStartMap = HashMap<String, Option<String>>;
/// Maps timed-out `turn/start` JSON-RPC request ids -> `thread_id`.
type InterruptOnRpcIdMap = HashMap<u64, String>;

struct CodexProcess {
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<PendingMap>>,
    thread_listeners: Arc<Mutex<ThreadListenerMap>>,
    interrupt_on_start: Arc<Mutex<InterruptOnStartMap>>,
    interrupt_on_rpc_id: Arc<Mutex<InterruptOnRpcIdMap>>,
    next_id: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
    child: Arc<Mutex<OwnedChild>>,
    reader: JoinHandle<()>,
    stderr: JoinHandle<()>,
}

async fn send_interrupt_once(
    stdin: &Arc<Mutex<ChildStdin>>,
    alive: &Arc<AtomicBool>,
    next_id: &Arc<AtomicU64>,
    interrupt_on_start: &Arc<Mutex<InterruptOnStartMap>>,
    thread_id: &str,
    turn_id: &str,
) {
    if !alive.load(Ordering::Acquire) {
        return;
    }
    let should_send = {
        let mut map = interrupt_on_start.lock().await;
        match map.get(thread_id) {
            Some(Some(existing)) if existing == turn_id => false,
            _ => {
                map.insert(thread_id.to_owned(), Some(turn_id.to_owned()));
                true
            }
        }
    };
    if !should_send {
        return;
    }
    let id = next_id.fetch_add(1, Ordering::Relaxed);
    let Ok(mut line) = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "turn/interrupt",
        "params": { "threadId": thread_id, "turnId": turn_id },
    })) else {
        return;
    };
    line.push(b'\n');
    let mut guard = stdin.lock().await;
    let _ = guard.write_all(&line).await;
    let _ = guard.flush().await;
}

impl CodexProcess {
    async fn call_raw(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, RpcCallError> {
        self.call_raw_for_turn(method, params, timeout, None).await
    }

    async fn call_raw_for_turn(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        interrupt_thread_on_timeout: Option<&str>,
    ) -> Result<Value, RpcCallError> {
        if !self.alive.load(Ordering::Acquire) {
            return Err(RpcCallError::plain(AccountError::ProcessFailed));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().await;
            pending.insert(id, tx);
        }
        let mut line = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|_| RpcCallError::plain(AccountError::ProcessFailed))?;
        line.push(b'\n');
        let write_res = {
            let mut stdin = self.stdin.lock().await;
            tokio::time::timeout(timeout, async {
                stdin.write_all(&line).await?;
                stdin.flush().await
            })
            .await
        };
        if !matches!(write_res, Ok(Ok(()))) {
            let mut pending = self.pending.lock().await;
            pending.remove(&id);
            self.alive.store(false, Ordering::Release);
            return Err(RpcCallError::plain(AccountError::ProcessFailed));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(RpcCallError::plain(AccountError::ProcessFailed)),
            Err(_) => {
                let mut pending = self.pending.lock().await;
                pending.remove(&id);
                if let Some(thread_id) = interrupt_thread_on_timeout {
                    let mut by_thread = self.interrupt_on_start.lock().await;
                    by_thread.entry(thread_id.to_owned()).or_insert(None);
                    drop(by_thread);
                    let mut by_rpc = self.interrupt_on_rpc_id.lock().await;
                    by_rpc.insert(id, thread_id.to_owned());
                }
                Err(RpcCallError::plain(AccountError::TimedOut))
            }
        }
    }

    async fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, AccountError> {
        self.call_raw(method, params, timeout)
            .await
            .map_err(|e| e.kind)
    }

    async fn notify(&self, method: &str) -> Result<(), AccountError> {
        let mut line = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "method": method,
        }))
        .map_err(|_| AccountError::ProcessFailed)?;
        line.push(b'\n');
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(&line)
            .await
            .map_err(|_| AccountError::ProcessFailed)?;
        stdin.flush().await.map_err(|_| AccountError::ProcessFailed)
    }

    async fn mark_interrupt_on_start(&self, thread_id: &str) {
        let mut map = self.interrupt_on_start.lock().await;
        map.entry(thread_id.to_owned()).or_insert(None);
    }

    async fn clear_interrupt_on_start(&self, thread_id: &str) {
        let mut map = self.interrupt_on_start.lock().await;
        map.remove(thread_id);
    }

    async fn interrupt_turn(&self, thread_id: &str, turn_id: &str) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        let should_send = {
            let mut map = self.interrupt_on_start.lock().await;
            match map.get(thread_id) {
                Some(Some(existing)) if existing == turn_id => false,
                _ => {
                    map.insert(thread_id.to_owned(), Some(turn_id.to_owned()));
                    true
                }
            }
        };
        if !should_send {
            return;
        }
        let _ = self
            .call_raw(
                "turn/interrupt",
                json!({ "threadId": thread_id, "turnId": turn_id }),
                Duration::from_secs(5),
            )
            .await;
    }

    async fn stop(&self) {
        self.alive.store(false, Ordering::Release);
        self.reader.abort();
        self.stderr.abort();
        {
            let mut pending = self.pending.lock().await;
            for (_, tx) in pending.drain() {
                let _ = tx.send(Err(RpcCallError::plain(AccountError::ProcessFailed)));
            }
        }
        {
            let mut listeners = self.thread_listeners.lock().await;
            for (_, tx) in listeners.drain() {
                let _ = tx.send(ThreadNotification::ProcessDied);
            }
        }
        {
            self.interrupt_on_start.lock().await.clear();
            self.interrupt_on_rpc_id.lock().await.clear();
        }
        let mut child = self.child.lock().await;
        child.kill_and_reap().await;
    }
}

impl Drop for CodexProcess {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        self.reader.abort();
        self.stderr.abort();
    }
}

pub(crate) struct CodexManager {
    config_dir: PathBuf,
    cwd: PathBuf,
    override_bin: Option<PathBuf>,
    base_env: HashMap<String, OsString>,
    attempt_ttl: Duration,
    command_timeout: Duration,
    step_timeout: Duration,
    process: Arc<Mutex<Option<Arc<CodexProcess>>>>,
    login: Arc<Mutex<LoginState>>,
}

impl CodexManager {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        config_dir: PathBuf,
        cwd: PathBuf,
        override_bin: Option<PathBuf>,
        base_env: HashMap<String, OsString>,
        attempt_ttl: Duration,
        command_timeout: Duration,
        step_timeout: Duration,
    ) -> Self {
        Self {
            config_dir,
            cwd,
            override_bin,
            base_env,
            attempt_ttl,
            command_timeout,
            step_timeout,
            process: Arc::new(Mutex::new(None)),
            login: Arc::new(Mutex::new(LoginState::default())),
        }
    }

    fn binary(&self) -> Option<PathBuf> {
        resolve_binary(self.override_bin.as_deref(), "codex", &self.base_env)
    }

    async fn ensure_process(&self) -> Result<Arc<CodexProcess>, AccountError> {
        let mut guard = self.process.lock().await;
        if let Some(existing) = guard.as_ref() {
            if existing.alive.load(Ordering::Acquire) {
                return Ok(existing.clone());
            }
            let dead = guard.take().expect("checked");
            dead.stop().await;
            let mut login = self.login.lock().await;
            if login.active.take().is_some() {
                login.last_error = Some(AccountError::ProcessFailed);
            }
        }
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
        command.args(CODEX_APP_SERVER_ARGS);
        let mut child = command.spawn().map_err(map_spawn_error)?;
        let stdin = Arc::new(Mutex::new(
            child.stdin.take().ok_or(AccountError::ProcessFailed)?,
        ));
        let stdout = child.stdout.take().ok_or(AccountError::ProcessFailed)?;
        let stderr_stream = child.stderr.take();

        let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(HashMap::new()));
        let thread_listeners: Arc<Mutex<ThreadListenerMap>> = Arc::new(Mutex::new(HashMap::new()));
        let interrupt_on_start: Arc<Mutex<InterruptOnStartMap>> =
            Arc::new(Mutex::new(HashMap::new()));
        let interrupt_on_rpc_id: Arc<Mutex<InterruptOnRpcIdMap>> =
            Arc::new(Mutex::new(HashMap::new()));
        let next_id = Arc::new(AtomicU64::new(1));
        let alive = Arc::new(AtomicBool::new(true));
        let login = self.login.clone();
        let reader_pending = pending.clone();
        let reader_listeners = thread_listeners.clone();
        let reader_interrupt_start = interrupt_on_start.clone();
        let reader_interrupt_rpc = interrupt_on_rpc_id.clone();
        let reader_next_id = next_id.clone();
        let reader_alive = alive.clone();
        let reader_stdin = stdin.clone();
        let reader = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    if let Some(method) = value.get("method").and_then(Value::as_str) {
                        if let Some(id) = value.get("id").filter(|v| !v.is_null()).cloned() {
                            // Server-initiated request: refuse approval/tool requests
                            // without touching pending RPC calls (id can collide).
                            let reply = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {
                                    "code": -32601,
                                    "message": "not supported",
                                },
                            });
                            let writer = reader_stdin.clone();
                            tokio::spawn(async move {
                                if let Ok(mut encoded) = serde_json::to_vec(&reply) {
                                    encoded.push(b'\n');
                                    let mut guard = writer.lock().await;
                                    let _ = guard.write_all(&encoded).await;
                                    let _ = guard.flush().await;
                                }
                            });
                        } else {
                            dispatch_notification(
                                method,
                                &value,
                                &login,
                                &reader_listeners,
                                &reader_interrupt_start,
                                &reader_stdin,
                                &reader_alive,
                                &reader_next_id,
                            )
                            .await;
                        }
                    } else if let Some(id) = value.get("id").and_then(Value::as_u64) {
                        let sender = {
                            let mut map = reader_pending.lock().await;
                            map.remove(&id)
                        };
                        if let Some(tx) = sender {
                            if let Some(err_val) = value.get("error") {
                                let detail = err_val
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned);
                                let _ = tx.send(Err(RpcCallError {
                                    kind: AccountError::ProcessFailed,
                                    detail,
                                }));
                            } else {
                                let result = value.get("result").cloned().unwrap_or(Value::Null);
                                let _ = tx.send(Ok(result));
                            }
                        } else {
                            let timed_out_thread = {
                                let mut map = reader_interrupt_rpc.lock().await;
                                map.remove(&id)
                            };
                            if let Some(thread_id) = timed_out_thread {
                                if let Some(turn_id) = value
                                    .get("result")
                                    .and_then(|r| r.get("turn"))
                                    .and_then(|t| t.get("id"))
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_owned)
                                {
                                    let stdin_bg = reader_stdin.clone();
                                    let alive_bg = reader_alive.clone();
                                    let next_id_bg = reader_next_id.clone();
                                    let int_map = reader_interrupt_start.clone();
                                    tokio::spawn(async move {
                                        send_interrupt_once(
                                            &stdin_bg,
                                            &alive_bg,
                                            &next_id_bg,
                                            &int_map,
                                            &thread_id,
                                            &turn_id,
                                        )
                                        .await;
                                    });
                                } else {
                                    reader_interrupt_start.lock().await.remove(&thread_id);
                                }
                            }
                        }
                    }
                }
            }
            reader_alive.store(false, Ordering::Release);
            {
                let mut map = reader_pending.lock().await;
                for (_, tx) in map.drain() {
                    let _ = tx.send(Err(RpcCallError::plain(AccountError::ProcessFailed)));
                }
            }
            {
                let mut listeners = reader_listeners.lock().await;
                for (_, tx) in listeners.drain() {
                    let _ = tx.send(ThreadNotification::ProcessDied);
                }
            }
            {
                reader_interrupt_start.lock().await.clear();
                reader_interrupt_rpc.lock().await.clear();
            }
            let mut state = login.lock().await;
            if state.active.take().is_some() {
                state.last_error = Some(AccountError::ProcessFailed);
            }
        });
        let stderr = tokio::spawn(drain_stream(stderr_stream));
        let proc = Arc::new(CodexProcess {
            stdin,
            pending,
            thread_listeners,
            interrupt_on_start,
            interrupt_on_rpc_id,
            next_id,
            alive,
            child: Arc::new(Mutex::new(OwnedChild::new(child))),
            reader,
            stderr,
        });

        let init = proc
            .call(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "zipthink",
                        "title": "ZipThink",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
                self.command_timeout,
            )
            .await;
        if let Err(err) = init {
            proc.stop().await;
            return Err(err);
        }
        if let Err(err) = proc.notify("initialized").await {
            proc.stop().await;
            return Err(err);
        }

        *guard = Some(proc.clone());
        Ok(proc)
    }

    async fn drop_process_if_same(&self, proc: &Arc<CodexProcess>) {
        let mut guard = self.process.lock().await;
        if guard.as_ref().is_some_and(|p| Arc::ptr_eq(p, proc)) {
            let dead = guard.take().expect("checked");
            dead.stop().await;
        }
    }

    async fn rpc(&self, method: &str, params: Value) -> Result<Value, AccountError> {
        // One automatic restart if the long-lived app-server died right before our call.
        for attempt in 0..2 {
            let proc = self.ensure_process().await?;
            match proc
                .call(method, params.clone(), self.command_timeout)
                .await
            {
                Ok(value) => return Ok(value),
                Err(AccountError::TimedOut) => {
                    self.drop_process_if_same(&proc).await;
                    return Err(AccountError::TimedOut);
                }
                Err(err) => {
                    self.drop_process_if_same(&proc).await;
                    if attempt == 1 || self.binary().is_none() {
                        return Err(err);
                    }
                }
            }
        }
        Err(AccountError::ProcessFailed)
    }

    async fn read_models(&self) -> (Vec<ModelInfo>, Option<String>, Option<String>) {
        let Ok(value) = self.rpc("model/list", json!({})).await else {
            return (Vec::new(), None, None);
        };
        let Ok(parsed) = serde_json::from_value::<ModelListResponse>(value) else {
            return (Vec::new(), None, None);
        };
        let visible: Vec<CodexModel> = parsed.data.into_iter().filter(|m| !m.hidden).collect();
        let cheap = visible
            .iter()
            .find(|m| m.id.to_ascii_lowercase().contains("luna"))
            .or_else(|| visible.last())
            .map(|m| m.id.clone());
        let smart = visible
            .iter()
            .find(|m| m.is_default)
            .or_else(|| visible.first())
            .map(|m| m.id.clone());
        let models = visible
            .into_iter()
            .map(|m| ModelInfo {
                id: m.id,
                name: m.display_name,
            })
            .collect();
        (models, cheap, smart)
    }

    pub(crate) async fn status(&self) -> AccountStatus {
        if self.binary().is_none() {
            self.cancel_login().await;
            return AccountStatus {
                id: ProviderId::Codex,
                state: AccountState::NotInstalled,
                email: None,
                models: Vec::new(),
                cheap: None,
                smart: None,
                login_id: None,
                error: None,
            };
        }

        // First make sure any active login wasn't dropped by a dead app-server.
        let (active_login_id, last_error) = {
            let proc_alive = {
                let guard = self.process.lock().await;
                guard
                    .as_ref()
                    .is_some_and(|p| p.alive.load(Ordering::Acquire))
            };
            let mut login = self.login.lock().await;
            if !proc_alive && login.active.take().is_some() {
                login.last_error = Some(AccountError::ProcessFailed);
            }
            (
                login.active.as_ref().map(|a| a.login_id.clone()),
                login.last_error.map(|e| e.message().to_owned()),
            )
        };

        if let Some(login_id) = active_login_id {
            return AccountStatus {
                id: ProviderId::Codex,
                state: AccountState::SigningIn,
                email: None,
                models: Vec::new(),
                cheap: None,
                smart: None,
                login_id: Some(login_id),
                error: None,
            };
        }

        match self
            .rpc("account/read", json!({ "refreshToken": false }))
            .await
        {
            Ok(value) => {
                let parsed: GetAccountResponse =
                    serde_json::from_value(value).unwrap_or(GetAccountResponse { account: None });
                if let Some(account) = parsed.account {
                    let (models, cheap, smart) = self.read_models().await;
                    AccountStatus {
                        id: ProviderId::Codex,
                        state: AccountState::SignedIn,
                        email: account.email,
                        models,
                        cheap,
                        smart,
                        login_id: None,
                        error: None,
                    }
                } else {
                    AccountStatus {
                        id: ProviderId::Codex,
                        state: AccountState::SignedOut,
                        email: None,
                        models: Vec::new(),
                        cheap: None,
                        smart: None,
                        login_id: None,
                        error: last_error,
                    }
                }
            }
            Err(AccountError::NotInstalled) => AccountStatus {
                id: ProviderId::Codex,
                state: AccountState::NotInstalled,
                email: None,
                models: Vec::new(),
                cheap: None,
                smart: None,
                login_id: None,
                error: None,
            },
            Err(err) => AccountStatus {
                id: ProviderId::Codex,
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

    pub(crate) async fn start_login(
        &self,
        method: LoginMethod,
    ) -> Result<LoginStart, AccountError> {
        self.cancel_login().await;
        if self.binary().is_none() {
            return Err(AccountError::NotInstalled);
        }
        let params = match method {
            LoginMethod::Browser => json!({ "type": "chatgpt" }),
            LoginMethod::Code => json!({ "type": "chatgptDeviceCode" }),
        };
        let proc = self.ensure_process().await?;
        let response = match proc
            .call("account/login/start", params, self.command_timeout)
            .await
        {
            Ok(val) => val,
            Err(err) => {
                self.drop_process_if_same(&proc).await;
                return Err(err);
            }
        };

        let login_id = response
            .get("loginId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or(AccountError::ProcessFailed)?
            .to_owned();
        let (raw_url, user_code) = match method {
            LoginMethod::Browser => {
                let url = response
                    .get("authUrl")
                    .and_then(Value::as_str)
                    .ok_or(AccountError::ProcessFailed)?;
                (url, None)
            }
            LoginMethod::Code => {
                let url = response
                    .get("verificationUrl")
                    .and_then(Value::as_str)
                    .ok_or(AccountError::ProcessFailed)?;
                let code = response
                    .get("userCode")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or(AccountError::ProcessFailed)?
                    .to_owned();
                (url, Some(code))
            }
        };

        let url = match validate_login_url(raw_url, CODEX_HOST) {
            Ok(valid) => valid,
            Err(err) => {
                let _ = proc
                    .call(
                        "account/login/cancel",
                        json!({ "loginId": login_id }),
                        self.command_timeout,
                    )
                    .await;
                return Err(err);
            }
        };

        let expiry_login = self.login.clone();
        let expiry_proc = self.process.clone();
        let expiry_id = login_id.clone();
        let ttl = self.attempt_ttl;
        let timeout = self.command_timeout;
        let expiry = tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            let should_cancel = {
                let mut state = expiry_login.lock().await;
                if state
                    .active
                    .as_ref()
                    .is_some_and(|a| a.login_id == expiry_id)
                {
                    state.active.take();
                    state.last_error = Some(AccountError::TimedOut);
                    true
                } else {
                    false
                }
            };
            if should_cancel {
                let proc = {
                    let guard = expiry_proc.lock().await;
                    guard.clone()
                };
                if let Some(proc) = proc {
                    let _ = proc
                        .call(
                            "account/login/cancel",
                            json!({ "loginId": expiry_id }),
                            timeout,
                        )
                        .await;
                }
            }
        });

        let mut state = self.login.lock().await;
        state.last_error = None;
        state.active = Some(ActiveLogin {
            login_id: login_id.clone(),
            expiry,
        });

        Ok(LoginStart {
            login_id,
            url,
            user_code,
        })
    }

    pub(crate) async fn cancel_login(&self) {
        let active = {
            let mut state = self.login.lock().await;
            state.last_error = None;
            state.active.take()
        };
        if let Some(attempt) = active {
            let login_id = attempt.login_id.clone();
            drop(attempt);
            let proc = {
                let guard = self.process.lock().await;
                guard.clone()
            };
            if let Some(proc) = proc
                && proc.alive.load(Ordering::Acquire)
            {
                let _ = proc
                    .call(
                        "account/login/cancel",
                        json!({ "loginId": login_id }),
                        self.command_timeout,
                    )
                    .await;
            }
        }
    }

    pub(crate) async fn logout(&self) -> Result<(), AccountError> {
        self.cancel_login().await;
        if self.binary().is_none() {
            return Err(AccountError::NotInstalled);
        }
        let _ = self.rpc("account/logout", json!({})).await?;
        Ok(())
    }

    pub(crate) async fn start_turn(&self, req: TurnRequest) -> Result<TurnStream, TurnError> {
        if self.binary().is_none() {
            return Err(TurnError::from_reason(TurnFailureReason::NotConnected));
        }
        let proc = self.ensure_process().await.map_err(|err| match err {
            AccountError::NotInstalled => TurnError::from_reason(TurnFailureReason::NotConnected),
            AccountError::TimedOut => TurnError::from_reason(TurnFailureReason::TimedOut),
            _ => TurnError::from_reason(TurnFailureReason::ProviderError),
        })?;

        let thread_resp = proc
            .call_raw(
                "thread/start",
                json!({
                    "ephemeral": true,
                    "sandbox": "read-only",
                    "approvalPolicy": "never",
                    "cwd": self.cwd.to_string_lossy(),
                    "model": req.model,
                    "baseInstructions": req.instructions,
                }),
                self.command_timeout,
            )
            .await
            .map_err(map_rpc_error)?;

        let thread_id = thread_resp
            .get("thread")
            .and_then(|t| t.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| TurnError::from_reason(TurnFailureReason::ProviderError))?
            .to_owned();
        let reported_model = thread_resp
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let (notif_tx, notif_rx) = mpsc::unbounded_channel();
        {
            let mut listeners = proc.thread_listeners.lock().await;
            listeners.insert(thread_id.clone(), notif_tx);
        }

        let (tx, rx) = mpsc::channel(64);
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let done_flag = Arc::new(AtomicBool::new(false));
        let task_done = done_flag.clone();
        let timeout = self.step_timeout;
        let cmd_timeout = self.command_timeout;
        let allow_empty = req.allow_empty;
        let input = req.input;
        let model = req.model;

        let task = tokio::spawn(async move {
            run_codex_turn(
                proc,
                thread_id,
                model,
                reported_model,
                input,
                allow_empty,
                cmd_timeout,
                timeout,
                notif_rx,
                tx,
                cancel_rx,
            )
            .await;
            task_done.store(true, Ordering::Release);
        });

        Ok(TurnStream::new(
            rx,
            TurnCancel::new(cancel_tx, None, done_flag, task),
        ))
    }

    pub(crate) async fn shutdown(&self) {
        self.cancel_login().await;
        let proc = {
            let mut guard = self.process.lock().await;
            guard.take()
        };
        if let Some(proc) = proc {
            proc.stop().await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_notification(
    method: &str,
    value: &Value,
    login: &Arc<Mutex<LoginState>>,
    listeners: &Arc<Mutex<ThreadListenerMap>>,
    interrupt_on_start: &Arc<Mutex<InterruptOnStartMap>>,
    stdin: &Arc<Mutex<ChildStdin>>,
    alive: &Arc<AtomicBool>,
    next_id: &Arc<AtomicU64>,
) {
    let Some(params) = value.get("params") else {
        return;
    };
    match method {
        "account/login/completed" => {
            if let Ok(done) = serde_json::from_value::<LoginCompletedParams>(params.clone()) {
                let mut state = login.lock().await;
                let matches = state
                    .active
                    .as_ref()
                    .is_some_and(|a| done.login_id.as_deref().is_none_or(|id| id == a.login_id));
                if matches {
                    state.active.take();
                    state.last_error = if done.success {
                        None
                    } else {
                        Some(AccountError::ProcessFailed)
                    };
                }
            }
        }
        "turn/started" => {
            let Some(thread_id) = params.get("threadId").and_then(Value::as_str) else {
                return;
            };
            let Some(turn_id) = params
                .get("turn")
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                return;
            };
            let should_interrupt = interrupt_on_start.lock().await.contains_key(thread_id);
            if should_interrupt {
                let stdin_bg = stdin.clone();
                let alive_bg = alive.clone();
                let next_id_bg = next_id.clone();
                let int_map = interrupt_on_start.clone();
                let tid = thread_id.to_owned();
                let turn = turn_id.to_owned();
                tokio::spawn(async move {
                    send_interrupt_once(&stdin_bg, &alive_bg, &next_id_bg, &int_map, &tid, &turn)
                        .await;
                });
            }
            let sender = {
                let map = listeners.lock().await;
                map.get(thread_id).cloned()
            };
            if let Some(tx) = sender {
                let _ = tx.send(ThreadNotification::TurnStarted {
                    turn_id: turn_id.to_owned(),
                });
            }
        }
        "item/started" => {
            let Some(thread_id) = params.get("threadId").and_then(Value::as_str) else {
                return;
            };
            let Some(item) = params.get("item") else {
                return;
            };
            if item.get("type").and_then(Value::as_str) != Some("agentMessage") {
                return;
            }
            let Some(item_id) = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                return;
            };
            let is_commentary = item.get("phase").and_then(Value::as_str) == Some("commentary");
            let turn_id = params
                .get("turnId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let sender = {
                let map = listeners.lock().await;
                map.get(thread_id).cloned()
            };
            if let Some(tx) = sender {
                let _ = tx.send(ThreadNotification::ItemStarted {
                    turn_id,
                    item_id: item_id.to_owned(),
                    is_commentary,
                });
            }
        }
        "item/completed" => {
            let Some(thread_id) = params.get("threadId").and_then(Value::as_str) else {
                return;
            };
            let Some(item) = params.get("item") else {
                return;
            };
            let item_type = item.get("type").and_then(Value::as_str).map(str::to_owned);
            let item_id = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let is_commentary = item.get("phase").and_then(Value::as_str) == Some("commentary");
            let text = item.get("text").and_then(Value::as_str).map(str::to_owned);
            let turn_id = params
                .get("turnId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let sender = {
                let map = listeners.lock().await;
                map.get(thread_id).cloned()
            };
            if let Some(tx) = sender {
                let _ = tx.send(ThreadNotification::ItemCompleted {
                    turn_id,
                    item_id,
                    item_type,
                    is_commentary,
                    text,
                });
            }
        }
        "item/agentMessage/delta" => {
            let Some(thread_id) = params.get("threadId").and_then(Value::as_str) else {
                return;
            };
            let Some(delta) = params.get("delta").and_then(Value::as_str) else {
                return;
            };
            let turn_id = params
                .get("turnId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let item_id = params
                .get("itemId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let sender = {
                let map = listeners.lock().await;
                map.get(thread_id).cloned()
            };
            if let Some(tx) = sender {
                let _ = tx.send(ThreadNotification::Delta {
                    turn_id,
                    item_id,
                    text: delta.to_owned(),
                });
            }
        }
        "thread/tokenUsage/updated" => {
            let Some(thread_id) = params.get("threadId").and_then(Value::as_str) else {
                return;
            };
            let Some(usage) = parse_codex_usage(params.get("tokenUsage")) else {
                return;
            };
            let turn_id = params
                .get("turnId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let sender = {
                let map = listeners.lock().await;
                map.get(thread_id).cloned()
            };
            if let Some(tx) = sender {
                let _ = tx.send(ThreadNotification::TokenUsage { turn_id, usage });
            }
        }
        "error" => {
            let Some(thread_id) = params.get("threadId").and_then(Value::as_str) else {
                return;
            };
            let turn_id = params
                .get("turnId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let will_retry = params
                .get("willRetry")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let error = params.get("error").cloned().unwrap_or(Value::Null);
            let sender = {
                let map = listeners.lock().await;
                map.get(thread_id).cloned()
            };
            if let Some(tx) = sender {
                let _ = tx.send(ThreadNotification::Error {
                    turn_id,
                    will_retry,
                    error,
                });
            }
        }
        "turn/completed" => {
            let Some(thread_id) = params.get("threadId").and_then(Value::as_str) else {
                return;
            };
            interrupt_on_start.lock().await.remove(thread_id);
            let Some(turn) = params.get("turn") else {
                return;
            };
            let turn_id = turn.get("id").and_then(Value::as_str).map(str::to_owned);
            let status = turn
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("failed")
                .to_owned();
            let error = turn.get("error").filter(|v| !v.is_null()).cloned();
            let items = turn.get("items").and_then(Value::as_array).cloned();
            let sender = {
                let map = listeners.lock().await;
                map.get(thread_id).cloned()
            };
            if let Some(tx) = sender {
                let _ = tx.send(ThreadNotification::TurnCompleted {
                    turn_id,
                    status,
                    error,
                    items,
                });
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_codex_turn(
    proc: Arc<CodexProcess>,
    thread_id: String,
    model: String,
    reported_model: Option<String>,
    input: String,
    allow_empty: bool,
    cmd_timeout: Duration,
    step_timeout: Duration,
    mut notif_rx: mpsc::UnboundedReceiver<ThreadNotification>,
    tx: mpsc::Sender<Result<TurnEvent, TurnError>>,
    mut cancel_rx: oneshot::Receiver<()>,
) {
    let start_call = proc.call_raw_for_turn(
        "turn/start",
        json!({
            "threadId": thread_id,
            "model": model,
            "input": [{ "type": "text", "text": input }],
        }),
        cmd_timeout,
        Some(&thread_id),
    );
    tokio::pin!(start_call);

    let turn_id = tokio::select! {
        _ = &mut cancel_rx => {
            // Mark thread for interrupt before awaiting so any `turn/started`
            // notification or late `turn/start` answer leads to `turn/interrupt`.
            proc.mark_interrupt_on_start(&thread_id).await;
            let cancel_deadline = Instant::now() + cmd_timeout;
            let mut found_turn_id: Option<String> = None;
            loop {
                tokio::select! {
                    _ = tokio::time::sleep_until(cancel_deadline) => break,
                    res = &mut start_call => {
                        match res {
                            Ok(resp) => {
                                found_turn_id = resp
                                    .get("turn")
                                    .and_then(|t| t.get("id"))
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_owned);
                            }
                            Err(err) if err.kind != AccountError::TimedOut => {
                                proc.clear_interrupt_on_start(&thread_id).await;
                            }
                            Err(_) => {}
                        }
                        break;
                    }
                    notif = notif_rx.recv() => {
                        match notif {
                            Some(ThreadNotification::TurnStarted { turn_id }) => {
                                found_turn_id = Some(turn_id);
                                break;
                            }
                            Some(ThreadNotification::ProcessDied) | None => break,
                            Some(_) => {}
                        }
                    }
                }
            }
            if let Some(tid) = found_turn_id {
                proc.interrupt_turn(&thread_id, &tid).await;
            }
            proc.thread_listeners.lock().await.remove(&thread_id);
            return;
        }
        res = &mut start_call => {
            match res {
                Ok(resp) => match resp
                    .get("turn")
                    .and_then(|t| t.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    Some(id) => id.to_owned(),
                    None => {
                        proc.thread_listeners.lock().await.remove(&thread_id);
                        let _ = tx.send(Err(TurnError::from_reason(TurnFailureReason::ProviderError))).await;
                        return;
                    }
                },
                Err(err) => {
                    proc.thread_listeners.lock().await.remove(&thread_id);
                    let _ = tx.send(Err(map_rpc_error(err))).await;
                    return;
                }
            }
        }
    };

    let mut commentary_items: HashSet<String> = HashSet::new();
    let mut last_answer_item_id: Option<String> = None;
    let mut completed_answer_texts: Vec<String> = Vec::new();
    let mut accumulated = String::new();
    let mut last_usage: Option<TurnUsage> = None;
    let mut last_error: Option<Value> = None;
    let deadline = Instant::now() + step_timeout;

    let result: Option<Result<TurnEvent, TurnError>> = loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                proc.interrupt_turn(&thread_id, &turn_id).await;
                break None;
            }
            _ = tokio::time::sleep_until(deadline) => {
                proc.interrupt_turn(&thread_id, &turn_id).await;
                break Some(Err(TurnError::from_reason(TurnFailureReason::TimedOut)));
            }
            notif = notif_rx.recv() => {
                let Some(notif) = notif else {
                    break Some(Err(TurnError::from_reason(TurnFailureReason::ProviderError)));
                };
                match notif {
                    ThreadNotification::TurnStarted { .. } => {}
                    ThreadNotification::ItemStarted { turn_id: tid, item_id, is_commentary } => {
                        if tid.as_deref().is_some_and(|id| id != turn_id) {
                            continue;
                        }
                        if is_commentary {
                            commentary_items.insert(item_id);
                        }
                    }
                    ThreadNotification::ItemCompleted {
                        turn_id: tid,
                        item_id,
                        item_type,
                        is_commentary,
                        text,
                    } => {
                        if tid.as_deref().is_some_and(|id| id != turn_id) {
                            continue;
                        }
                        if item_type.as_deref() == Some("agentMessage") {
                            if is_commentary {
                                if let Some(id) = item_id {
                                    commentary_items.insert(id);
                                }
                            } else if let Some(t) = text
                                && !t.is_empty()
                            {
                                completed_answer_texts.push(t);
                            }
                        }
                    }
                    ThreadNotification::Delta { turn_id: tid, item_id, text } => {
                        if tid.as_deref().is_some_and(|id| id != turn_id) {
                            continue;
                        }
                        if let Some(ref iid) = item_id {
                            if commentary_items.contains(iid) {
                                continue;
                            }
                            let needs_sep = last_answer_item_id
                                .as_deref()
                                .is_some_and(|prev| prev != iid.as_str())
                                && !accumulated.is_empty()
                                && !accumulated.ends_with("\n\n");
                            last_answer_item_id = Some(iid.clone());
                            if needs_sep {
                                let sep_chunk = format!("\n\n{text}");
                                accumulated.push_str(&sep_chunk);
                                if tx.send(Ok(TurnEvent::Delta(sep_chunk))).await.is_err() {
                                    proc.interrupt_turn(&thread_id, &turn_id).await;
                                    break None;
                                }
                                continue;
                            }
                        }
                        accumulated.push_str(&text);
                        if tx.send(Ok(TurnEvent::Delta(text))).await.is_err() {
                            proc.interrupt_turn(&thread_id, &turn_id).await;
                            break None;
                        }
                    }
                    ThreadNotification::TokenUsage { turn_id: tid, usage } => {
                        if tid.as_deref().is_some_and(|id| id != turn_id) {
                            continue;
                        }
                        last_usage = Some(usage);
                    }
                    ThreadNotification::Error { turn_id: tid, will_retry, error } => {
                        if tid.as_deref().is_some_and(|id| id != turn_id) {
                            continue;
                        }
                        if !will_retry {
                            last_error = Some(error);
                        }
                    }
                    ThreadNotification::TurnCompleted { turn_id: tid, status, error, items } => {
                        if tid.as_deref().is_some_and(|id| id != turn_id) {
                            continue;
                        }
                        match status.as_str() {
                            "completed" => {
                                let final_text = if accumulated.is_empty() {
                                    let from_items = extract_completed_items_text(items.as_deref());
                                    if from_items.is_empty() {
                                        completed_answer_texts.join("\n\n")
                                    } else {
                                        from_items
                                    }
                                } else {
                                    accumulated
                                };
                                if final_text.trim().is_empty() && !allow_empty {
                                    break Some(Err(TurnError::from_reason(TurnFailureReason::EmptyAnswer)));
                                }
                                break Some(Ok(TurnEvent::Done {
                                    text: final_text,
                                    model: reported_model,
                                    usage: last_usage,
                                }));
                            }
                            "interrupted" => {
                                break Some(Err(TurnError::from_reason(TurnFailureReason::Stopped)));
                            }
                            _ => {
                                let err_val = error.as_ref().or(last_error.as_ref());
                                break Some(Err(classify_codex_turn_error(err_val)));
                            }
                        }
                    }
                    ThreadNotification::ProcessDied => {
                        break Some(Err(TurnError::from_reason(TurnFailureReason::ProviderError)));
                    }
                }
            }
        }
    };

    proc.thread_listeners.lock().await.remove(&thread_id);
    if let Some(item) = result {
        let _ = tx.send(item).await;
    }
}

fn parse_codex_usage(token_usage: Option<&Value>) -> Option<TurnUsage> {
    let last = token_usage?.get("last")?.as_object()?;
    let input_tokens = last.get("inputTokens").and_then(Value::as_u64)?;
    let cached_input_tokens = last
        .get("cachedInputTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = last.get("outputTokens").and_then(Value::as_u64)?;
    Some(TurnUsage {
        input_tokens,
        cached_input_tokens,
        output_tokens,
    })
}

fn extract_completed_items_text(items: Option<&[Value]>) -> String {
    let Some(items) = items else {
        return String::new();
    };
    let mut parts: Vec<&str> = Vec::new();
    for item in items {
        if item.get("type").and_then(Value::as_str) == Some("agentMessage")
            && item.get("phase").and_then(Value::as_str) != Some("commentary")
            && let Some(text) = item.get("text").and_then(Value::as_str)
            && !text.is_empty()
        {
            parts.push(text);
        }
    }
    parts.join("\n\n")
}

fn classify_codex_turn_error(error: Option<&Value>) -> TurnError {
    let Some(error) = error else {
        return TurnError::from_reason(TurnFailureReason::ProviderError);
    };
    let msg = error.get("message").and_then(Value::as_str).unwrap_or("");
    let info = error.get("codexErrorInfo").filter(|v| !v.is_null());
    classify_provider_error(msg, info)
}

fn map_rpc_error(err: RpcCallError) -> TurnError {
    match err.kind {
        AccountError::NotInstalled => TurnError::from_reason(TurnFailureReason::NotConnected),
        AccountError::TimedOut => TurnError::from_reason(TurnFailureReason::TimedOut),
        _ => {
            if let Some(detail) = err.detail {
                classify_provider_error(&detail, None)
            } else {
                TurnError::from_reason(TurnFailureReason::ProviderError)
            }
        }
    }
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
