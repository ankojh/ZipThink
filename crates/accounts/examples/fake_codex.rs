//! Fake `codex app-server` CLI for tests and Playwright.
//! Reads optional behavior settings from `$CODEX_HOME/fake.json` and persists
//! sign-in state in `$CODEX_HOME/state.json`. Never uses the network or
//! `~/.codex`.

use std::{
    env, fs,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Default, Deserialize)]
struct FakeConfig {
    #[serde(default)]
    logged_in: Option<bool>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    auth_url: Option<String>,
    #[serde(default)]
    verification_url: Option<String>,
    #[serde(default)]
    user_code: Option<String>,
    #[serde(default)]
    auto_complete_ms: Option<u64>,
    #[serde(default)]
    crash_once_on: Option<String>,
    #[serde(default)]
    send_server_request_on: Option<String>,
    #[serde(default)]
    pid_file: bool,
    #[serde(default)]
    models: Option<Vec<Value>>,
}

#[derive(Default, Serialize, Deserialize)]
struct FakeState {
    logged_in: bool,
    #[serde(default)]
    email: Option<String>,
}

fn codex_home() -> PathBuf {
    env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .expect("CODEX_HOME must be set")
}

fn record_env(dir: &Path) {
    let mut keys: Vec<String> = env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    keys.sort();
    let _ = fs::write(
        dir.join("seen_env.json"),
        serde_json::to_vec(&keys).unwrap_or_default(),
    );
}

fn read_config(dir: &Path) -> FakeConfig {
    fs::read(dir.join("fake.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn read_state(dir: &Path, cfg: &FakeConfig) -> FakeState {
    if let Ok(bytes) = fs::read(dir.join("state.json"))
        && let Ok(state) = serde_json::from_slice::<FakeState>(&bytes)
    {
        return state;
    }
    FakeState {
        logged_in: cfg.logged_in.unwrap_or(false),
        email: Some(
            cfg.email
                .clone()
                .unwrap_or_else(|| "codex-user@example.test".to_owned()),
        ),
    }
}

fn write_state(dir: &Path, state: &FakeState) {
    let _ = fs::write(
        dir.join("state.json"),
        serde_json::to_vec(state).unwrap_or_default(),
    );
}

fn append_reply(dir: &Path, msg: &Value) {
    let path = dir.join("seen_replies.json");
    let mut list: Vec<Value> = fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    list.push(msg.clone());
    let _ = fs::write(path, serde_json::to_vec(&list).unwrap_or_default());
}

fn send(out: &Arc<Mutex<io::Stdout>>, value: &Value) {
    if let Ok(mut guard) = out.lock() {
        let _ = writeln!(guard, "{value}");
        let _ = guard.flush();
    }
}

fn default_models() -> Vec<Value> {
    vec![
        json!({
            "id": "gpt-6.3-astra",
            "model": "gpt-6.3-astra",
            "displayName": "GPT-6.3-Astra",
            "description": "Smart default",
            "hidden": false,
            "isDefault": true,
            "defaultReasoningEffort": "medium",
            "supportedReasoningEfforts": []
        }),
        json!({
            "id": "gpt-6-luna",
            "model": "gpt-6-luna",
            "displayName": "GPT-6-Luna",
            "description": "Fast model",
            "hidden": false,
            "isDefault": false,
            "defaultReasoningEffort": "low",
            "supportedReasoningEfforts": []
        }),
        json!({
            "id": "internal-hidden",
            "model": "internal-hidden",
            "displayName": "Hidden",
            "description": "Hidden model",
            "hidden": true,
            "isDefault": false,
            "defaultReasoningEffort": "low",
            "supportedReasoningEfforts": []
        }),
    ]
}

fn main() -> ExitCode {
    let dir = codex_home();
    let _ = fs::create_dir_all(&dir);
    record_env(&dir);
    let args: Vec<String> = env::args().skip(1).collect();
    if args != ["app-server"] {
        eprintln!("expected app-server");
        return ExitCode::from(2);
    }

    let cfg = read_config(&dir);
    if cfg.pid_file {
        let _ = fs::write(dir.join("app_server.pid"), std::process::id().to_string());
    }

    let out = Arc::new(Mutex::new(io::stdout()));
    let active_login: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let mut seq = 0u64;
    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let method_opt = msg.get("method").and_then(Value::as_str);
        let id = msg.get("id").cloned();

        // Client reply to a server-initiated request (has id, no method).
        if method_opt.is_none() && id.is_some() {
            append_reply(&dir, &msg);
            continue;
        }

        let method = method_opt.unwrap_or("");

        if let Some(crash_method) = cfg.crash_once_on.as_deref()
            && crash_method == method
            && !dir.join("crashed_once").exists()
        {
            let _ = fs::write(dir.join("crashed_once"), b"1");
            return ExitCode::from(1);
        }

        let Some(id) = id else {
            continue;
        };

        if let Some(req_method) = cfg.send_server_request_on.as_deref()
            && req_method == method
        {
            // Deliberately reuse the exact pending call `id` to verify the client
            // checks `method` before `id` and never mistakes this request for a reply.
            send(
                &out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "item/commandExecution/requestApproval",
                    "params": {
                        "reason": "approval probe"
                    }
                }),
            );
        }

        match method {
            "initialize" => {
                send(
                    &out,
                    &json!({
                        "id": id,
                        "result": {
                            "userAgent": "fake-codex/0.180.0",
                            "codexHome": dir.to_string_lossy(),
                            "platformFamily": "unix",
                            "platformOs": "linux"
                        }
                    }),
                );
            }
            "account/read" => {
                let state = read_state(&dir, &cfg);
                let account = if state.logged_in {
                    json!({
                        "type": "chatgpt",
                        "email": state.email.unwrap_or_else(|| "codex-user@example.test".to_owned()),
                        "planType": "plus"
                    })
                } else {
                    Value::Null
                };
                send(
                    &out,
                    &json!({
                        "id": id,
                        "result": {
                            "account": account,
                            "requiresOpenaiAuth": true
                        }
                    }),
                );
            }
            "account/login/start" => {
                seq += 1;
                let login_id = format!("codex-login-{seq}");
                let login_type = msg
                    .get("params")
                    .and_then(|p| p.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("chatgpt");
                {
                    let mut active = active_login.lock().unwrap();
                    *active = Some(login_id.clone());
                }
                if login_type == "chatgptDeviceCode" {
                    let url = cfg
                        .verification_url
                        .clone()
                        .unwrap_or_else(|| "https://auth.openai.com/codex/device".to_owned());
                    let user_code = cfg
                        .user_code
                        .clone()
                        .unwrap_or_else(|| "ABCD-1234".to_owned());
                    send(
                        &out,
                        &json!({
                            "id": id,
                            "result": {
                                "type": "chatgptDeviceCode",
                                "loginId": login_id,
                                "verificationUrl": url,
                                "userCode": user_code
                            }
                        }),
                    );
                } else {
                    let url = cfg.auth_url.clone().unwrap_or_else(|| {
                        "https://auth.openai.com/oauth/authorize?client_id=fake".to_owned()
                    });
                    send(
                        &out,
                        &json!({
                            "id": id,
                            "result": {
                                "type": "chatgpt",
                                "loginId": login_id,
                                "authUrl": url
                            }
                        }),
                    );
                }

                if let Some(delay) = cfg.auto_complete_ms {
                    let out_bg = out.clone();
                    let active_bg = active_login.clone();
                    let dir_bg = dir.clone();
                    let email = cfg
                        .email
                        .clone()
                        .unwrap_or_else(|| "codex-user@example.test".to_owned());
                    let expected_id = login_id.clone();
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(delay));
                        let mut active = active_bg.lock().unwrap();
                        if active.as_deref() == Some(expected_id.as_str()) {
                            active.take();
                            write_state(
                                &dir_bg,
                                &FakeState {
                                    logged_in: true,
                                    email: Some(email),
                                },
                            );
                            send(
                                &out_bg,
                                &json!({
                                    "method": "account/login/completed",
                                    "params": {
                                        "loginId": expected_id,
                                        "success": true,
                                        "error": null
                                    }
                                }),
                            );
                        }
                    });
                }
            }
            "account/login/cancel" => {
                let req_id = msg
                    .get("params")
                    .and_then(|p| p.get("loginId"))
                    .and_then(Value::as_str);
                let mut active = active_login.lock().unwrap();
                let found = req_id.is_some() && active.as_deref() == req_id;
                if found {
                    active.take();
                }
                send(
                    &out,
                    &json!({
                        "id": id,
                        "result": {
                            "status": if found { "canceled" } else { "notFound" }
                        }
                    }),
                );
                if found && let Some(cancelled) = req_id {
                    send(
                        &out,
                        &json!({
                            "method": "account/login/completed",
                            "params": {
                                "loginId": cancelled,
                                "success": false,
                                "error": "canceled"
                            }
                        }),
                    );
                }
            }
            "account/logout" => {
                write_state(
                    &dir,
                    &FakeState {
                        logged_in: false,
                        email: None,
                    },
                );
                send(&out, &json!({ "id": id, "result": {} }));
            }
            "model/list" => {
                let models = cfg.models.clone().unwrap_or_else(default_models);
                send(&out, &json!({ "id": id, "result": { "data": models } }));
            }
            _ => {
                send(
                    &out,
                    &json!({
                        "id": id,
                        "error": { "code": -32601, "message": "method not found" }
                    }),
                );
            }
        }
    }
    ExitCode::SUCCESS
}
