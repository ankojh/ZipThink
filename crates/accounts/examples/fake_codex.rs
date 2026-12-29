//! Fake `codex app-server` CLI for tests and Playwright.
//! Reads optional behavior settings from `$CODEX_HOME/fake.json` and persists
//! sign-in state in `$CODEX_HOME/state.json`. Never uses the network or
//! `~/.codex`.

use std::{
    collections::HashMap,
    env, fs,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    process::{self, ExitCode},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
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
    #[serde(default)]
    record_turns: bool,
    #[serde(default)]
    turn: Option<TurnScript>,
    #[serde(default)]
    turns: Vec<TurnScript>,
}

#[derive(Clone, Default, Deserialize)]
struct TurnScript {
    #[serde(default)]
    deltas: Option<Vec<String>>,
    #[serde(default)]
    delay_ms: Option<u64>,
    #[serde(default)]
    hang_until_interrupt: bool,
    #[serde(default)]
    hang_ms: Option<u64>,
    #[serde(default)]
    crash_on_turn: bool,
    #[serde(default)]
    send_server_request: bool,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    usage: Option<Value>,
    #[serde(default)]
    omit_usage: bool,
    #[serde(default)]
    fail_message: Option<String>,
    #[serde(default)]
    fail_code: Option<Value>,
    #[serde(default)]
    empty: bool,
    #[serde(default)]
    rpc_error_on_thread_start: Option<String>,
    #[serde(default)]
    rpc_error_on_turn_start: Option<String>,
    #[serde(default)]
    delay_turn_start_ms: Option<u64>,
    #[serde(default)]
    emit_turn_started_before_reply: bool,
    #[serde(default)]
    items: Option<Vec<ScriptedItem>>,
}

#[derive(Clone, Default, Deserialize)]
struct ScriptedItem {
    id: String,
    #[serde(default)]
    phase: Option<String>,
    #[serde(default)]
    deltas: Vec<String>,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct FakeState {
    logged_in: bool,
    #[serde(default)]
    email: Option<String>,
}

#[derive(Clone)]
struct ThreadInfo {
    model: String,
    base_instructions: String,
    cwd: String,
    ephemeral: bool,
    sandbox: String,
    approval_policy: String,
}

fn codex_home() -> PathBuf {
    env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .expect("CODEX_HOME must be set")
}

fn record_env_and_args(dir: &Path, args: &[String]) {
    let mut keys: Vec<String> = env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    keys.sort();
    let _ = fs::write(
        dir.join("seen_env.json"),
        serde_json::to_vec(&keys).unwrap_or_default(),
    );
    let _ = fs::write(
        dir.join("seen_args.json"),
        serde_json::to_vec(args).unwrap_or_default(),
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

fn append_json_list(path: &Path, item: &Value) {
    let mut list: Vec<Value> = fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    list.push(item.clone());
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

fn default_reply(instructions: &str, input: &str) -> String {
    if instructions.contains("shortest version") {
        let short = format!("short: {}", input.chars().take(12).collect::<String>());
        if short.len() < input.len() {
            short
        } else {
            input.to_owned()
        }
    } else if instructions.contains("briefest complete answer") {
        format!("codex-thought({input})")
    } else {
        format!("codex-expanded({input})")
    }
}

fn main() -> ExitCode {
    let dir = codex_home();
    let _ = fs::create_dir_all(&dir);
    let args: Vec<String> = env::args().skip(1).collect();
    record_env_and_args(&dir, &args);
    if args.first().map(String::as_str) != Some("app-server") {
        eprintln!("expected app-server");
        return ExitCode::from(2);
    }

    let cfg = read_config(&dir);
    if cfg.pid_file {
        let _ = fs::write(dir.join("app_server.pid"), std::process::id().to_string());
    }

    let out = Arc::new(Mutex::new(io::stdout()));
    let active_login: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let threads: Arc<Mutex<HashMap<String, ThreadInfo>>> = Arc::new(Mutex::new(HashMap::new()));
    let active_turns: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let mut seq = 0u64;
    let mut turn_idx = 0usize;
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
            append_json_list(&dir.join("seen_replies.json"), &msg);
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
            send(
                &out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "item/commandExecution/requestApproval",
                    "params": { "reason": "approval probe" }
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
            "thread/start" => {
                let script = cfg
                    .turns
                    .get(turn_idx)
                    .cloned()
                    .or_else(|| cfg.turn.clone())
                    .unwrap_or_default();
                if let Some(err) = script.rpc_error_on_thread_start {
                    send(
                        &out,
                        &json!({ "id": id, "error": { "code": -32000, "message": err } }),
                    );
                    continue;
                }
                let state = read_state(&dir, &cfg);
                if !state.logged_in && script.fail_message.is_none() {
                    send(
                        &out,
                        &json!({
                            "id": id,
                            "error": { "code": -32000, "message": "unauthorized: sign in required" }
                        }),
                    );
                    continue;
                }
                seq += 1;
                let thread_id = format!("thr_{seq}");
                let params = msg.get("params").cloned().unwrap_or_default();
                let model = params
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("gpt-6.3-astra")
                    .to_owned();
                let base_instructions = params
                    .get("baseInstructions")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let cwd = params
                    .get("cwd")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let ephemeral = params
                    .get("ephemeral")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let sandbox = params
                    .get("sandbox")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let approval_policy = params
                    .get("approvalPolicy")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let reported_model = script.model.clone().unwrap_or_else(|| model.clone());
                threads.lock().unwrap().insert(
                    thread_id.clone(),
                    ThreadInfo {
                        model,
                        base_instructions,
                        cwd,
                        ephemeral,
                        sandbox,
                        approval_policy,
                    },
                );
                send(
                    &out,
                    &json!({
                        "id": id,
                        "result": {
                            "thread": { "id": thread_id },
                            "model": reported_model,
                        }
                    }),
                );
            }
            "turn/start" => {
                let script = cfg
                    .turns
                    .get(turn_idx)
                    .cloned()
                    .or_else(|| cfg.turn.clone())
                    .unwrap_or_default();
                turn_idx += 1;

                if let Some(err) = script.rpc_error_on_turn_start {
                    send(
                        &out,
                        &json!({ "id": id, "error": { "code": -32000, "message": err } }),
                    );
                    continue;
                }
                let params = msg.get("params").cloned().unwrap_or_default();
                let thread_id = params
                    .get("threadId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let input_text = params
                    .get("input")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(|item| item.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let info = threads.lock().unwrap().get(&thread_id).cloned();

                if cfg.record_turns
                    && let Some(ref inf) = info
                {
                    append_json_list(
                        &dir.join("turn_calls.json"),
                        &json!({
                            "thread_id": thread_id,
                            "model": inf.model,
                            "cwd": inf.cwd,
                            "ephemeral": inf.ephemeral,
                            "sandbox": inf.sandbox,
                            "approval_policy": inf.approval_policy,
                            "base_instructions": inf.base_instructions,
                            "input": input_text,
                        }),
                    );
                }

                seq += 1;
                let turn_id = format!("turn_{seq}");
                let interrupted = Arc::new(AtomicBool::new(false));
                let key = format!("{thread_id}:{turn_id}");
                active_turns
                    .lock()
                    .unwrap()
                    .insert(key.clone(), interrupted.clone());

                if script.emit_turn_started_before_reply {
                    let out_ts = out.clone();
                    let tid = thread_id.clone();
                    let trn = turn_id.clone();
                    let delay = script.delay_turn_start_ms.unwrap_or(0);
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(delay.min(120)));
                        send(
                            &out_ts,
                            &json!({
                                "method": "turn/started",
                                "params": {
                                    "threadId": tid,
                                    "turn": {
                                        "id": trn,
                                        "items": [],
                                        "status": "inProgress"
                                    }
                                }
                            }),
                        );
                    });
                }

                let start_delay = script.delay_turn_start_ms;
                let send_reply = |out_r: &Arc<Mutex<io::Stdout>>, id_r: &Value, turn_r: &str| {
                    send(
                        out_r,
                        &json!({
                            "id": id_r,
                            "result": {
                                "turn": {
                                    "id": turn_r,
                                    "items": [],
                                    "status": "inProgress"
                                }
                            }
                        }),
                    );
                };
                if let Some(delay) = start_delay {
                    let out_r = out.clone();
                    let id_r = id.clone();
                    let turn_r = turn_id.clone();
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(delay));
                        send_reply(&out_r, &id_r, &turn_r);
                    });
                } else {
                    send_reply(&out, &id, &turn_id);
                }

                let out_bg = out.clone();
                let turns_bg = active_turns.clone();
                let instructions = info.map(|i| i.base_instructions).unwrap_or_default();
                let req_id_for_probe = seq + 100;
                thread::spawn(move || {
                    if script.send_server_request {
                        send(
                            &out_bg,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req_id_for_probe,
                                "method": "item/commandExecution/requestApproval",
                                "params": { "reason": "turn approval probe" }
                            }),
                        );
                    }

                    if script.crash_on_turn {
                        if let Some(first) = script.deltas.as_ref().and_then(|d| d.first()) {
                            send(
                                &out_bg,
                                &json!({
                                    "method": "item/agentMessage/delta",
                                    "params": {
                                        "threadId": thread_id,
                                        "turnId": turn_id,
                                        "itemId": "item_1",
                                        "delta": first
                                    }
                                }),
                            );
                        }
                        thread::sleep(Duration::from_millis(30));
                        process::exit(1);
                    }

                    if script.hang_until_interrupt {
                        send(
                            &out_bg,
                            &json!({
                                "method": "item/agentMessage/delta",
                                "params": {
                                    "threadId": thread_id,
                                    "turnId": turn_id,
                                    "itemId": "item_1",
                                    "delta": "working..."
                                }
                            }),
                        );
                        while !interrupted.load(Ordering::Acquire) {
                            thread::sleep(Duration::from_millis(20));
                        }
                        send(
                            &out_bg,
                            &json!({
                                "method": "turn/completed",
                                "params": {
                                    "threadId": thread_id,
                                    "turn": {
                                        "id": turn_id,
                                        "items": [],
                                        "status": "interrupted"
                                    }
                                }
                            }),
                        );
                        turns_bg.lock().unwrap().remove(&key);
                        return;
                    }

                    if let Some(hang) = script.hang_ms {
                        let mut waited = 0u64;
                        while waited < hang && !interrupted.load(Ordering::Acquire) {
                            let step = 20.min(hang - waited);
                            thread::sleep(Duration::from_millis(step));
                            waited += step;
                        }
                        if interrupted.load(Ordering::Acquire) {
                            send(
                                &out_bg,
                                &json!({
                                    "method": "turn/completed",
                                    "params": {
                                        "threadId": thread_id,
                                        "turn": {
                                            "id": turn_id,
                                            "items": [],
                                            "status": "interrupted"
                                        }
                                    }
                                }),
                            );
                            turns_bg.lock().unwrap().remove(&key);
                            return;
                        }
                    }

                    if script.fail_message.is_some() || script.fail_code.is_some() {
                        let err_obj = json!({
                            "message": script.fail_message.unwrap_or_default(),
                            "codexErrorInfo": script.fail_code,
                        });
                        send(
                            &out_bg,
                            &json!({
                                "method": "error",
                                "params": {
                                    "threadId": thread_id,
                                    "turnId": turn_id,
                                    "willRetry": false,
                                    "error": err_obj,
                                }
                            }),
                        );
                        send(
                            &out_bg,
                            &json!({
                                "method": "turn/completed",
                                "params": {
                                    "threadId": thread_id,
                                    "turn": {
                                        "id": turn_id,
                                        "items": [],
                                        "status": "failed",
                                        "error": err_obj,
                                    }
                                }
                            }),
                        );
                        turns_bg.lock().unwrap().remove(&key);
                        return;
                    }

                    if let Some(delay) = start_delay {
                        thread::sleep(Duration::from_millis(delay + 20));
                    }

                    if let Some(items) = script.items {
                        for item in items {
                            let mut start_item = json!({
                                "type": "agentMessage",
                                "id": item.id,
                                "text": "",
                            });
                            if let Some(ref phase) = item.phase {
                                start_item["phase"] = json!(phase);
                            }
                            send(
                                &out_bg,
                                &json!({
                                    "method": "item/started",
                                    "params": {
                                        "threadId": thread_id,
                                        "turnId": turn_id,
                                        "startedAtMs": 0,
                                        "item": start_item,
                                    }
                                }),
                            );
                            let mut joined = String::new();
                            for delta in &item.deltas {
                                joined.push_str(delta);
                                send(
                                    &out_bg,
                                    &json!({
                                        "method": "item/agentMessage/delta",
                                        "params": {
                                            "threadId": thread_id,
                                            "turnId": turn_id,
                                            "itemId": item.id,
                                            "delta": delta,
                                        }
                                    }),
                                );
                            }
                            let mut done_item = json!({
                                "type": "agentMessage",
                                "id": item.id,
                                "text": item.text.unwrap_or(joined),
                            });
                            if let Some(ref phase) = item.phase {
                                done_item["phase"] = json!(phase);
                            }
                            send(
                                &out_bg,
                                &json!({
                                    "method": "item/completed",
                                    "params": {
                                        "threadId": thread_id,
                                        "turnId": turn_id,
                                        "completedAtMs": 0,
                                        "item": done_item,
                                    }
                                }),
                            );
                        }
                        send(
                            &out_bg,
                            &json!({
                                "method": "turn/completed",
                                "params": {
                                    "threadId": thread_id,
                                    "turn": {
                                        "id": turn_id,
                                        "items": [],
                                        "status": "completed"
                                    }
                                }
                            }),
                        );
                        turns_bg.lock().unwrap().remove(&key);
                        return;
                    }

                    let deltas = if script.empty {
                        Vec::new()
                    } else if let Some(d) = script.deltas {
                        d
                    } else {
                        let reply = default_reply(&instructions, &input_text);
                        let mid = reply.len() / 2;
                        if mid > 0 && reply.is_char_boundary(mid) {
                            vec![reply[..mid].to_owned(), reply[mid..].to_owned()]
                        } else {
                            vec![reply]
                        }
                    };

                    for delta in deltas {
                        if let Some(delay) = script.delay_ms {
                            thread::sleep(Duration::from_millis(delay));
                        }
                        if interrupted.load(Ordering::Acquire) {
                            send(
                                &out_bg,
                                &json!({
                                    "method": "turn/completed",
                                    "params": {
                                        "threadId": thread_id,
                                        "turn": {
                                            "id": turn_id,
                                            "items": [],
                                            "status": "interrupted"
                                        }
                                    }
                                }),
                            );
                            turns_bg.lock().unwrap().remove(&key);
                            return;
                        }
                        send(
                            &out_bg,
                            &json!({
                                "method": "item/agentMessage/delta",
                                "params": {
                                    "threadId": thread_id,
                                    "turnId": turn_id,
                                    "itemId": "item_1",
                                    "delta": delta
                                }
                            }),
                        );
                    }

                    if !script.omit_usage {
                        let usage = script.usage.unwrap_or_else(|| {
                            json!({
                                "inputTokens": 120,
                                "cachedInputTokens": 30,
                                "outputTokens": 18,
                                "reasoningOutputTokens": 4,
                                "totalTokens": 138
                            })
                        });
                        send(
                            &out_bg,
                            &json!({
                                "method": "thread/tokenUsage/updated",
                                "params": {
                                    "threadId": thread_id,
                                    "turnId": turn_id,
                                    "tokenUsage": {
                                        "last": usage,
                                        "total": usage
                                    }
                                }
                            }),
                        );
                    }

                    send(
                        &out_bg,
                        &json!({
                            "method": "turn/completed",
                            "params": {
                                "threadId": thread_id,
                                "turn": {
                                    "id": turn_id,
                                    "items": [],
                                    "status": "completed"
                                }
                            }
                        }),
                    );
                    turns_bg.lock().unwrap().remove(&key);
                });
            }
            "turn/interrupt" => {
                let params = msg.get("params").cloned().unwrap_or_default();
                let thread_id = params.get("threadId").and_then(Value::as_str).unwrap_or("");
                let turn_id = params.get("turnId").and_then(Value::as_str).unwrap_or("");
                let key = format!("{thread_id}:{turn_id}");
                if let Some(flag) = active_turns.lock().unwrap().get(&key) {
                    flag.store(true, Ordering::Release);
                }
                append_json_list(
                    &dir.join("interrupted_turns.json"),
                    &json!({ "threadId": thread_id, "turnId": turn_id }),
                );
                send(&out, &json!({ "id": id, "result": {} }));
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
