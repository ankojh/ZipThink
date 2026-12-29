//! Fake `claude` CLI for tests and Playwright.
//! Reads optional behavior settings from `$CLAUDE_CONFIG_DIR/fake.json` and
//! persists sign-in state in `$CLAUDE_CONFIG_DIR/state.json`. Never uses the
//! network or `~/.claude`.

use std::{
    env, fs,
    io::{self, BufRead, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::ExitCode,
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
    login_url: Option<String>,
    #[serde(default)]
    expected_code: Option<String>,
    #[serde(default)]
    auto_complete_ms: Option<u64>,
    #[serde(default)]
    hang_after_code_ms: Option<u64>,
    #[serde(default)]
    pid_file: bool,
    #[serde(default)]
    spawn_sleeper: bool,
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
    result_text: Option<String>,
    #[serde(default)]
    delay_ms: Option<u64>,
    #[serde(default)]
    hang_ms: Option<u64>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    omit_model: bool,
    #[serde(default)]
    usage: Option<Value>,
    #[serde(default)]
    omit_usage: bool,
    #[serde(default)]
    error_text: Option<String>,
    #[serde(default)]
    stderr_error: Option<String>,
    #[serde(default)]
    exit_code: Option<u8>,
    #[serde(default)]
    empty: bool,
    #[serde(default)]
    emit_unknown: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct FakeState {
    logged_in: bool,
    #[serde(default)]
    email: Option<String>,
}

fn config_dir() -> PathBuf {
    env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .expect("CLAUDE_CONFIG_DIR must be set")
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
                .unwrap_or_else(|| "claude-user@example.test".to_owned()),
        ),
    }
}

fn write_state(dir: &Path, state: &FakeState) {
    let _ = fs::write(
        dir.join("state.json"),
        serde_json::to_vec(state).unwrap_or_default(),
    );
}

fn next_turn_index(dir: &Path) -> usize {
    let path = dir.join("turn_count.txt");
    let current: usize = fs::read_to_string(&path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let _ = fs::write(path, (current + 1).to_string());
    current
}

fn arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].as_str())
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
        format!("claude-thought({input})")
    } else {
        format!("claude-expanded({input})")
    }
}

fn run_print(dir: &Path, cfg: &FakeConfig, args: &[String]) -> ExitCode {
    let model_arg = arg_value(args, "--model").unwrap_or("haiku");
    let prompt_path = arg_value(args, "--system-prompt-file").map(PathBuf::from);
    let (instructions, prompt_mode) = match prompt_path.as_ref() {
        Some(path) => {
            let mode = fs::metadata(path)
                .ok()
                .map(|m| m.permissions().mode() & 0o777);
            let text = fs::read_to_string(path).unwrap_or_default();
            (text, mode)
        }
        None => (String::new(), None),
    };

    let mut input = String::new();
    let _ = io::stdin().read_to_string(&mut input);

    let turn_idx = next_turn_index(dir);
    let script = cfg
        .turns
        .get(turn_idx)
        .cloned()
        .or_else(|| cfg.turn.clone())
        .unwrap_or_default();

    if cfg.pid_file {
        let _ = fs::write(dir.join("turn.pid"), std::process::id().to_string());
    }
    if cfg.spawn_sleeper
        && script.hang_ms.is_some()
        && let Ok(child) = std::process::Command::new("sleep")
            .arg("60")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
    {
        let _ = fs::write(dir.join("sleeper.pid"), child.id().to_string());
    }

    if cfg.record_turns {
        let path = dir.join("turn_calls.json");
        let mut list: Vec<Value> = fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        list.push(json!({
            "index": turn_idx,
            "model": model_arg,
            "prompt_file": prompt_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "prompt_mode": prompt_mode,
            "instructions": instructions,
            "input": input,
            "args": args,
        }));
        let _ = fs::write(path, serde_json::to_vec(&list).unwrap_or_default());
    }

    let state = read_state(dir, cfg);
    let mut stdout = io::stdout();

    if script.emit_unknown {
        let _ = writeln!(stdout, "{}", json!({"type": "system", "subtype": "init"}));
        let _ = writeln!(
            stdout,
            "{}",
            json!({"type": "assistant", "message": {"id": "msg_fake"}})
        );
        let _ = stdout.flush();
    }

    if let Some(delay) = script.hang_ms {
        thread::sleep(Duration::from_millis(delay));
    }

    if let Some(stderr_err) = script.stderr_error {
        eprintln!("{stderr_err}");
        return ExitCode::from(script.exit_code.unwrap_or(1));
    }

    if !state.logged_in && script.error_text.is_none() {
        let _ = writeln!(
            stdout,
            "{}",
            json!({
                "type": "result",
                "is_error": true,
                "result": "Not logged in · Please run /login"
            })
        );
        let _ = stdout.flush();
        return ExitCode::from(script.exit_code.unwrap_or(0));
    }

    if let Some(err_text) = script.error_text {
        let _ = writeln!(
            stdout,
            "{}",
            json!({
                "type": "result",
                "is_error": true,
                "result": err_text,
            })
        );
        let _ = stdout.flush();
        return ExitCode::from(script.exit_code.unwrap_or(0));
    }

    let (deltas, full_text) = if script.empty {
        (Vec::new(), String::new())
    } else if let Some(d) = script.deltas {
        let joined = d.join("");
        (d, script.result_text.unwrap_or(joined))
    } else if let Some(r) = script.result_text {
        (vec![r.clone()], r)
    } else {
        let reply = default_reply(&instructions, &input);
        let mid = reply.len() / 2;
        if mid > 0 && reply.is_char_boundary(mid) {
            (
                vec![reply[..mid].to_owned(), reply[mid..].to_owned()],
                reply,
            )
        } else {
            (vec![reply.clone()], reply)
        }
    };

    for delta in deltas {
        if let Some(delay) = script.delay_ms {
            thread::sleep(Duration::from_millis(delay));
        }
        let line = json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_delta",
                "delta": {
                    "type": "text_delta",
                    "text": delta,
                }
            }
        });
        let _ = writeln!(stdout, "{line}");
        let _ = stdout.flush();
    }

    let mut result = json!({
        "type": "result",
        "is_error": false,
        "result": full_text,
        "total_cost_usd": 123.45,
    });
    if !script.omit_usage {
        result["usage"] = script.usage.unwrap_or_else(|| {
            json!({
                "input_tokens": 10,
                "cache_read_input_tokens": 4,
                "cache_creation_input_tokens": 2,
                "output_tokens": 7,
            })
        });
    }
    if !script.omit_model {
        let model_name = script
            .model
            .unwrap_or_else(|| format!("claude-{model_arg}-real"));
        result["modelUsage"] = json!({
            model_name: {
                "inputTokens": 10,
                "outputTokens": 7,
            }
        });
    }
    let _ = writeln!(stdout, "{result}");
    let _ = stdout.flush();
    ExitCode::from(script.exit_code.unwrap_or(0))
}

fn main() -> ExitCode {
    let dir = config_dir();
    let _ = fs::create_dir_all(&dir);
    let args: Vec<String> = env::args().skip(1).collect();
    record_env_and_args(&dir, &args);
    let cfg = read_config(&dir);

    if args.first().map(String::as_str) == Some("-p") {
        return run_print(&dir, &cfg, &args);
    }

    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["auth", "status", "--json"] => {
            let state = read_state(&dir, &cfg);
            let body = if state.logged_in {
                json!({
                    "loggedIn": true,
                    "authMethod": "console",
                    "email": state.email.unwrap_or_else(|| "claude-user@example.test".to_owned()),
                })
            } else {
                json!({
                    "loggedIn": false,
                    "authMethod": "none",
                    "consoleProfileSignInOffered": true,
                })
            };
            println!("{body}");
            if state.logged_in {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        ["auth", "login", "--console"] => {
            if cfg.pid_file {
                let _ = fs::write(dir.join("login.pid"), std::process::id().to_string());
            }
            if cfg.spawn_sleeper
                && let Ok(child) = std::process::Command::new("sleep").arg("60").spawn()
            {
                let _ = fs::write(dir.join("sleeper.pid"), child.id().to_string());
            }
            let url = cfg.login_url.clone().unwrap_or_else(|| {
                "https://platform.claude.com/oauth/authorize?client_id=fake".to_owned()
            });
            let mut stdout = io::stdout();
            let _ = writeln!(stdout, "Opening browser to sign in…");
            let _ = writeln!(stdout, "If the browser didn't open, visit:");
            let _ = writeln!(stdout, "{url}");
            let _ = write!(stdout, "Paste code here if prompted > ");
            let _ = stdout.flush();

            if let Some(delay) = cfg.auto_complete_ms {
                thread::sleep(Duration::from_millis(delay));
                write_state(
                    &dir,
                    &FakeState {
                        logged_in: true,
                        email: Some(
                            cfg.email
                                .clone()
                                .unwrap_or_else(|| "claude-user@example.test".to_owned()),
                        ),
                    },
                );
                return ExitCode::SUCCESS;
            }

            let expected = cfg
                .expected_code
                .clone()
                .unwrap_or_else(|| "GOOD-CODE".to_owned());
            let mut line = String::new();
            let stdin = io::stdin();
            let read = stdin.lock().read_line(&mut line);
            if read.is_err() || read.unwrap_or(0) == 0 {
                return ExitCode::from(1);
            }
            if let Some(delay) = cfg.hang_after_code_ms {
                thread::sleep(Duration::from_millis(delay));
            }
            if line.trim() == expected {
                write_state(
                    &dir,
                    &FakeState {
                        logged_in: true,
                        email: Some(
                            cfg.email
                                .clone()
                                .unwrap_or_else(|| "claude-user@example.test".to_owned()),
                        ),
                    },
                );
                ExitCode::SUCCESS
            } else {
                let _ = writeln!(
                    stdout,
                    "Couldn't log in: That code wasn't accepted. Please try again."
                );
                let _ = stdout.flush();
                ExitCode::from(1)
            }
        }
        ["auth", "logout"] => {
            write_state(
                &dir,
                &FakeState {
                    logged_in: false,
                    email: None,
                },
            );
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("unexpected arguments");
            ExitCode::from(2)
        }
    }
}
