//! Integration tests for streaming turns in `zipthink-accounts`.
//! Never touches `~/.claude` or `~/.codex` and never logs secrets or prompts.

use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tempfile::TempDir;
use zipthink_accounts::{
    Accounts, AccountsConfig, CLAUDE_BIN_ENV, CODEX_BIN_ENV, ProviderId, TurnEvent,
    TurnFailureReason, TurnRequest, TurnStream, TurnUsage, sanitize_provider_message,
};

fn fake_bin(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    let profile_dir = exe
        .parent()
        .and_then(Path::parent)
        .expect("profile directory");
    let candidate = profile_dir.join("examples").join(name);
    if candidate.is_file() {
        return candidate;
    }
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let fallback = workspace.join("target/debug/examples").join(name);
    assert!(
        fallback.is_file(),
        "missing fake binary `{name}`; run `cargo build --locked -p zipthink-accounts --examples`"
    );
    fallback
}

fn write_fake_cfg(dir: &Path, value: Value) {
    fs::create_dir_all(dir).expect("create fake config dir");
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    fs::write(
        dir.join("fake.json"),
        serde_json::to_vec(&value).expect("serialize fake.json"),
    )
    .expect("write fake.json");
}

fn read_json(path: &Path) -> Value {
    let bytes = fs::read(path).expect("read json file");
    serde_json::from_slice(&bytes).expect("parse json file")
}

fn pid_is_alive(pid: u32) -> bool {
    let stat_path = format!("/proc/{pid}/stat");
    let Ok(stat) = fs::read_to_string(stat_path) else {
        return false;
    };
    let Some(after_comm) = stat.rfind(')') else {
        return false;
    };
    let state = stat[after_comm + 1..].trim_start().chars().next();
    !matches!(state, Some('Z') | Some('X') | Some('x'))
}

async fn wait_for_pid_file(path: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("pid file did not appear: {}", path.display());
}

async fn wait_for_pid_dead(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        if !pid_is_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("process {pid} is still alive");
}

async fn wait_for_file(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("file did not appear: {}", path.display());
}

fn make_config(
    data_dir: &Path,
    local_only: bool,
    step_timeout: Duration,
    claude_bin: PathBuf,
    codex_bin: PathBuf,
) -> AccountsConfig {
    let mut env_map: HashMap<String, OsString> = HashMap::new();
    env_map.insert("PATH".into(), std::env::var_os("PATH").unwrap_or_default());
    env_map.insert("HOME".into(), data_dir.join("empty-home").into());
    env_map.insert("LANG".into(), "C.UTF-8".into());
    env_map.insert(CLAUDE_BIN_ENV.into(), claude_bin.into_os_string());
    env_map.insert(CODEX_BIN_ENV.into(), codex_bin.into_os_string());
    let mut config = AccountsConfig::from_env(data_dir.to_path_buf(), local_only, &|key| {
        env_map.get(key).cloned()
    });
    config.attempt_ttl = Duration::from_secs(30);
    config.command_timeout = Duration::from_secs(5);
    config.step_timeout = step_timeout;
    config
}

async fn collect_turn(
    stream: &mut TurnStream,
) -> Result<(Vec<String>, String, Option<String>, Option<TurnUsage>), zipthink_accounts::TurnError>
{
    let mut deltas = Vec::new();
    while let Some(item) = stream.next().await {
        match item? {
            TurnEvent::Delta(text) => deltas.push(text),
            TurnEvent::Done { text, model, usage } => {
                return Ok((deltas, text, model, usage));
            }
        }
    }
    panic!("turn stream ended without Done or Err");
}

#[tokio::test]
async fn claude_turn_flags_stdin_prompt_file_usage_model_and_unknown_lines() {
    let tmp = TempDir::new().unwrap();
    let claude_dir = tmp.path().join("accounts/claude");
    let secret_prompt = "PROMPT_DATA_SHOULD_ONLY_USE_STDIN_12345";
    write_fake_cfg(
        &claude_dir,
        json!({
            "logged_in": true,
            "record_turns": true,
            "turn": {
                "deltas": ["Hel", "lo!"],
                "emit_unknown": true,
                "model": "claude-haiku-4-5",
                "usage": {
                    "input_tokens": 100,
                    "cache_read_input_tokens": 25,
                    "cache_creation_input_tokens": 15,
                    "output_tokens": 40,
                }
            }
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(10),
        fake_bin("fake_claude"),
        tmp.path().join("missing-codex"),
    ));

    let mut stream = accounts
        .start_turn(TurnRequest {
            provider: ProviderId::Claude,
            model: "haiku".to_owned(),
            instructions: "SYSTEM_INSTRUCTIONS_XYZ".to_owned(),
            input: secret_prompt.to_owned(),
            allow_empty: false,
        })
        .await
        .expect("start claude turn");
    let (deltas, text, model, usage) = collect_turn(&mut stream).await.expect("claude turn done");
    assert_eq!(deltas, vec!["Hel", "lo!"]);
    assert_eq!(text, "Hello!");
    assert_eq!(model.as_deref(), Some("claude-haiku-4-5"));
    assert_eq!(
        usage,
        Some(TurnUsage {
            input_tokens: 140,
            cached_input_tokens: 25,
            output_tokens: 40,
        })
    );

    let calls = read_json(&claude_dir.join("turn_calls.json"));
    let call = &calls.as_array().unwrap()[0];
    assert_eq!(call["input"], secret_prompt);
    assert_eq!(call["instructions"], "SYSTEM_INSTRUCTIONS_XYZ");
    assert_eq!(call["prompt_mode"], 0o600);

    let prompt_file = PathBuf::from(call["prompt_file"].as_str().unwrap());
    assert!(
        !prompt_file.exists(),
        "private system prompt file must be deleted after turn"
    );

    let args: Vec<&str> = call["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for required in [
        "-p",
        "--model",
        "haiku",
        "--tools",
        "",
        "--system-prompt-file",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--verbose",
        "--setting-sources",
        "--strict-mcp-config",
        "--no-session-persistence",
        "--disable-slash-commands",
    ] {
        assert!(args.contains(&required), "missing flag {required}");
    }
    assert!(
        !args.iter().any(|a| a.contains(secret_prompt)),
        "prompt must never appear in CLI args"
    );
    assert!(
        !args.iter().any(|a| a.contains("SYSTEM_INSTRUCTIONS_XYZ")),
        "instructions must never appear in CLI args"
    );

    let prompts_dir = tmp.path().join("accounts/prompts");
    let remaining: Vec<_> = fs::read_dir(&prompts_dir)
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(remaining.is_empty(), "prompts dir should be empty");

    accounts.shutdown().await;
}

#[tokio::test]
async fn claude_turn_omitted_model_usage_and_empty_handling() {
    let tmp = TempDir::new().unwrap();
    let claude_dir = tmp.path().join("accounts/claude");
    write_fake_cfg(
        &claude_dir,
        json!({
            "logged_in": true,
            "turns": [
                {
                    "deltas": ["ok"],
                    "omit_model": true,
                    "omit_usage": true,
                },
                { "empty": true },
                { "empty": true }
            ]
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(10),
        fake_bin("fake_claude"),
        tmp.path().join("missing-codex"),
    ));

    let mut s1 = accounts
        .start_turn(TurnRequest {
            provider: ProviderId::Claude,
            model: "haiku".to_owned(),
            instructions: "inst".to_owned(),
            input: "hi".to_owned(),
            allow_empty: false,
        })
        .await
        .unwrap();
    let (_, text, model, usage) = collect_turn(&mut s1).await.unwrap();
    assert_eq!(text, "ok");
    assert_eq!(model, None);
    assert_eq!(usage, None);

    let mut s2 = accounts
        .start_turn(TurnRequest {
            provider: ProviderId::Claude,
            model: "haiku".to_owned(),
            instructions: "inst".to_owned(),
            input: "hi".to_owned(),
            allow_empty: true,
        })
        .await
        .unwrap();
    let (_, empty_text, _, _) = collect_turn(&mut s2).await.unwrap();
    assert_eq!(empty_text, "");

    let mut s3 = accounts
        .start_turn(TurnRequest {
            provider: ProviderId::Claude,
            model: "haiku".to_owned(),
            instructions: "inst".to_owned(),
            input: "hi".to_owned(),
            allow_empty: false,
        })
        .await
        .unwrap();
    let err = collect_turn(&mut s3).await.unwrap_err();
    assert_eq!(err.reason, TurnFailureReason::EmptyAnswer);

    accounts.shutdown().await;
}

#[tokio::test]
async fn claude_turn_drop_kills_process_group_and_deletes_prompt_file() {
    let tmp = TempDir::new().unwrap();
    let claude_dir = tmp.path().join("accounts/claude");
    write_fake_cfg(
        &claude_dir,
        json!({
            "logged_in": true,
            "pid_file": true,
            "spawn_sleeper": true,
            "record_turns": true,
            "turn": {
                "hang_ms": 60000
            }
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(60),
        fake_bin("fake_claude"),
        tmp.path().join("missing-codex"),
    ));

    let stream = accounts
        .start_turn(TurnRequest {
            provider: ProviderId::Claude,
            model: "haiku".to_owned(),
            instructions: "inst".to_owned(),
            input: "hello".to_owned(),
            allow_empty: false,
        })
        .await
        .unwrap();
    let child_pid = wait_for_pid_file(&claude_dir.join("turn.pid")).await;
    let sleeper_pid = wait_for_pid_file(&claude_dir.join("sleeper.pid")).await;
    wait_for_file(&claude_dir.join("turn_calls.json")).await;
    assert!(pid_is_alive(child_pid));
    assert!(pid_is_alive(sleeper_pid));

    drop(stream);
    wait_for_pid_dead(child_pid).await;
    wait_for_pid_dead(sleeper_pid).await;

    let calls = read_json(&claude_dir.join("turn_calls.json"));
    let prompt_file = PathBuf::from(calls[0]["prompt_file"].as_str().unwrap());
    let deadline = Instant::now() + Duration::from_secs(3);
    while prompt_file.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !prompt_file.exists(),
        "prompt file must be removed after drop/cancel"
    );

    accounts.shutdown().await;
}

#[tokio::test]
async fn codex_turn_flags_params_usage_model_and_omitted_usage() {
    let tmp = TempDir::new().unwrap();
    let codex_dir = tmp.path().join("accounts/codex");
    write_fake_cfg(
        &codex_dir,
        json!({
            "logged_in": true,
            "record_turns": true,
            "turns": [
                {
                    "deltas": ["Co", "dex"],
                    "model": "gpt-6.3-astra",
                    "usage": {
                        "inputTokens": 9400,
                        "cachedInputTokens": 1200,
                        "outputTokens": 55,
                    }
                },
                {
                    "deltas": ["no-usage"],
                    "omit_usage": true
                }
            ]
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(10),
        tmp.path().join("missing-claude"),
        fake_bin("fake_codex"),
    ));

    let mut s1 = accounts
        .start_turn(TurnRequest {
            provider: ProviderId::Codex,
            model: "gpt-6.3-astra".to_owned(),
            instructions: "CODEX_BASE_INSTRUCTIONS".to_owned(),
            input: "hello codex".to_owned(),
            allow_empty: false,
        })
        .await
        .unwrap();
    let (deltas, text, model, usage) = collect_turn(&mut s1).await.unwrap();
    assert_eq!(deltas, vec!["Co", "dex"]);
    assert_eq!(text, "Codex");
    assert_eq!(model.as_deref(), Some("gpt-6.3-astra"));
    assert_eq!(
        usage,
        Some(TurnUsage {
            input_tokens: 9400,
            cached_input_tokens: 1200,
            output_tokens: 55,
        })
    );

    let seen_args = read_json(&codex_dir.join("seen_args.json"));
    let args: Vec<&str> = seen_args
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(args[0], "app-server");
    for required in [
        "skip_host_skill_discovery",
        "omit_skill_descriptions",
        "apps",
        "plugins",
        "shell_tool",
        "web_search=\"disabled\"",
        "allow_login_shell=false",
        "project_doc_max_bytes=0",
        "analytics.enabled=false",
    ] {
        assert!(args.contains(&required), "missing codex arg {required}");
    }

    let calls = read_json(&codex_dir.join("turn_calls.json"));
    let call = &calls[0];
    assert_eq!(call["ephemeral"], true);
    assert_eq!(call["sandbox"], "read-only");
    assert_eq!(call["approval_policy"], "never");
    assert_eq!(call["base_instructions"], "CODEX_BASE_INSTRUCTIONS");
    assert_eq!(call["input"], "hello codex");
    assert_eq!(
        call["cwd"].as_str().unwrap(),
        tmp.path().join("accounts/cwd").to_string_lossy()
    );

    let mut s2 = accounts
        .start_turn(TurnRequest {
            provider: ProviderId::Codex,
            model: "gpt-6.3-astra".to_owned(),
            instructions: "inst".to_owned(),
            input: "second".to_owned(),
            allow_empty: false,
        })
        .await
        .unwrap();
    let (_, text2, _, usage2) = collect_turn(&mut s2).await.unwrap();
    assert_eq!(text2, "no-usage");
    assert_eq!(usage2, None);

    accounts.shutdown().await;
}

#[tokio::test]
async fn codex_two_concurrent_turns_share_one_app_server_by_thread_id() {
    let tmp = TempDir::new().unwrap();
    let codex_dir = tmp.path().join("accounts/codex");
    write_fake_cfg(
        &codex_dir,
        json!({
            "logged_in": true,
            "pid_file": true,
            "record_turns": true,
            "turns": [
                { "deltas": ["A1-", "A2-", "A3"], "delay_ms": 40 },
                { "deltas": ["B1-", "B2-", "B3"], "delay_ms": 25 }
            ]
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(10),
        tmp.path().join("missing-claude"),
        fake_bin("fake_codex"),
    ));

    let req = |input: &str| TurnRequest {
        provider: ProviderId::Codex,
        model: "gpt-6.3-astra".to_owned(),
        instructions: "inst".to_owned(),
        input: input.to_owned(),
        allow_empty: false,
    };

    let (s1, s2) = tokio::join!(
        accounts.start_turn(req("first")),
        accounts.start_turn(req("second"))
    );
    let mut s1 = s1.unwrap();
    let mut s2 = s2.unwrap();

    let (r1, r2) = tokio::join!(collect_turn(&mut s1), collect_turn(&mut s2));
    let (d1, t1, _, _) = r1.unwrap();
    let (d2, t2, _, _) = r2.unwrap();
    assert!(
        (t1 == "A1-A2-A3" && t2 == "B1-B2-B3") || (t1 == "B1-B2-B3" && t2 == "A1-A2-A3"),
        "responses crossed threads: t1={t1:?}, t2={t2:?}, d1={d1:?}, d2={d2:?}"
    );
    assert_eq!(d1.len(), 3);
    assert_eq!(d2.len(), 3);

    let calls = read_json(&codex_dir.join("turn_calls.json"));
    assert_eq!(calls.as_array().unwrap().len(), 2);
    assert_ne!(calls[0]["thread_id"], calls[1]["thread_id"]);
    assert!(codex_dir.join("app_server.pid").exists());

    accounts.shutdown().await;
}

#[tokio::test]
async fn codex_turn_refuses_server_request_handles_crash_and_interrupts_on_drop() {
    let tmp = TempDir::new().unwrap();
    let codex_dir = tmp.path().join("accounts/codex");
    write_fake_cfg(
        &codex_dir,
        json!({
            "logged_in": true,
            "turns": [
                { "deltas": ["ok"], "send_server_request": true },
                { "hang_until_interrupt": true },
                { "deltas": ["partial"], "crash_on_turn": true }
            ]
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(10),
        tmp.path().join("missing-claude"),
        fake_bin("fake_codex"),
    ));

    // 1. Server-initiated approval request during turn is rejected with -32601.
    let mut s1 = accounts
        .start_turn(TurnRequest {
            provider: ProviderId::Codex,
            model: "gpt-6.3-astra".to_owned(),
            instructions: "inst".to_owned(),
            input: "probe".to_owned(),
            allow_empty: false,
        })
        .await
        .unwrap();
    let (_, t1, _, _) = collect_turn(&mut s1).await.unwrap();
    assert_eq!(t1, "ok");
    wait_for_file(&codex_dir.join("seen_replies.json")).await;
    let replies = read_json(&codex_dir.join("seen_replies.json"));
    assert_eq!(replies[0]["error"]["code"], json!(-32601));

    // 2. Drop sends turn/interrupt.
    let mut s2 = accounts
        .start_turn(TurnRequest {
            provider: ProviderId::Codex,
            model: "gpt-6.3-astra".to_owned(),
            instructions: "inst".to_owned(),
            input: "hang".to_owned(),
            allow_empty: false,
        })
        .await
        .unwrap();
    match s2.next().await {
        Some(Ok(TurnEvent::Delta(d))) => assert_eq!(d, "working..."),
        other => panic!("expected working delta, got {other:?}"),
    }
    drop(s2);
    wait_for_file(&codex_dir.join("interrupted_turns.json")).await;
    let interrupted = read_json(&codex_dir.join("interrupted_turns.json"));
    assert!(!interrupted.as_array().unwrap().is_empty());

    // 3. Crash mid-turn ends with one ProviderError and never hangs.
    let mut s3 = accounts
        .start_turn(TurnRequest {
            provider: ProviderId::Codex,
            model: "gpt-6.3-astra".to_owned(),
            instructions: "inst".to_owned(),
            input: "crash".to_owned(),
            allow_empty: false,
        })
        .await
        .unwrap();
    let mut saw_partial = false;
    let mut saw_err = None;
    while let Some(item) = s3.next().await {
        match item {
            Ok(TurnEvent::Delta(d)) => {
                assert_eq!(d, "partial");
                saw_partial = true;
            }
            Ok(TurnEvent::Done { .. }) => panic!("crashed turn must not succeed"),
            Err(err) => {
                saw_err = Some(err);
                break;
            }
        }
    }
    assert!(saw_partial);
    assert_eq!(saw_err.unwrap().reason, TurnFailureReason::ProviderError);

    accounts.shutdown().await;
}

#[tokio::test]
async fn turn_failure_reasons_and_message_sanitization() {
    let raw_secret = format!(
        "upstream failed sk-ant-secret1234567890 Bearer abcdefghij12345 https://example.test/cb?token=secret {} end",
        "x".repeat(400)
    );
    let cleaned = sanitize_provider_message(&raw_secret);
    assert!(cleaned.chars().count() <= 300);
    assert!(!cleaned.contains("sk-ant-secret1234567890"));
    assert!(!cleaned.contains("abcdefghij12345"));
    assert!(!cleaned.contains("token=secret"));
    assert!(cleaned.contains("[redacted]"));

    // Not connected (missing binary + local_only).
    let tmp_nc = TempDir::new().unwrap();
    let missing_accounts = Accounts::new(make_config(
        tmp_nc.path(),
        false,
        Duration::from_secs(5),
        tmp_nc.path().join("no-claude"),
        tmp_nc.path().join("no-codex"),
    ));
    let err = missing_accounts
        .start_turn(TurnRequest {
            provider: ProviderId::Claude,
            model: "haiku".to_owned(),
            instructions: "i".to_owned(),
            input: "p".to_owned(),
            allow_empty: false,
        })
        .await
        .err()
        .unwrap();
    assert_eq!(err.reason, TurnFailureReason::NotConnected);

    // Claude failure reasons: usage_limit, model_unavailable, not_connected, provider_error.
    let tmp_cl = TempDir::new().unwrap();
    let claude_dir = tmp_cl.path().join("accounts/claude");
    write_fake_cfg(
        &claude_dir,
        json!({
            "logged_in": true,
            "turns": [
                { "error_text": "usage limit reached for this hour" },
                { "error_text": "model not found: unknown-model" },
                { "error_text": "Not logged in · Please run /login" },
                { "error_text": raw_secret },
                { "hang_ms": 5000 }
            ]
        }),
    );
    let claude_accounts = Accounts::new(make_config(
        tmp_cl.path(),
        false,
        Duration::from_millis(350),
        fake_bin("fake_claude"),
        tmp_cl.path().join("missing-codex"),
    ));
    for (expected, check_secret) in [
        (TurnFailureReason::UsageLimit, false),
        (TurnFailureReason::ModelUnavailable, false),
        (TurnFailureReason::NotConnected, false),
        (TurnFailureReason::ProviderError, true),
        (TurnFailureReason::TimedOut, false),
    ] {
        let mut s = claude_accounts
            .start_turn(TurnRequest {
                provider: ProviderId::Claude,
                model: "haiku".to_owned(),
                instructions: "i".to_owned(),
                input: "p".to_owned(),
                allow_empty: false,
            })
            .await
            .unwrap();
        let err = collect_turn(&mut s).await.unwrap_err();
        assert_eq!(err.reason, expected);
        assert!(!err.message.is_empty());
        if check_secret {
            assert!(err.message.chars().count() <= 300);
            assert!(!err.message.contains("sk-ant-secret1234567890"));
            assert!(!err.message.contains("abcdefghij12345"));
            assert!(!err.message.contains("token=secret"));
        }
    }
    claude_accounts.shutdown().await;

    // Codex failure reasons via codexErrorInfo + empty + timeout.
    let tmp_cx = TempDir::new().unwrap();
    let codex_dir = tmp_cx.path().join("accounts/codex");
    write_fake_cfg(
        &codex_dir,
        json!({
            "logged_in": true,
            "turns": [
                { "fail_code": "usageLimitExceeded", "fail_message": "limit" },
                { "fail_code": "modelNotFound", "fail_message": "nope" },
                { "fail_code": "unauthorized", "fail_message": "auth" },
                { "empty": true },
                { "hang_until_interrupt": true }
            ]
        }),
    );
    let codex_accounts = Accounts::new(make_config(
        tmp_cx.path(),
        false,
        Duration::from_millis(350),
        tmp_cx.path().join("missing-claude"),
        fake_bin("fake_codex"),
    ));
    for expected in [
        TurnFailureReason::UsageLimit,
        TurnFailureReason::ModelUnavailable,
        TurnFailureReason::NotConnected,
        TurnFailureReason::EmptyAnswer,
        TurnFailureReason::TimedOut,
    ] {
        let mut s = codex_accounts
            .start_turn(TurnRequest {
                provider: ProviderId::Codex,
                model: "gpt-6.3-astra".to_owned(),
                instructions: "i".to_owned(),
                input: "p".to_owned(),
                allow_empty: false,
            })
            .await
            .unwrap();
        let err = collect_turn(&mut s).await.unwrap_err();
        assert_eq!(err.reason, expected);
    }
    codex_accounts.shutdown().await;
}

#[tokio::test]
async fn codex_cancel_during_delayed_turn_start_sends_interrupt() {
    let tmp = TempDir::new().unwrap();
    let codex_dir = tmp.path().join("accounts/codex");
    write_fake_cfg(
        &codex_dir,
        json!({
            "logged_in": true,
            "record_turns": true,
            "turn": {
                "delay_turn_start_ms": 350,
                "hang_until_interrupt": true,
            }
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(10),
        tmp.path().join("missing-claude"),
        fake_bin("fake_codex"),
    ));

    let stream = accounts
        .start_turn(TurnRequest {
            provider: ProviderId::Codex,
            model: "gpt-6.3-astra".to_owned(),
            instructions: "inst".to_owned(),
            input: "cancel-in-gap".to_owned(),
            allow_empty: false,
        })
        .await
        .unwrap();

    // Wait until `turn/start` has reached the fake server, then drop while
    // `turn/start` reply is still delayed (350 ms).
    wait_for_file(&codex_dir.join("turn_calls.json")).await;
    drop(stream);

    wait_for_file(&codex_dir.join("interrupted_turns.json")).await;
    let interrupted = read_json(&codex_dir.join("interrupted_turns.json"));
    let arr = interrupted.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    let calls = read_json(&codex_dir.join("turn_calls.json"));
    assert_eq!(arr[0]["threadId"], calls[0]["thread_id"]);
    assert!(arr[0]["turnId"].as_str().unwrap().starts_with("turn_"));

    accounts.shutdown().await;
}

#[tokio::test]
async fn codex_turn_start_timeout_interrupts_on_late_reply_and_turn_started() {
    // Subcase A: late `turn/start` response after command timeout triggers interrupt.
    let tmp = TempDir::new().unwrap();
    let codex_dir = tmp.path().join("accounts/codex");
    write_fake_cfg(
        &codex_dir,
        json!({
            "logged_in": true,
            "record_turns": true,
            "turn": {
                "delay_turn_start_ms": 500,
                "hang_until_interrupt": true,
            }
        }),
    );
    let mut cfg = make_config(
        tmp.path(),
        false,
        Duration::from_secs(10),
        tmp.path().join("missing-claude"),
        fake_bin("fake_codex"),
    );
    cfg.command_timeout = Duration::from_millis(250);
    let accounts = Accounts::new(cfg);

    let mut stream = accounts
        .start_turn(TurnRequest {
            provider: ProviderId::Codex,
            model: "gpt-6.3-astra".to_owned(),
            instructions: "inst".to_owned(),
            input: "timeout-late-reply".to_owned(),
            allow_empty: false,
        })
        .await
        .unwrap();
    let err = collect_turn(&mut stream).await.unwrap_err();
    assert_eq!(err.reason, TurnFailureReason::TimedOut);

    wait_for_file(&codex_dir.join("interrupted_turns.json")).await;
    let interrupted = read_json(&codex_dir.join("interrupted_turns.json"));
    assert_eq!(interrupted.as_array().unwrap().len(), 1);
    accounts.shutdown().await;

    // Subcase B: `turn/started` arrives before delayed `turn/start` reply.
    let tmp2 = TempDir::new().unwrap();
    let codex_dir2 = tmp2.path().join("accounts/codex");
    write_fake_cfg(
        &codex_dir2,
        json!({
            "logged_in": true,
            "record_turns": true,
            "turn": {
                "delay_turn_start_ms": 500,
                "emit_turn_started_before_reply": true,
                "hang_until_interrupt": true,
            }
        }),
    );
    let mut cfg2 = make_config(
        tmp2.path(),
        false,
        Duration::from_secs(10),
        tmp2.path().join("missing-claude"),
        fake_bin("fake_codex"),
    );
    cfg2.command_timeout = Duration::from_millis(250);
    let accounts2 = Accounts::new(cfg2);

    let mut stream2 = accounts2
        .start_turn(TurnRequest {
            provider: ProviderId::Codex,
            model: "gpt-6.3-astra".to_owned(),
            instructions: "inst".to_owned(),
            input: "timeout-turn-started".to_owned(),
            allow_empty: false,
        })
        .await
        .unwrap();
    let err2 = collect_turn(&mut stream2).await.unwrap_err();
    assert_eq!(err2.reason, TurnFailureReason::TimedOut);

    wait_for_file(&codex_dir2.join("interrupted_turns.json")).await;
    let interrupted2 = read_json(&codex_dir2.join("interrupted_turns.json"));
    assert_eq!(interrupted2.as_array().unwrap().len(), 1);
    accounts2.shutdown().await;
}

#[tokio::test]
async fn codex_filters_commentary_and_separates_answer_items() {
    let tmp = TempDir::new().unwrap();
    let codex_dir = tmp.path().join("accounts/codex");
    write_fake_cfg(
        &codex_dir,
        json!({
            "logged_in": true,
            "turn": {
                "items": [
                    {
                        "id": "msg_commentary",
                        "phase": "commentary",
                        "deltas": ["Thinking ", "aloud."]
                    },
                    {
                        "id": "msg_no_phase",
                        "deltas": ["First ", "answer."]
                    },
                    {
                        "id": "msg_final",
                        "phase": "final_answer",
                        "deltas": ["Second ", "answer."]
                    }
                ]
            }
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(10),
        tmp.path().join("missing-claude"),
        fake_bin("fake_codex"),
    ));

    let mut stream = accounts
        .start_turn(TurnRequest {
            provider: ProviderId::Codex,
            model: "gpt-6.3-astra".to_owned(),
            instructions: "inst".to_owned(),
            input: "phase test".to_owned(),
            allow_empty: false,
        })
        .await
        .unwrap();
    let (deltas, text, _, _) = collect_turn(&mut stream).await.unwrap();
    let joined = deltas.join("");
    assert!(!joined.contains("Thinking"));
    assert!(!text.contains("Thinking"));
    assert_eq!(text, "First answer.\n\nSecond answer.");
    assert_eq!(joined, "First answer.\n\nSecond answer.");
    accounts.shutdown().await;
}
