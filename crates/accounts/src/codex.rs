//! Codex app-server adapter (`codex app-server`, JSON lines over stdio).
//!
//! Keeps one long-lived `codex app-server` child started on first use and
//! restarts it automatically if it exits. Accepts login URLs only on
//! `https://auth.openai.com`.

use std::{
    collections::HashMap,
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
    sync::{Mutex, oneshot},
    task::JoinHandle,
};

use crate::{
    AccountError, AccountState, AccountStatus, LoginMethod, LoginStart, ModelInfo, OwnedChild,
    ProviderId, build_command, resolve_binary, validate_login_url,
};

/// Only allowed host for Codex ChatGPT and device-code sign-in URLs.
pub const CODEX_HOST: &str = "auth.openai.com";

const CONFIG_ENV_KEY: &str = "CODEX_HOME";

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

type PendingMap = HashMap<u64, oneshot::Sender<Result<Value, AccountError>>>;

struct CodexProcess {
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<PendingMap>>,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    child: Arc<Mutex<OwnedChild>>,
    reader: JoinHandle<()>,
    stderr: JoinHandle<()>,
}

impl CodexProcess {
    async fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, AccountError> {
        if !self.alive.load(Ordering::Acquire) {
            return Err(AccountError::ProcessFailed);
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
        .map_err(|_| AccountError::ProcessFailed)?;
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
            return Err(AccountError::ProcessFailed);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(AccountError::ProcessFailed),
            Err(_) => {
                let mut pending = self.pending.lock().await;
                pending.remove(&id);
                Err(AccountError::TimedOut)
            }
        }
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

    async fn stop(&self) {
        self.alive.store(false, Ordering::Release);
        self.reader.abort();
        self.stderr.abort();
        {
            let mut pending = self.pending.lock().await;
            for (_, tx) in pending.drain() {
                let _ = tx.send(Err(AccountError::ProcessFailed));
            }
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
    process: Arc<Mutex<Option<Arc<CodexProcess>>>>,
    login: Arc<Mutex<LoginState>>,
}

impl CodexManager {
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
        command.arg("app-server");
        let mut child = command.spawn().map_err(map_spawn_error)?;
        let stdin = Arc::new(Mutex::new(
            child.stdin.take().ok_or(AccountError::ProcessFailed)?,
        ));
        let stdout = child.stdout.take().ok_or(AccountError::ProcessFailed)?;
        let stderr_stream = child.stderr.take();

        let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let login = self.login.clone();
        let reader_pending = pending.clone();
        let reader_alive = alive.clone();
        let reader_stdin = stdin.clone();
        let reader = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    if let Some(method) = value.get("method").and_then(Value::as_str) {
                        if let Some(id) = value.get("id").filter(|v| !v.is_null()).cloned() {
                            // Server-initiated request: refuse without touching pending calls.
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
                        } else if method == "account/login/completed"
                            && let Some(params) = value.get("params")
                            && let Ok(done) =
                                serde_json::from_value::<LoginCompletedParams>(params.clone())
                        {
                            let mut state = login.lock().await;
                            let matches = state.active.as_ref().is_some_and(|a| {
                                done.login_id.as_deref().is_none_or(|id| id == a.login_id)
                            });
                            if matches {
                                state.active.take();
                                state.last_error = if done.success {
                                    None
                                } else {
                                    Some(AccountError::ProcessFailed)
                                };
                            }
                        }
                    } else if let Some(id) = value.get("id").and_then(Value::as_u64) {
                        let sender = {
                            let mut map = reader_pending.lock().await;
                            map.remove(&id)
                        };
                        if let Some(tx) = sender {
                            if value.get("error").is_some() {
                                let _ = tx.send(Err(AccountError::ProcessFailed));
                            } else {
                                let result = value.get("result").cloned().unwrap_or(Value::Null);
                                let _ = tx.send(Ok(result));
                            }
                        }
                    }
                }
            }
            reader_alive.store(false, Ordering::Release);
            let mut map = reader_pending.lock().await;
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(AccountError::ProcessFailed));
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
            next_id: AtomicU64::new(1),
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
