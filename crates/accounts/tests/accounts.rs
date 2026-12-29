//! Integration tests for `zipthink-accounts` against the fake `claude` and `codex` CLIs.
//! Never touches `~/.claude` or `~/.codex` and never logs URLs, codes, tokens, or emails.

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
    AccountError, AccountState, AccountStatus, Accounts, AccountsConfig, CLAUDE_BIN_ENV,
    CODEX_BIN_ENV, LoginMethod, LoginStart, ModelInfo, ProviderId,
};

fn fake_bin(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    // Integration test binaries live in `<target>/<profile>/deps/<name>-<hash>`.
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

fn read_pid(path: &Path) -> u32 {
    fs::read_to_string(path)
        .expect("read pid file")
        .trim()
        .parse()
        .expect("parse pid")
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

fn make_config(
    data_dir: &Path,
    local_only: bool,
    attempt_ttl: Duration,
    claude_bin: PathBuf,
    codex_bin: PathBuf,
    extra_env: &[(&str, &str)],
) -> AccountsConfig {
    let mut env_map: HashMap<String, OsString> = HashMap::new();
    env_map.insert("PATH".into(), std::env::var_os("PATH").unwrap_or_default());
    env_map.insert("HOME".into(), data_dir.join("empty-home").into());
    env_map.insert("LANG".into(), "C.UTF-8".into());
    env_map.insert(CLAUDE_BIN_ENV.into(), claude_bin.into_os_string());
    env_map.insert(CODEX_BIN_ENV.into(), codex_bin.into_os_string());
    for (k, v) in extra_env {
        env_map.insert((*k).into(), (*v).into());
    }
    let mut config = AccountsConfig::from_env(data_dir.to_path_buf(), local_only, &|key| {
        env_map.get(key).cloned()
    });
    config.attempt_ttl = attempt_ttl;
    config.command_timeout = Duration::from_secs(5);
    config
}

fn find_account(list: &[AccountStatus], id: ProviderId) -> &AccountStatus {
    list.iter()
        .find(|a| a.id == id)
        .expect("provider present in list")
}

#[tokio::test]
async fn claude_connect_good_code_models_and_disconnect() {
    let tmp = TempDir::new().unwrap();
    let claude_dir = tmp.path().join("accounts/claude");
    write_fake_cfg(
        &claude_dir,
        json!({
            "logged_in": false,
            "email": "claire@example.test",
            "expected_code": "VALID-1234",
            "pid_file": true,
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(30),
        fake_bin("fake_claude"),
        tmp.path().join("missing-codex"),
        &[],
    ));

    let initial = accounts.list().await;
    assert_eq!(
        find_account(&initial, ProviderId::Claude).state,
        AccountState::SignedOut
    );
    assert_eq!(
        find_account(&initial, ProviderId::Codex).state,
        AccountState::NotInstalled
    );

    let started = accounts
        .start_login(ProviderId::Claude, LoginMethod::Browser)
        .await
        .expect("start claude login");
    assert!(started.url.starts_with("https://platform.claude.com/"));
    assert!(started.user_code.is_none());

    let seen_args = read_json(&claude_dir.join("seen_args.json"));
    let args: Vec<&str> = seen_args
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(args, vec!["auth", "login", "--console"]);
    assert!(!args.contains(&"--claudeai"));

    let mid = accounts.list().await;
    let mid_claude = find_account(&mid, ProviderId::Claude);
    assert_eq!(mid_claude.state, AccountState::SigningIn);
    assert_eq!(
        mid_claude.login_id.as_deref(),
        Some(started.login_id.as_str())
    );

    accounts
        .submit_code(ProviderId::Claude, &started.login_id, "VALID-1234")
        .await
        .expect("submit good code");

    let signed_in = accounts.list().await;
    let claude = find_account(&signed_in, ProviderId::Claude);
    assert_eq!(claude.state, AccountState::SignedIn);
    assert_eq!(claude.email.as_deref(), Some("claire@example.test"));
    assert_eq!(claude.cheap.as_deref(), Some("haiku"));
    assert_eq!(claude.smart.as_deref(), Some("opus"));
    let model_ids: Vec<&str> = claude.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(model_ids, vec!["haiku", "sonnet", "opus"]);

    accounts
        .logout(ProviderId::Claude)
        .await
        .expect("claude logout");
    let after_logout = accounts.list().await;
    assert_eq!(
        find_account(&after_logout, ProviderId::Claude).state,
        AccountState::SignedOut
    );
    accounts.shutdown().await;
}

#[tokio::test]
async fn claude_wrong_code_rejected_and_exits() {
    let tmp = TempDir::new().unwrap();
    let claude_dir = tmp.path().join("accounts/claude");
    write_fake_cfg(
        &claude_dir,
        json!({
            "logged_in": false,
            "expected_code": "RIGHT-CODE",
            "pid_file": true,
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(30),
        fake_bin("fake_claude"),
        tmp.path().join("missing-codex"),
        &[],
    ));

    let started = accounts
        .start_login(ProviderId::Claude, LoginMethod::Browser)
        .await
        .unwrap();
    let pid = wait_for_pid_file(&claude_dir.join("login.pid")).await;

    let err = accounts
        .submit_code(ProviderId::Claude, &started.login_id, "WRONG-CODE")
        .await
        .unwrap_err();
    assert_eq!(err, AccountError::CodeRejected);
    wait_for_pid_dead(pid).await;

    let list = accounts.list().await;
    let claude = find_account(&list, ProviderId::Claude);
    assert_eq!(claude.state, AccountState::SignedOut);
    assert_eq!(
        claude.error.as_deref(),
        Some(AccountError::CodeRejected.message())
    );
    assert!(!claude.error.as_deref().unwrap().contains("WRONG-CODE"));
    accounts.shutdown().await;
}

#[tokio::test]
async fn claude_submit_code_timeout_kills_process_group_and_allows_retry() {
    let tmp = TempDir::new().unwrap();
    let claude_dir = tmp.path().join("accounts/claude");
    write_fake_cfg(
        &claude_dir,
        json!({
            "logged_in": false,
            "expected_code": "GOOD-CODE",
            "hang_after_code_ms": 5000,
            "pid_file": true,
            "spawn_sleeper": true,
        }),
    );
    let mut cfg = make_config(
        tmp.path(),
        false,
        Duration::from_secs(30),
        fake_bin("fake_claude"),
        tmp.path().join("missing-codex"),
        &[],
    );
    cfg.command_timeout = Duration::from_millis(500);
    let accounts = Accounts::new(cfg);

    let started = accounts
        .start_login(ProviderId::Claude, LoginMethod::Browser)
        .await
        .unwrap();
    let child_pid = wait_for_pid_file(&claude_dir.join("login.pid")).await;
    let sleeper_pid = wait_for_pid_file(&claude_dir.join("sleeper.pid")).await;

    let err = accounts
        .submit_code(ProviderId::Claude, &started.login_id, "GOOD-CODE")
        .await
        .unwrap_err();
    assert_eq!(err, AccountError::TimedOut);

    wait_for_pid_dead(child_pid).await;
    wait_for_pid_dead(sleeper_pid).await;

    let list = accounts.list().await;
    let claude = find_account(&list, ProviderId::Claude);
    assert_eq!(claude.state, AccountState::SignedOut);
    assert_eq!(
        claude.error.as_deref(),
        Some(AccountError::TimedOut.message())
    );

    // Connect works again cleanly after timeout cleanup.
    let retry = accounts
        .start_login(ProviderId::Claude, LoginMethod::Browser)
        .await
        .expect("second login attempt after submit_code timeout");
    assert_ne!(retry.login_id, started.login_id);
    accounts.shutdown().await;
}

#[tokio::test]
async fn claude_cancel_kills_child_and_grandchild_sleeper() {
    let tmp = TempDir::new().unwrap();
    let claude_dir = tmp.path().join("accounts/claude");
    write_fake_cfg(
        &claude_dir,
        json!({
            "logged_in": false,
            "pid_file": true,
            "spawn_sleeper": true,
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(30),
        fake_bin("fake_claude"),
        tmp.path().join("missing-codex"),
        &[],
    ));

    accounts
        .start_login(ProviderId::Claude, LoginMethod::Browser)
        .await
        .unwrap();
    let child_pid = wait_for_pid_file(&claude_dir.join("login.pid")).await;
    let sleeper_pid = wait_for_pid_file(&claude_dir.join("sleeper.pid")).await;
    assert!(pid_is_alive(child_pid));
    assert!(pid_is_alive(sleeper_pid));

    accounts.cancel_login(ProviderId::Claude).await.unwrap();
    wait_for_pid_dead(child_pid).await;
    wait_for_pid_dead(sleeper_pid).await;

    let list = accounts.list().await;
    assert_eq!(
        find_account(&list, ProviderId::Claude).state,
        AccountState::SignedOut
    );
    accounts.shutdown().await;
}

#[tokio::test]
async fn claude_expiry_kills_child_and_sets_timeout_error() {
    let tmp = TempDir::new().unwrap();
    let claude_dir = tmp.path().join("accounts/claude");
    write_fake_cfg(
        &claude_dir,
        json!({
            "logged_in": false,
            "pid_file": true,
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_millis(200),
        fake_bin("fake_claude"),
        tmp.path().join("missing-codex"),
        &[],
    ));

    accounts
        .start_login(ProviderId::Claude, LoginMethod::Browser)
        .await
        .unwrap();
    let pid = wait_for_pid_file(&claude_dir.join("login.pid")).await;

    tokio::time::sleep(Duration::from_millis(450)).await;
    wait_for_pid_dead(pid).await;

    let list = accounts.list().await;
    let claude = find_account(&list, ProviderId::Claude);
    assert_eq!(claude.state, AccountState::SignedOut);
    assert_eq!(
        claude.error.as_deref(),
        Some(AccountError::TimedOut.message())
    );
    accounts.shutdown().await;
}

#[tokio::test]
async fn claude_second_login_cancels_first_pid() {
    let tmp = TempDir::new().unwrap();
    let claude_dir = tmp.path().join("accounts/claude");
    write_fake_cfg(
        &claude_dir,
        json!({
            "logged_in": false,
            "pid_file": true,
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(30),
        fake_bin("fake_claude"),
        tmp.path().join("missing-codex"),
        &[],
    ));

    accounts
        .start_login(ProviderId::Claude, LoginMethod::Browser)
        .await
        .unwrap();
    let first_pid = wait_for_pid_file(&claude_dir.join("login.pid")).await;
    let _ = fs::remove_file(claude_dir.join("login.pid"));

    accounts
        .start_login(ProviderId::Claude, LoginMethod::Browser)
        .await
        .unwrap();
    let second_pid = wait_for_pid_file(&claude_dir.join("login.pid")).await;
    assert_ne!(first_pid, second_pid);
    wait_for_pid_dead(first_pid).await;
    assert!(pid_is_alive(second_pid));

    accounts.shutdown().await;
    wait_for_pid_dead(second_pid).await;
}

#[tokio::test]
async fn not_installed_never_falls_back_to_path() {
    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("path-bin");
    fs::create_dir_all(&bin_dir).unwrap();
    for (name, fake) in [("claude", "fake_claude"), ("codex", "fake_codex")] {
        let dest = bin_dir.join(name);
        fs::copy(fake_bin(fake), &dest).unwrap();
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut env_map: HashMap<String, OsString> = HashMap::new();
    env_map.insert("PATH".into(), bin_dir.into_os_string());
    env_map.insert("HOME".into(), tmp.path().join("empty-home").into());
    env_map.insert(
        CLAUDE_BIN_ENV.into(),
        tmp.path().join("does-not-exist-claude").into_os_string(),
    );
    env_map.insert(
        CODEX_BIN_ENV.into(),
        tmp.path().join("does-not-exist-codex").into_os_string(),
    );
    let config = AccountsConfig::from_env(tmp.path().to_path_buf(), false, &|k| {
        env_map.get(k).cloned()
    });
    let accounts = Accounts::new(config);

    let list = accounts.list().await;
    assert_eq!(
        find_account(&list, ProviderId::Claude).state,
        AccountState::NotInstalled
    );
    assert_eq!(
        find_account(&list, ProviderId::Codex).state,
        AccountState::NotInstalled
    );
    assert_eq!(
        accounts
            .start_login(ProviderId::Claude, LoginMethod::Browser)
            .await
            .unwrap_err(),
        AccountError::NotInstalled
    );
    assert_eq!(
        accounts
            .start_login(ProviderId::Codex, LoginMethod::Browser)
            .await
            .unwrap_err(),
        AccountError::NotInstalled
    );
    assert_eq!(
        accounts.logout(ProviderId::Claude).await.unwrap_err(),
        AccountError::NotInstalled
    );
    assert_eq!(
        accounts.logout(ProviderId::Codex).await.unwrap_err(),
        AccountError::NotInstalled
    );
}

#[tokio::test]
async fn unexpected_hosts_are_refused_and_redacted_for_claude_and_codex() {
    let claude_bad_urls = [
        "http://platform.claude.com/oauth/authorize",
        "https://evil.example/oauth/authorize",
        "https://platform.claude.com.evil.example/oauth/authorize",
        "https://user@platform.claude.com/oauth/authorize",
        "https://platform.claude.com:8443/oauth/authorize",
    ];
    for bad in claude_bad_urls {
        let tmp = TempDir::new().unwrap();
        let claude_dir = tmp.path().join("accounts/claude");
        write_fake_cfg(
            &claude_dir,
            json!({
                "logged_in": false,
                "login_url": bad,
                "pid_file": true,
            }),
        );
        let accounts = Accounts::new(make_config(
            tmp.path(),
            false,
            Duration::from_secs(30),
            fake_bin("fake_claude"),
            tmp.path().join("missing-codex"),
            &[],
        ));
        let err = accounts
            .start_login(ProviderId::Claude, LoginMethod::Browser)
            .await
            .unwrap_err();
        assert_eq!(
            err,
            AccountError::UnexpectedHost,
            "failed to refuse bad claude url"
        );
        let msg = format!("{err} {err:?}");
        assert!(!msg.contains(bad));
        assert!(!msg.contains("evil.example"));
        assert!(!msg.contains("platform.claude.com"));
        assert!(!msg.contains("8443"));
        if claude_dir.join("login.pid").exists() {
            wait_for_pid_dead(read_pid(&claude_dir.join("login.pid"))).await;
        }
        accounts.shutdown().await;
    }

    let codex_bad_urls = [
        "http://auth.openai.com/oauth/authorize",
        "https://evil.example/oauth/authorize",
        "https://auth.openai.com.evil.example/oauth/authorize",
        "https://user@auth.openai.com/oauth/authorize",
        "https://auth.openai.com:8443/oauth/authorize",
    ];
    for bad in codex_bad_urls {
        for method in [LoginMethod::Browser, LoginMethod::Code] {
            let tmp = TempDir::new().unwrap();
            let codex_dir = tmp.path().join("accounts/codex");
            write_fake_cfg(
                &codex_dir,
                json!({
                    "logged_in": false,
                    "auth_url": bad,
                    "verification_url": bad,
                    "user_code": "BADH-0000",
                    "auto_complete_ms": 150,
                }),
            );
            let accounts = Accounts::new(make_config(
                tmp.path(),
                false,
                Duration::from_secs(30),
                tmp.path().join("missing-claude"),
                fake_bin("fake_codex"),
                &[],
            ));
            let err = accounts
                .start_login(ProviderId::Codex, method)
                .await
                .unwrap_err();
            assert_eq!(err, AccountError::UnexpectedHost);
            let msg = format!("{err} {err:?}");
            assert!(!msg.contains(bad));
            assert!(!msg.contains("evil.example"));
            assert!(!msg.contains("auth.openai.com"));
            assert!(!msg.contains("8443"));

            let list = accounts.list().await;
            assert_eq!(
                find_account(&list, ProviderId::Codex).state,
                AccountState::SignedOut
            );
            accounts.shutdown().await;
        }
    }
}

#[tokio::test]
async fn environment_isolation_and_private_dir_permissions() {
    let tmp = TempDir::new().unwrap();
    let claude_dir = tmp.path().join("accounts/claude");
    let codex_dir = tmp.path().join("accounts/codex");
    write_fake_cfg(&claude_dir, json!({ "logged_in": false }));
    write_fake_cfg(&codex_dir, json!({ "logged_in": false }));

    let planted = [
        ("ANTHROPIC_API_KEY", "sk-ant-planted-secret"),
        ("OPENAI_API_KEY", "sk-openai-planted-secret"),
        ("ZIPTHINK_SECRET", "zt-planted-secret"),
    ];
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(30),
        fake_bin("fake_claude"),
        fake_bin("fake_codex"),
        &planted,
    ));

    let _ = accounts.list().await;
    for dir in [&claude_dir, &codex_dir] {
        let mode = fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "config dir mode should be 0700");

        let seen = read_json(&dir.join("seen_env.json"));
        let keys: Vec<&str> = seen
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for forbidden in ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "ZIPTHINK_SECRET"] {
            assert!(
                !keys.contains(&forbidden),
                "secret env var {forbidden} leaked to fake CLI"
            );
        }
    }
    accounts.shutdown().await;
}

#[tokio::test]
async fn codex_browser_login_models_and_disconnect() {
    let tmp = TempDir::new().unwrap();
    let codex_dir = tmp.path().join("accounts/codex");
    write_fake_cfg(
        &codex_dir,
        json!({
            "logged_in": false,
            "email": "cody@example.test",
            "auto_complete_ms": 120,
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(30),
        tmp.path().join("missing-claude"),
        fake_bin("fake_codex"),
        &[],
    ));

    let started = accounts
        .start_login(ProviderId::Codex, LoginMethod::Browser)
        .await
        .expect("start codex browser login");
    assert!(started.url.starts_with("https://auth.openai.com/"));
    assert!(started.user_code.is_none());

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut final_status = None;
    while Instant::now() < deadline {
        let list = accounts.list().await;
        let codex = find_account(&list, ProviderId::Codex).clone();
        if codex.state == AccountState::SignedIn {
            final_status = Some(codex);
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let codex = final_status.expect("codex should auto-complete to signed_in");
    assert_eq!(codex.email.as_deref(), Some("cody@example.test"));
    assert_eq!(codex.cheap.as_deref(), Some("gpt-6-luna"));
    assert_eq!(codex.smart.as_deref(), Some("gpt-6.3-astra"));
    let model_ids: Vec<&str> = codex.models.iter().map(|m| m.id.as_str()).collect();
    assert!(model_ids.contains(&"gpt-6.3-astra"));
    assert!(model_ids.contains(&"gpt-6-luna"));
    assert!(!model_ids.contains(&"internal-hidden"));

    accounts.logout(ProviderId::Codex).await.unwrap();
    let list = accounts.list().await;
    assert_eq!(
        find_account(&list, ProviderId::Codex).state,
        AccountState::SignedOut
    );
    accounts.shutdown().await;
}

#[tokio::test]
async fn codex_device_code_cancels_previous_browser_login() {
    let tmp = TempDir::new().unwrap();
    let codex_dir = tmp.path().join("accounts/codex");
    write_fake_cfg(
        &codex_dir,
        json!({
            "logged_in": false,
            "verification_url": "https://auth.openai.com/codex/device",
            "user_code": "WXYZ-5678",
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(30),
        tmp.path().join("missing-claude"),
        fake_bin("fake_codex"),
        &[],
    ));

    let browser = accounts
        .start_login(ProviderId::Codex, LoginMethod::Browser)
        .await
        .unwrap();
    let code = accounts
        .start_login(ProviderId::Codex, LoginMethod::Code)
        .await
        .unwrap();
    assert_ne!(browser.login_id, code.login_id);
    assert_eq!(code.url, "https://auth.openai.com/codex/device");
    assert_eq!(code.user_code.as_deref(), Some("WXYZ-5678"));

    let list = accounts.list().await;
    let codex = find_account(&list, ProviderId::Codex);
    assert_eq!(codex.state, AccountState::SigningIn);
    assert_eq!(codex.login_id.as_deref(), Some(code.login_id.as_str()));
    accounts.shutdown().await;
}

#[tokio::test]
async fn codex_cancel_and_expiry() {
    let tmp = TempDir::new().unwrap();
    let codex_dir = tmp.path().join("accounts/codex");
    write_fake_cfg(&codex_dir, json!({ "logged_in": false }));
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(30),
        tmp.path().join("missing-claude"),
        fake_bin("fake_codex"),
        &[],
    ));
    accounts
        .start_login(ProviderId::Codex, LoginMethod::Browser)
        .await
        .unwrap();
    accounts.cancel_login(ProviderId::Codex).await.unwrap();
    assert_eq!(
        find_account(&accounts.list().await, ProviderId::Codex).state,
        AccountState::SignedOut
    );
    accounts.shutdown().await;

    let tmp_exp = TempDir::new().unwrap();
    let codex_exp_dir = tmp_exp.path().join("accounts/codex");
    write_fake_cfg(&codex_exp_dir, json!({ "logged_in": false }));
    let expiring = Accounts::new(make_config(
        tmp_exp.path(),
        false,
        Duration::from_millis(200),
        tmp_exp.path().join("missing-claude"),
        fake_bin("fake_codex"),
        &[],
    ));
    expiring
        .start_login(ProviderId::Codex, LoginMethod::Code)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(450)).await;
    let list = expiring.list().await;
    let codex = find_account(&list, ProviderId::Codex);
    assert_eq!(codex.state, AccountState::SignedOut);
    assert_eq!(
        codex.error.as_deref(),
        Some(AccountError::TimedOut.message())
    );
    expiring.shutdown().await;
}

#[tokio::test]
async fn codex_app_server_crash_and_auto_restart() {
    let tmp = TempDir::new().unwrap();
    let codex_dir = tmp.path().join("accounts/codex");
    write_fake_cfg(
        &codex_dir,
        json!({
            "logged_in": true,
            "email": "restarted@example.test",
            "crash_once_on": "account/read",
            "pid_file": true,
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(30),
        tmp.path().join("missing-claude"),
        fake_bin("fake_codex"),
        &[],
    ));

    let list = accounts.list().await;
    let codex = find_account(&list, ProviderId::Codex);
    assert_eq!(codex.state, AccountState::SignedIn);
    assert_eq!(codex.email.as_deref(), Some("restarted@example.test"));
    assert!(codex_dir.join("crashed_once").exists());
    accounts.shutdown().await;
}

#[tokio::test]
async fn codex_server_request_with_colliding_id_is_rejected_without_corrupting_call() {
    let tmp = TempDir::new().unwrap();
    let codex_dir = tmp.path().join("accounts/codex");
    write_fake_cfg(
        &codex_dir,
        json!({
            "logged_in": true,
            "email": "collision@example.test",
            "send_server_request_on": "account/read",
        }),
    );
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(30),
        tmp.path().join("missing-claude"),
        fake_bin("fake_codex"),
        &[],
    ));

    let list = accounts.list().await;
    let codex = find_account(&list, ProviderId::Codex);
    assert_eq!(codex.state, AccountState::SignedIn);
    assert_eq!(codex.email.as_deref(), Some("collision@example.test"));

    let replies_path = codex_dir.join("seen_replies.json");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !replies_path.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let replies = read_json(&replies_path);
    let arr = replies.as_array().expect("replies array");
    assert!(!arr.is_empty(), "expected -32601 reply to server request");
    assert_eq!(arr[0]["error"]["code"], json!(-32601));
    assert_eq!(arr[0]["id"], json!(2));

    accounts.shutdown().await;
}

#[tokio::test]
async fn shutdown_kills_claude_login_and_codex_app_server() {
    let tmp = TempDir::new().unwrap();
    let claude_dir = tmp.path().join("accounts/claude");
    let codex_dir = tmp.path().join("accounts/codex");
    write_fake_cfg(&claude_dir, json!({ "logged_in": false, "pid_file": true }));
    write_fake_cfg(&codex_dir, json!({ "logged_in": false, "pid_file": true }));
    let accounts = Accounts::new(make_config(
        tmp.path(),
        false,
        Duration::from_secs(30),
        fake_bin("fake_claude"),
        fake_bin("fake_codex"),
        &[],
    ));

    accounts
        .start_login(ProviderId::Claude, LoginMethod::Browser)
        .await
        .unwrap();
    let _ = accounts.list().await;

    let claude_pid = wait_for_pid_file(&claude_dir.join("login.pid")).await;
    let codex_pid = wait_for_pid_file(&codex_dir.join("app_server.pid")).await;
    assert!(pid_is_alive(claude_pid));
    assert!(pid_is_alive(codex_pid));

    accounts.shutdown().await;
    wait_for_pid_dead(claude_pid).await;
    wait_for_pid_dead(codex_pid).await;
}

#[tokio::test]
async fn local_only_blocks_everything_without_spawning() {
    let tmp = TempDir::new().unwrap();
    let claude_dir = tmp.path().join("accounts/claude");
    let codex_dir = tmp.path().join("accounts/codex");
    write_fake_cfg(&claude_dir, json!({ "logged_in": true }));
    write_fake_cfg(&codex_dir, json!({ "logged_in": true }));

    let accounts = Accounts::new(make_config(
        tmp.path(),
        true,
        Duration::from_secs(30),
        fake_bin("fake_claude"),
        fake_bin("fake_codex"),
        &[],
    ));

    let list = accounts.list().await;
    assert_eq!(
        find_account(&list, ProviderId::Claude).state,
        AccountState::Blocked
    );
    assert_eq!(
        find_account(&list, ProviderId::Codex).state,
        AccountState::Blocked
    );
    assert_eq!(
        accounts
            .start_login(ProviderId::Claude, LoginMethod::Browser)
            .await
            .unwrap_err(),
        AccountError::Blocked
    );
    assert_eq!(
        accounts
            .start_login(ProviderId::Codex, LoginMethod::Code)
            .await
            .unwrap_err(),
        AccountError::Blocked
    );
    assert_eq!(
        accounts
            .submit_code(ProviderId::Claude, "login-1", "code-1")
            .await
            .unwrap_err(),
        AccountError::Blocked
    );
    assert_eq!(
        accounts.cancel_login(ProviderId::Claude).await.unwrap_err(),
        AccountError::Blocked
    );
    assert_eq!(
        accounts.logout(ProviderId::Codex).await.unwrap_err(),
        AccountError::Blocked
    );
    assert!(!claude_dir.join("seen_env.json").exists());
    assert!(!codex_dir.join("seen_env.json").exists());
}

#[test]
fn debug_and_display_redact_sensitive_fields() {
    let url = "https://auth.openai.com/oauth/authorize?secret=xyz-sensitive";
    let user_code = "SECR-9999";
    let login_id = "login-id-sensitive-42";
    let email = "person@private.example";

    let status = AccountStatus {
        id: ProviderId::Codex,
        state: AccountState::SigningIn,
        email: Some(email.to_owned()),
        models: vec![ModelInfo {
            id: "gpt-6-luna".to_owned(),
            name: "Luna".to_owned(),
        }],
        cheap: Some("gpt-6-luna".to_owned()),
        smart: Some("gpt-6.3-astra".to_owned()),
        login_id: Some(login_id.to_owned()),
        error: Some("safe error".to_owned()),
    };
    let status_dbg = format!("{status:?}");
    for secret in [url, user_code, login_id, email, "safe error"] {
        assert!(!status_dbg.contains(secret));
    }

    let start = LoginStart {
        login_id: login_id.to_owned(),
        url: url.to_owned(),
        user_code: Some(user_code.to_owned()),
    };
    let start_dbg = format!("{start:?}");
    for secret in [url, user_code, login_id, email] {
        assert!(!start_dbg.contains(secret));
    }

    for err in [
        AccountError::Blocked,
        AccountError::NotInstalled,
        AccountError::UnsupportedMethod,
        AccountError::InvalidCode,
        AccountError::NoActiveLogin,
        AccountError::CodeRejected,
        AccountError::UnexpectedHost,
        AccountError::TimedOut,
        AccountError::ProcessFailed,
    ] {
        let formatted = format!("{err} {err:?}");
        for secret in [url, user_code, login_id, email] {
            assert!(!formatted.contains(secret));
        }
    }
}
