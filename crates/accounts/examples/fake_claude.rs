//! Fake `claude` CLI for tests and Playwright.
//! Reads optional behavior settings from `$CLAUDE_CONFIG_DIR/fake.json` and
//! persists sign-in state in `$CLAUDE_CONFIG_DIR/state.json`. Never uses the
//! network or `~/.claude`.

use std::{
    env, fs,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};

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

fn main() -> ExitCode {
    let dir = config_dir();
    let _ = fs::create_dir_all(&dir);
    let args: Vec<String> = env::args().skip(1).collect();
    record_env_and_args(&dir, &args);
    let cfg = read_config(&dir);

    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["auth", "status", "--json"] => {
            let state = read_state(&dir, &cfg);
            let body = if state.logged_in {
                serde_json::json!({
                    "loggedIn": true,
                    "authMethod": "console",
                    "email": state.email.unwrap_or_else(|| "claude-user@example.test".to_owned()),
                })
            } else {
                serde_json::json!({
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
