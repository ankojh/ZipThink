//! Server integration tests for `POST /zipthink/v1/think` over real sockets.

use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use openidconnect::reqwest::{Client, Url, redirect};
use serde_json::{Value, json};
use tempfile::TempDir;
use zipthink_accounts::{Accounts, AccountsConfig, CLAUDE_BIN_ENV, CODEX_BIN_ENV};
use zipthink_core::ProjectId;
use zipthink_server::{
    Authenticator, CSRF_HEADER, EXPAND_INSTRUCTIONS, Gateway, MAX_PROMPT_BYTES, Remote,
    SHORTEN_INSTRUCTIONS, Shutdown, SystemClock, THINK_INSTRUCTIONS, bind, think_routes,
};
use zipthink_store::SqliteStore;
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const PROJECT_KEY: &str = "zt-think-project-key-0123456789";

fn fake_bin(name: &str) -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let path = workspace.join("target/debug/examples").join(name);
    assert!(
        path.is_file(),
        "missing fake binary `{name}`; run `cargo build --locked -p zipthink-accounts --examples`"
    );
    path
}

fn write_fake_cfg(dir: &Path, value: Value) {
    fs::create_dir_all(dir).unwrap();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(dir.join("fake.json"), serde_json::to_vec(&value).unwrap()).unwrap();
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

#[derive(Debug, Clone)]
struct SseEvent {
    event: String,
    data: Value,
}

fn parse_sse(raw: &str) -> Vec<SseEvent> {
    let mut out = Vec::new();
    for block in raw.split("\n\n") {
        let mut event = None;
        let mut data_lines = Vec::new();
        for line in block.lines() {
            if let Some(val) = line.strip_prefix("event: ") {
                event = Some(val.to_owned());
            } else if let Some(val) = line.strip_prefix("data: ") {
                data_lines.push(val);
            }
        }
        if let Some(ev) = event {
            let joined = data_lines.join("\n");
            let data = if joined.is_empty() {
                json!({})
            } else {
                serde_json::from_str(&joined).unwrap_or(Value::Null)
            };
            out.push(SseEvent { event: ev, data });
        }
    }
    out
}

struct Server {
    dir: TempDir,
    host: String,
    origin: String,
    auth: Arc<Authenticator>,
    accounts: Accounts,
    log: Arc<Mutex<String>>,
    shutdown: Shutdown,
}

async fn start_server(local_only: bool, claude_cfg: Value, codex_cfg: Value) -> Server {
    let dir = TempDir::new().unwrap();
    write_fake_cfg(&dir.path().join("accounts/claude"), claude_cfg);
    write_fake_cfg(&dir.path().join("accounts/codex"), codex_cfg);

    let mut env_map: HashMap<String, OsString> = HashMap::new();
    env_map.insert("PATH".into(), std::env::var_os("PATH").unwrap_or_default());
    env_map.insert("HOME".into(), dir.path().join("empty-home").into());
    env_map.insert("LANG".into(), "C.UTF-8".into());
    env_map.insert(
        CLAUDE_BIN_ENV.into(),
        fake_bin("fake_claude").into_os_string(),
    );
    env_map.insert(
        CODEX_BIN_ENV.into(),
        fake_bin("fake_codex").into_os_string(),
    );

    let mut config = AccountsConfig::from_env(dir.path().to_path_buf(), local_only, &|k| {
        env_map.get(k).cloned()
    });
    config.attempt_ttl = Duration::from_secs(30);
    config.command_timeout = Duration::from_secs(5);
    config.step_timeout = Duration::from_secs(30);
    let accounts = Accounts::new(config);

    let clock = Arc::new(FakeClock::new());
    let project = ProjectId::new("prj_think").unwrap();
    let auth = Arc::new(
        Authenticator::new(project, clock)
            .with_project_key(PROJECT_KEY)
            .unwrap(),
    );

    let log = Arc::new(Mutex::new(String::new()));
    let lines = log.clone();
    let gateway = Gateway::new(auth.clone())
        .local_browser_routes(think_routes(accounts.clone()))
        .access_log(move |a| lines.lock().unwrap().push_str(&format!("{a:?}\n")));
    let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.addr();
    let shutdown = Shutdown::new();
    tokio::spawn(gateway.serve(listener, shutdown.clone()));

    Server {
        dir,
        host: addr.to_string(),
        origin: format!("http://{addr}"),
        auth,
        accounts,
        log,
        shutdown,
    }
}

impl Server {
    async fn sign_in(&self) -> (String, String) {
        let code = self.auth.issue_code().unwrap();
        let body = json!({ "code": code.expose() }).to_string();
        let headers = [("origin", self.origin.as_str())];
        let mut client = LoopbackClient::send_with(
            &self.host,
            "POST",
            "/zipthink/v1/session",
            &headers,
            body.as_bytes(),
        )
        .await
        .unwrap();
        let mut bytes = Vec::new();
        while let Some(chunk) = client.chunk().await.unwrap() {
            bytes.extend(chunk);
        }
        assert_eq!(client.status(), 200);
        let pair = client
            .header("set-cookie")
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let parsed: Value = serde_json::from_slice(&bytes).unwrap();
        let csrf = parsed["csrf_token"].as_str().unwrap().to_owned();
        (pair, csrf)
    }

    async fn post_think(
        &self,
        cookie: &str,
        csrf: &str,
        body: Value,
    ) -> (u16, Option<String>, Option<String>, Vec<SseEvent>) {
        let raw_body = body.to_string();
        let headers = [
            ("cookie", cookie),
            ("origin", self.origin.as_str()),
            (CSRF_HEADER, csrf),
            ("content-type", "application/json"),
        ];
        within(async {
            let mut client = LoopbackClient::send_with(
                &self.host,
                "POST",
                "/zipthink/v1/think",
                &headers,
                raw_body.as_bytes(),
            )
            .await
            .unwrap();
            let status = client.status();
            let cache = client.header("cache-control").map(str::to_owned);
            let content_type = client.header("content-type").map(str::to_owned);
            let mut bytes = Vec::new();
            while let Some(chunk) = client.chunk().await.unwrap() {
                bytes.extend(chunk);
            }
            let text = String::from_utf8_lossy(&bytes);
            (status, cache, content_type, parse_sse(&text))
        })
        .await
    }

    async fn stop(self) {
        self.accounts.shutdown().await;
        self.shutdown.trigger();
    }
}

#[tokio::test]
async fn all_four_provider_pairings_and_event_order() {
    let prompt = "Please carefully compare two distributed consensus algorithms including latency, fault tolerance, and implementation complexity.";
    let pairings = [
        ("claude", "haiku", "claude", "opus"),
        ("codex", "gpt-6-luna", "codex", "gpt-6.3-astra"),
        ("claude", "haiku", "codex", "gpt-6.3-astra"),
        ("codex", "gpt-6-luna", "claude", "opus"),
    ];

    for (cheap_acct, cheap_model, smart_acct, smart_model) in pairings {
        let server = start_server(
            false,
            json!({ "logged_in": true }),
            json!({ "logged_in": true }),
        )
        .await;
        let (cookie, csrf) = server.sign_in().await;

        let (status, cache, ct, events) = server
            .post_think(
                &cookie,
                &csrf,
                json!({
                    "prompt": prompt,
                    "cheap": { "account": cheap_acct, "model": cheap_model },
                    "smart": { "account": smart_acct, "model": smart_model },
                }),
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(cache.as_deref(), Some("no-store"));
        assert_eq!(ct.as_deref(), Some("text/event-stream"));

        // Verify order and terminal event.
        let started: Vec<&SseEvent> = events
            .iter()
            .filter(|e| e.event == "step_started")
            .collect();
        let finished: Vec<&SseEvent> = events.iter().filter(|e| e.event == "step_done").collect();
        assert_eq!(started.len(), 3);
        assert_eq!(finished.len(), 3);
        assert_eq!(events.last().unwrap().event, "done");
        assert!(events.iter().filter(|e| e.event == "done").count() == 1);
        assert!(!events.iter().any(|e| e.event == "failed"));

        let names: Vec<&str> = started
            .iter()
            .map(|e| e.data["step"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["shorten", "think", "expand"]);
        assert_eq!(started[0].data["account"], cheap_acct);
        assert_eq!(started[0].data["model"], cheap_model);
        assert_eq!(started[0].data["instructions"], SHORTEN_INSTRUCTIONS);
        assert_eq!(started[0].data["input"], prompt);

        let shortened_text = finished[0].data["text"].as_str().unwrap();
        assert!(shortened_text.len() < prompt.len());
        assert!(finished[0].data["note"].is_null());

        assert_eq!(started[1].data["account"], smart_acct);
        assert_eq!(started[1].data["model"], smart_model);
        assert_eq!(started[1].data["instructions"], THINK_INSTRUCTIONS);
        assert_eq!(started[1].data["input"], shortened_text);

        let short_answer = finished[1].data["text"].as_str().unwrap();
        assert_eq!(started[2].data["account"], cheap_acct);
        assert_eq!(started[2].data["model"], cheap_model);
        assert_eq!(started[2].data["instructions"], EXPAND_INSTRUCTIONS);
        let expand_input = started[2].data["input"].as_str().unwrap();
        assert!(expand_input.contains(prompt));
        assert!(expand_input.contains(short_answer));

        // Ensure deltas appeared for each step in sequence.
        for step in ["shorten", "think", "expand"] {
            assert!(
                events
                    .iter()
                    .any(|e| e.event == "delta" && e.data["step"] == step)
            );
        }

        server.stop().await;
    }
}

#[tokio::test]
async fn kept_original_when_shorten_is_empty_equal_or_longer() {
    let prompt = "Ten bytes!";
    assert_eq!(prompt.len(), 10);

    for (case, step1) in [
        ("empty", json!({ "empty": true })),
        ("equal", json!({ "deltas": ["0123456789"] })),
        ("longer", json!({ "deltas": ["longer than ten bytes"] })),
    ] {
        let server = start_server(
            false,
            json!({
                "logged_in": true,
                "turns": [
                    step1,
                    { "deltas": ["expanded final answer"] }
                ]
            }),
            json!({ "logged_in": true }),
        )
        .await;
        let (cookie, csrf) = server.sign_in().await;
        let (status, _, _, events) = server
            .post_think(
                &cookie,
                &csrf,
                json!({
                    "prompt": prompt,
                    "cheap": { "account": "claude", "model": "haiku" },
                    "smart": { "account": "codex", "model": "gpt-6.3-astra" },
                }),
            )
            .await;
        assert_eq!(status, 200, "case {case}");
        let s1_done = events
            .iter()
            .find(|e| e.event == "step_done" && e.data["step"] == "shorten")
            .unwrap();
        assert_eq!(s1_done.data["note"], "kept_original", "case {case}");
        let s2_start = events
            .iter()
            .find(|e| e.event == "step_started" && e.data["step"] == "think")
            .unwrap();
        assert_eq!(s2_start.data["input"], prompt, "case {case}");
        assert_eq!(events.last().unwrap().event, "done", "case {case}");
        server.stop().await;
    }
}

#[tokio::test]
async fn limits_auth_local_only_and_concurrency() {
    // local_only blocks POST /think with 403.
    let blocked = start_server(
        true,
        json!({ "logged_in": true }),
        json!({ "logged_in": true }),
    )
    .await;
    let (bcookie, bcsrf) = blocked.sign_in().await;
    let (bstatus, _, _, _) = blocked
        .post_think(
            &bcookie,
            &bcsrf,
            json!({
                "prompt": "hello",
                "cheap": { "account": "claude", "model": "haiku" },
                "smart": { "account": "codex", "model": "gpt-6.3-astra" },
            }),
        )
        .await;
    assert_eq!(bstatus, 403);
    blocked.stop().await;

    // Limits + concurrency (max 2).
    let server = start_server(
        false,
        json!({
            "logged_in": true,
            "turn": { "delay_ms": 200, "deltas": ["a", "b"] }
        }),
        json!({ "logged_in": true }),
    )
    .await;
    let (cookie, csrf) = server.sign_in().await;
    let base_body = json!({
        "prompt": "   ",
        "cheap": { "account": "claude", "model": "haiku" },
        "smart": { "account": "codex", "model": "gpt-6.3-astra" },
    });

    // Unauthenticated & API key rejected.
    let mut unauth = LoopbackClient::send_with(
        &server.host,
        "POST",
        "/zipthink/v1/think",
        &[("content-type", "application/json")],
        base_body.to_string().as_bytes(),
    )
    .await
    .unwrap();
    assert_eq!(unauth.status(), 401);
    while unauth.chunk().await.unwrap().is_some() {}

    let mut api_key = LoopbackClient::send_with(
        &server.host,
        "POST",
        "/zipthink/v1/think",
        &[
            ("x-api-key", PROJECT_KEY),
            ("content-type", "application/json"),
        ],
        base_body.to_string().as_bytes(),
    )
    .await
    .unwrap();
    assert_eq!(api_key.status(), 401);
    while api_key.chunk().await.unwrap().is_some() {}

    // Empty prompt -> 400.
    let (empty_status, _, _, _) = server.post_think(&cookie, &csrf, base_body).await;
    assert_eq!(empty_status, 400);

    // >200,000 byte prompt -> 413.
    let big = "a".repeat(MAX_PROMPT_BYTES + 1);
    let (big_status, _, _, _) = server
        .post_think(
            &cookie,
            &csrf,
            json!({
                "prompt": big,
                "cheap": { "account": "claude", "model": "haiku" },
                "smart": { "account": "codex", "model": "gpt-6.3-astra" },
            }),
        )
        .await;
    assert_eq!(big_status, 413);

    // 3rd concurrent run -> 429.
    let run_body = json!({
        "prompt": "concurrency test prompt",
        "cheap": { "account": "claude", "model": "haiku" },
        "smart": { "account": "claude", "model": "opus" },
    })
    .to_string();
    let headers = [
        ("cookie", cookie.as_str()),
        ("origin", server.origin.as_str()),
        (CSRF_HEADER, csrf.as_str()),
        ("content-type", "application/json"),
    ];
    let mut c1 = LoopbackClient::send_with(
        &server.host,
        "POST",
        "/zipthink/v1/think",
        &headers,
        run_body.as_bytes(),
    )
    .await
    .unwrap();
    assert_eq!(c1.status(), 200);
    let mut c2 = LoopbackClient::send_with(
        &server.host,
        "POST",
        "/zipthink/v1/think",
        &headers,
        run_body.as_bytes(),
    )
    .await
    .unwrap();
    assert_eq!(c2.status(), 200);
    let mut c3 = LoopbackClient::send_with(
        &server.host,
        "POST",
        "/zipthink/v1/think",
        &headers,
        run_body.as_bytes(),
    )
    .await
    .unwrap();
    assert_eq!(c3.status(), 429);
    while c3.chunk().await.unwrap().is_some() {}
    while c1.chunk().await.unwrap().is_some() {}
    while c2.chunk().await.unwrap().is_some() {}

    server.stop().await;
}

#[tokio::test]
async fn failed_step_stops_pipeline_with_single_terminal_event() {
    let server = start_server(
        false,
        json!({ "logged_in": true }),
        json!({
            "logged_in": true,
            "turn": { "fail_code": "usageLimitExceeded", "fail_message": "limit" }
        }),
    )
    .await;
    let (cookie, csrf) = server.sign_in().await;
    let (status, _, _, events) = server
        .post_think(
            &cookie,
            &csrf,
            json!({
                "prompt": "please explain something in sufficient detail to shorten",
                "cheap": { "account": "claude", "model": "haiku" },
                "smart": { "account": "codex", "model": "gpt-6.3-astra" },
            }),
        )
        .await;
    assert_eq!(status, 200);
    assert!(
        events
            .iter()
            .any(|e| e.event == "step_done" && e.data["step"] == "shorten")
    );
    let failed: Vec<&SseEvent> = events.iter().filter(|e| e.event == "failed").collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].data["step"], "think");
    assert_eq!(failed[0].data["reason"], "usage_limit");
    assert!(!failed[0].data["message"].as_str().unwrap().is_empty());
    assert_eq!(events.last().unwrap().event, "failed");
    assert!(
        !events
            .iter()
            .any(|e| e.event == "step_started" && e.data["step"] == "expand")
    );
    server.stop().await;
}

#[tokio::test]
async fn disconnect_during_each_step_stops_claude_immediately() {
    for target_step in 0..3 {
        let mut turns = Vec::new();
        for idx in 0..3 {
            if idx == target_step {
                turns.push(json!({ "hang_ms": 60000 }));
            } else {
                turns.push(json!({ "deltas": ["short"] }));
            }
        }
        let server = start_server(
            false,
            json!({
                "logged_in": true,
                "pid_file": true,
                "spawn_sleeper": true,
                "record_turns": true,
                "turns": turns,
            }),
            json!({ "logged_in": true }),
        )
        .await;
        let (cookie, csrf) = server.sign_in().await;
        let body = json!({
            "prompt": "a prompt long enough to be shortened during step one",
            "cheap": { "account": "claude", "model": "haiku" },
            "smart": { "account": "claude", "model": "opus" },
        })
        .to_string();
        let headers = [
            ("cookie", cookie.as_str()),
            ("origin", server.origin.as_str()),
            (CSRF_HEADER, csrf.as_str()),
            ("content-type", "application/json"),
        ];
        let mut client = LoopbackClient::send_with(
            &server.host,
            "POST",
            "/zipthink/v1/think",
            &headers,
            body.as_bytes(),
        )
        .await
        .unwrap();
        assert_eq!(client.status(), 200);

        let expected_step_name = ["shorten", "think", "expand"][target_step];
        let mut buf = String::new();
        while !buf.contains(&format!("\"step\":\"{expected_step_name}\"")) {
            let chunk = within(client.chunk()).await.unwrap().expect("chunk");
            buf.push_str(&String::from_utf8_lossy(&chunk));
        }

        let claude_dir = server.dir.path().join("accounts/claude");
        let calls_path = claude_dir.join("turn_calls.json");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if calls_path.exists()
                && read_json(&calls_path).as_array().unwrap().len() == target_step + 1
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "step {target_step} did not spawn in time"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let child_pid = wait_for_pid_file(&claude_dir.join("turn.pid")).await;
        let sleeper_pid = wait_for_pid_file(&claude_dir.join("sleeper.pid")).await;

        // Disconnect the browser socket.
        drop(client);
        wait_for_pid_dead(child_pid).await;
        wait_for_pid_dead(sleeper_pid).await;

        tokio::time::sleep(Duration::from_millis(200)).await;
        let final_calls = read_json(&calls_path);
        assert_eq!(
            final_calls.as_array().unwrap().len(),
            target_step + 1,
            "no later step may start after disconnect in step {target_step}"
        );

        server.stop().await;
    }
}

#[tokio::test]
async fn disconnect_during_each_step_interrupts_codex_immediately() {
    for target_step in 0..3 {
        let mut turns = Vec::new();
        for idx in 0..3 {
            if idx == target_step {
                turns.push(json!({ "hang_until_interrupt": true }));
            } else {
                turns.push(json!({ "deltas": ["short"] }));
            }
        }
        let server = start_server(
            false,
            json!({ "logged_in": true }),
            json!({
                "logged_in": true,
                "record_turns": true,
                "turns": turns,
            }),
        )
        .await;
        let (cookie, csrf) = server.sign_in().await;
        let body = json!({
            "prompt": "a prompt long enough to be shortened during step one",
            "cheap": { "account": "codex", "model": "gpt-6-luna" },
            "smart": { "account": "codex", "model": "gpt-6.3-astra" },
        })
        .to_string();
        let headers = [
            ("cookie", cookie.as_str()),
            ("origin", server.origin.as_str()),
            (CSRF_HEADER, csrf.as_str()),
            ("content-type", "application/json"),
        ];
        let mut client = LoopbackClient::send_with(
            &server.host,
            "POST",
            "/zipthink/v1/think",
            &headers,
            body.as_bytes(),
        )
        .await
        .unwrap();
        assert_eq!(client.status(), 200);

        let mut buf = String::new();
        while !buf.contains("\"text\":\"working...\"") {
            let chunk = within(client.chunk()).await.unwrap().expect("chunk");
            buf.push_str(&String::from_utf8_lossy(&chunk));
        }

        // Disconnect the browser socket.
        drop(client);
        let codex_dir = server.dir.path().join("accounts/codex");
        wait_for_file(&codex_dir.join("interrupted_turns.json")).await;
        let interrupted = read_json(&codex_dir.join("interrupted_turns.json"));
        assert_eq!(interrupted.as_array().unwrap().len(), 1);

        tokio::time::sleep(Duration::from_millis(200)).await;
        let calls = read_json(&codex_dir.join("turn_calls.json"));
        assert_eq!(
            calls.as_array().unwrap().len(),
            target_step + 1,
            "no later step may start after disconnect in step {target_step}"
        );

        server.stop().await;
    }
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

#[tokio::test]
async fn planted_prompt_phrase_never_appears_in_logs_files_or_cmdline() {
    let canary = "PLANTED_PRIVACY_CANARY_982341";
    let prompt = format!("Explain carefully: {canary} and summarize the trade-offs.");
    let server = start_server(
        false,
        json!({
            "logged_in": true,
            "pid_file": true,
            "turn": { "delay_ms": 120, "deltas": ["clean-", "answer"] }
        }),
        json!({
            "logged_in": true,
            "pid_file": true,
            "turn": { "delay_ms": 120, "deltas": ["codex-", "answer"] }
        }),
    )
    .await;
    let (cookie, csrf) = server.sign_in().await;
    let body = json!({
        "prompt": prompt,
        "cheap": { "account": "claude", "model": "haiku" },
        "smart": { "account": "codex", "model": "gpt-6.3-astra" },
    })
    .to_string();
    let headers = [
        ("cookie", cookie.as_str()),
        ("origin", server.origin.as_str()),
        (CSRF_HEADER, csrf.as_str()),
        ("content-type", "application/json"),
    ];

    let mut client = LoopbackClient::send_with(
        &server.host,
        "POST",
        "/zipthink/v1/think",
        &headers,
        body.as_bytes(),
    )
    .await
    .unwrap();
    assert_eq!(client.status(), 200);

    let claude_pid = wait_for_pid_file(&server.dir.path().join("accounts/claude/turn.pid")).await;
    if let Ok(cmdline) = fs::read(format!("/proc/{claude_pid}/cmdline")) {
        let cmdline_str = String::from_utf8_lossy(&cmdline);
        assert!(
            !cmdline_str.contains(canary),
            "canary appeared in claude /proc/<pid>/cmdline"
        );
    }

    let mut buf = Vec::new();
    while let Some(chunk) = client.chunk().await.unwrap() {
        buf.extend(chunk);
    }
    let text = String::from_utf8_lossy(&buf);
    assert!(text.contains("event: done"));

    let codex_pid =
        wait_for_pid_file(&server.dir.path().join("accounts/codex/app_server.pid")).await;
    if let Ok(cmdline) = fs::read(format!("/proc/{codex_pid}/cmdline")) {
        let cmdline_str = String::from_utf8_lossy(&cmdline);
        assert!(
            !cmdline_str.contains(canary),
            "canary appeared in codex /proc/<pid>/cmdline"
        );
    }

    let log = server.log.lock().unwrap().clone();
    assert!(!log.contains(canary), "canary appeared in access log");
    assert!(
        !log.contains("codex-answer"),
        "answer appeared in access log"
    );

    let mut files = Vec::new();
    collect_files(server.dir.path(), &mut files);
    for file in files {
        let contents = fs::read(&file).unwrap_or_default();
        let text = String::from_utf8_lossy(&contents);
        assert!(
            !text.contains(canary),
            "canary appeared in data dir file {}",
            file.display()
        );
    }

    server.stop().await;
}

struct RemoteFixture {
    _dir: TempDir,
    issuer: Child,
    pin: String,
    origin: String,
    stop: Shutdown,
    client: Client,
    accounts: Accounts,
}

impl Drop for RemoteFixture {
    fn drop(&mut self) {
        self.stop.trigger();
        let _ = self.issuer.kill();
        let _ = self.issuer.wait();
    }
}

#[tokio::test]
async fn remote_mode_never_mounts_think_route() {
    let dir = TempDir::new().unwrap();
    let mut issuer = Command::new("node")
        .arg("tests/remote/issuer.mjs")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let line = BufReader::new(issuer.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let info: Value = serde_json::from_str(&line).unwrap();
    let ca = dir.path().join("issuer.pem");
    fs::write(&ca, info["cert"].as_str().unwrap()).unwrap();

    let mut pin_bytes = [0u8; 32];
    getrandom::fill(&mut pin_bytes).unwrap();
    let pin = pin_bytes.map(|b| format!("{b:02x}")).concat();
    let settings = HashMap::from([
        ("ZIPTHINK_OIDC_CA", ca.to_str().unwrap().to_owned()),
        (
            "ZIPTHINK_OIDC_ISSUER",
            info["issuer"].as_str().unwrap().to_owned(),
        ),
        ("ZIPTHINK_OIDC_CLIENT", "workspace".to_owned()),
        (
            "ZIPTHINK_PUBLIC_ORIGIN",
            "https://workspace.invalid".to_owned(),
        ),
        ("ZIPTHINK_ADMIN_SUBJECT", "owner".to_owned()),
        ("ZIPTHINK_TERMINATOR_PIN", pin.clone()),
    ]);

    let store = Arc::new(
        SqliteStore::open(&dir.path().join("data"), Arc::new(SystemClock::default()))
            .await
            .unwrap(),
    );
    let project = ProjectId::new("P").unwrap();
    let remote = Remote::open(project.clone(), store, &|k| {
        settings.get(k).cloned().map(Into::into)
    })
    .await
    .expect("open remote");

    let accounts = Accounts::new(AccountsConfig::from_env(
        dir.path().to_path_buf(),
        false,
        &|_| None,
    ));
    let auth = Arc::new(Authenticator::new(
        project,
        Arc::new(SystemClock::default()),
    ));
    let gateway = Gateway::new(auth)
        .remote(Some(remote))
        .local_browser_routes(think_routes(accounts.clone()));
    let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let origin = format!("http://{}", listener.addr());
    let stop = Shutdown::new();
    tokio::spawn(gateway.serve(listener, stop.clone()));

    let fixture = RemoteFixture {
        _dir: dir,
        issuer,
        pin,
        origin,
        stop,
        client: Client::builder()
            .redirect(redirect::Policy::none())
            .build()
            .unwrap(),
        accounts,
    };

    let start = fixture
        .client
        .get(format!("{}/zipthink/v1/oidc/login", fixture.origin))
        .header("host", "workspace.invalid")
        .header("x-zipthink-terminator", &fixture.pin)
        .send()
        .await
        .unwrap();
    let location = Url::parse(start.headers()["location"].to_str().unwrap()).unwrap();
    let args: HashMap<_, _> = location.query_pairs().collect();
    let start_cookie = start.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let callback = fixture
        .client
        .get(format!("{}/zipthink/v1/oidc/callback", fixture.origin))
        .header("host", "workspace.invalid")
        .header("x-zipthink-terminator", &fixture.pin)
        .header("cookie", start_cookie)
        .query(&[
            ("state", args["state"].to_string()),
            ("code", format!("valid.{}.owner", args["nonce"])),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(callback.status(), 303);
    let session_cookie = callback.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let session = fixture
        .client
        .get(format!("{}/zipthink/v1/session", fixture.origin))
        .header("host", "workspace.invalid")
        .header("x-zipthink-terminator", &fixture.pin)
        .header("cookie", &session_cookie)
        .send()
        .await
        .unwrap();
    let session_body: Value = serde_json::from_slice(&session.bytes().await.unwrap()).unwrap();
    let csrf = session_body["csrf_token"].as_str().unwrap();

    let think_post = fixture
        .client
        .post(format!("{}/zipthink/v1/think", fixture.origin))
        .header("host", "workspace.invalid")
        .header("x-zipthink-terminator", &fixture.pin)
        .header("cookie", &session_cookie)
        .header("origin", "https://workspace.invalid")
        .header(CSRF_HEADER, csrf)
        .header("content-type", "application/json")
        .body(
            json!({
                "prompt": "hello",
                "cheap": { "account": "claude", "model": "haiku" },
                "smart": { "account": "codex", "model": "gpt-6.3-astra" },
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(think_post.status(), 404);

    fixture.accounts.shutdown().await;
}
