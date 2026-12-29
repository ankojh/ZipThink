//! Server integration tests for `/zipthink/v1/accounts` over real sockets.

use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};

use openidconnect::reqwest::{Client, Url, redirect};
use serde_json::{Value, json};
use tempfile::TempDir;
use zipthink_accounts::{Accounts, AccountsConfig, CLAUDE_BIN_ENV, CODEX_BIN_ENV};
use zipthink_core::ProjectId;
use zipthink_server::{
    Authenticator, CSRF_HEADER, Gateway, Remote, Shutdown, SystemClock, accounts_routes, bind,
};
use zipthink_store::SqliteStore;
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const PROJECT_KEY: &str = "zt-accounts-project-key-0123456789";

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

struct Reply {
    status: u16,
    cache: Option<String>,
    cookie: Option<String>,
    text: String,
    body: Value,
}

struct Server {
    _dir: TempDir,
    host: String,
    origin: String,
    auth: Arc<Authenticator>,
    accounts: Accounts,
    log: Arc<Mutex<String>>,
    shutdown: Shutdown,
}

async fn start_server(local_only: bool, claude_cfg: Value, codex_cfg: Value) -> Server {
    let dir = TempDir::new().unwrap();
    let claude_dir = dir.path().join("accounts/claude");
    let codex_dir = dir.path().join("accounts/codex");
    write_fake_cfg(&claude_dir, claude_cfg);
    write_fake_cfg(&codex_dir, codex_cfg);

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
    let accounts = Accounts::new(config);

    let clock = Arc::new(FakeClock::new());
    let project = ProjectId::new("prj_accounts").unwrap();
    let auth = Authenticator::new(project, clock)
        .with_project_key(PROJECT_KEY)
        .unwrap();
    let auth = Arc::new(auth);

    let log = Arc::new(Mutex::new(String::new()));
    let lines = log.clone();
    let gateway = Gateway::new(auth.clone())
        .local_browser_routes(accounts_routes(accounts.clone()))
        .access_log(move |a| lines.lock().unwrap().push_str(&format!("{a:?}\n")));
    let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.addr();
    let shutdown = Shutdown::new();
    tokio::spawn(gateway.serve(listener, shutdown.clone()));

    Server {
        _dir: dir,
        host: addr.to_string(),
        origin: format!("http://{addr}"),
        auth,
        accounts,
        log,
        shutdown,
    }
}

impl Server {
    async fn send(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Reply {
        within(async {
            let mut client =
                LoopbackClient::send_with(&self.host, method, path, headers, body.as_bytes())
                    .await
                    .unwrap();
            let mut bytes = Vec::new();
            while let Some(chunk) = client.chunk().await.unwrap() {
                bytes.extend(chunk);
            }
            let text = String::from_utf8_lossy(&bytes).into_owned();
            Reply {
                status: client.status(),
                cache: client.header("cache-control").map(str::to_owned),
                cookie: client.header("set-cookie").map(str::to_owned),
                body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
                text,
            }
        })
        .await
    }

    async fn sign_in(&self) -> (String, String) {
        let code = self.auth.issue_code().unwrap();
        let headers = [("origin", self.origin.as_str())];
        let body = json!({ "code": code.expose() }).to_string();
        let reply = self
            .send("POST", "/zipthink/v1/session", &headers, &body)
            .await;
        assert_eq!(reply.status, 200);
        let pair = reply
            .cookie
            .as_deref()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let csrf = reply.body["csrf_token"].as_str().unwrap().to_owned();
        (pair, csrf)
    }

    async fn stop(self) {
        self.accounts.shutdown().await;
        self.shutdown.trigger();
    }
}

#[tokio::test]
async fn accounts_routes_enforce_auth_csrf_origin_and_full_flow() {
    let claude_email = "claude-secret-person@example.test";
    let claude_url = "https://platform.claude.com/oauth/authorize?secret=claude-url-secret";
    let good_code = "GOOD-CLAUDE-CODE-9876";
    let bad_code = "BAD-CLAUDE-CODE-1234";
    let codex_url = "https://auth.openai.com/codex/device?secret=codex-url-secret";
    let user_code = "ZXCV-9988";

    let server = start_server(
        false,
        json!({
            "logged_in": false,
            "email": claude_email,
            "login_url": claude_url,
            "expected_code": good_code,
        }),
        json!({
            "logged_in": false,
            "verification_url": codex_url,
            "user_code": user_code,
        }),
    )
    .await;

    // 1. Unauthenticated request -> 401.
    let unauth = server.send("GET", "/zipthink/v1/accounts", &[], "").await;
    assert_eq!(unauth.status, 401);

    // 2. Project API key rejected on browser-only account routes.
    let bearer = format!("Bearer {PROJECT_KEY}");
    for headers in [
        [("x-api-key", PROJECT_KEY)].as_slice(),
        &[("authorization", bearer.as_str())],
    ] {
        let reply = server
            .send("GET", "/zipthink/v1/accounts", headers, "")
            .await;
        assert_eq!(reply.status, 401);
        let write = server
            .send(
                "POST",
                "/zipthink/v1/accounts/claude/login",
                headers,
                r#"{"method":"browser"}"#,
            )
            .await;
        assert_eq!(write.status, 401);
    }

    // 3. Browser session GET -> 200 with Cache-Control: no-store.
    let (cookie, csrf) = server.sign_in().await;
    let read_headers = [("cookie", cookie.as_str())];
    let write_headers = [
        ("cookie", cookie.as_str()),
        ("origin", server.origin.as_str()),
        (CSRF_HEADER, csrf.as_str()),
        ("content-type", "application/json"),
    ];

    let list = server
        .send("GET", "/zipthink/v1/accounts", &read_headers, "")
        .await;
    assert_eq!(list.status, 200);
    assert_eq!(list.cache.as_deref(), Some("no-store"));
    assert_eq!(list.body["accounts"].as_array().unwrap().len(), 2);

    // 4. Write routes require CSRF and Origin.
    let no_csrf = [
        ("cookie", cookie.as_str()),
        ("origin", server.origin.as_str()),
        ("content-type", "application/json"),
    ];
    let no_origin = [
        ("cookie", cookie.as_str()),
        (CSRF_HEADER, csrf.as_str()),
        ("content-type", "application/json"),
    ];
    let bad_origin = [
        ("cookie", cookie.as_str()),
        ("origin", "http://evil.example"),
        (CSRF_HEADER, csrf.as_str()),
        ("content-type", "application/json"),
    ];
    for (method, path, body) in [
        (
            "POST",
            "/zipthink/v1/accounts/claude/login",
            r#"{"method":"browser"}"#,
        ),
        (
            "POST",
            "/zipthink/v1/accounts/claude/login/code",
            r#"{"login_id":"x","code":"y"}"#,
        ),
        ("DELETE", "/zipthink/v1/accounts/claude/login", ""),
        ("DELETE", "/zipthink/v1/accounts/claude", ""),
    ] {
        assert_eq!(
            server.send(method, path, &no_csrf, body).await.status,
            403,
            "missing csrf should fail for {method} {path}"
        );
        assert_eq!(
            server.send(method, path, &no_origin, body).await.status,
            403,
            "missing origin should fail for {method} {path}"
        );
        assert_eq!(
            server.send(method, path, &bad_origin, body).await.status,
            403,
            "bad origin should fail for {method} {path}"
        );
    }

    // 5. Unknown provider -> 404.
    let unknown = server
        .send(
            "POST",
            "/zipthink/v1/accounts/other/login",
            &write_headers,
            r#"{"method":"browser"}"#,
        )
        .await;
    assert_eq!(unknown.status, 404);

    // 6. Claude login -> wrong code returns 400 (NOT 401), session remains valid.
    let started = server
        .send(
            "POST",
            "/zipthink/v1/accounts/claude/login",
            &write_headers,
            r#"{"method":"browser"}"#,
        )
        .await;
    assert_eq!(started.status, 200);
    assert_eq!(started.cache.as_deref(), Some("no-store"));
    let login_id = started.body["login_id"].as_str().unwrap().to_owned();
    assert_eq!(started.body["url"].as_str(), Some(claude_url));

    let rejected = server
        .send(
            "POST",
            "/zipthink/v1/accounts/claude/login/code",
            &write_headers,
            &json!({ "login_id": login_id, "code": bad_code }).to_string(),
        )
        .await;
    assert_eq!(rejected.status, 400, "wrong code must return 400, not 401");
    assert_eq!(rejected.cache.as_deref(), Some("no-store"));
    assert!(!rejected.text.contains(bad_code));
    assert!(!rejected.text.contains(&login_id));
    assert!(!rejected.text.contains(claude_url));

    let still_signed_in = server
        .send("GET", "/zipthink/v1/accounts", &read_headers, "")
        .await;
    assert_eq!(still_signed_in.status, 200);

    // 7. Start login again -> cancel -> 204.
    let restarted = server
        .send(
            "POST",
            "/zipthink/v1/accounts/claude/login",
            &write_headers,
            r#"{"method":"browser"}"#,
        )
        .await;
    assert_eq!(restarted.status, 200);
    let cancelled = server
        .send(
            "DELETE",
            "/zipthink/v1/accounts/claude/login",
            &write_headers,
            "",
        )
        .await;
    assert_eq!(cancelled.status, 204);
    assert_eq!(cancelled.cache.as_deref(), Some("no-store"));

    // 8. Start login again -> good code -> signed_in -> logout.
    let final_start = server
        .send(
            "POST",
            "/zipthink/v1/accounts/claude/login",
            &write_headers,
            r#"{"method":"browser"}"#,
        )
        .await;
    assert_eq!(final_start.status, 200);
    let final_login_id = final_start.body["login_id"].as_str().unwrap().to_owned();
    let accepted = server
        .send(
            "POST",
            "/zipthink/v1/accounts/claude/login/code",
            &write_headers,
            &json!({ "login_id": final_login_id, "code": good_code }).to_string(),
        )
        .await;
    assert_eq!(accepted.status, 204);
    assert_eq!(accepted.cache.as_deref(), Some("no-store"));

    let connected = server
        .send("GET", "/zipthink/v1/accounts", &read_headers, "")
        .await;
    assert_eq!(connected.status, 200);
    let claude = connected.body["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "claude")
        .unwrap();
    assert_eq!(claude["state"], "signed_in");
    assert_eq!(claude["email"], claude_email);

    let logout = server
        .send("DELETE", "/zipthink/v1/accounts/claude", &write_headers, "")
        .await;
    assert_eq!(logout.status, 204);
    assert_eq!(logout.cache.as_deref(), Some("no-store"));

    // 9. Codex device code flow.
    let codex_start = server
        .send(
            "POST",
            "/zipthink/v1/accounts/codex/login",
            &write_headers,
            r#"{"method":"code"}"#,
        )
        .await;
    assert_eq!(codex_start.status, 200);
    assert_eq!(codex_start.body["url"], codex_url);
    assert_eq!(codex_start.body["user_code"], user_code);
    let codex_cancel = server
        .send(
            "DELETE",
            "/zipthink/v1/accounts/codex/login",
            &write_headers,
            "",
        )
        .await;
    assert_eq!(codex_cancel.status, 204);

    // 10. Access log contains no URL, code, email, or token.
    let log = server.log.lock().unwrap().clone();
    for secret in [
        claude_email,
        claude_url,
        good_code,
        bad_code,
        codex_url,
        user_code,
        &login_id,
        &final_login_id,
        &csrf,
        PROJECT_KEY,
    ] {
        assert!(
            !log.contains(secret),
            "sensitive value leaked into access log"
        );
    }

    server.stop().await;
}

#[tokio::test]
async fn local_only_returns_blocked_and_403() {
    let server = start_server(
        true,
        json!({ "logged_in": true }),
        json!({ "logged_in": true }),
    )
    .await;
    let (cookie, csrf) = server.sign_in().await;
    let read_headers = [("cookie", cookie.as_str())];
    let write_headers = [
        ("cookie", cookie.as_str()),
        ("origin", server.origin.as_str()),
        (CSRF_HEADER, csrf.as_str()),
        ("content-type", "application/json"),
    ];

    let list = server
        .send("GET", "/zipthink/v1/accounts", &read_headers, "")
        .await;
    assert_eq!(list.status, 200);
    assert_eq!(list.cache.as_deref(), Some("no-store"));
    let accounts = list.body["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 2);
    for acct in accounts {
        assert_eq!(acct["state"], "blocked");
    }

    let login = server
        .send(
            "POST",
            "/zipthink/v1/accounts/claude/login",
            &write_headers,
            r#"{"method":"browser"}"#,
        )
        .await;
    assert_eq!(login.status, 403);
    assert_eq!(login.cache.as_deref(), Some("no-store"));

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
async fn remote_mode_never_mounts_local_browser_account_routes() {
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
        .local_browser_routes(accounts_routes(accounts.clone()));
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

    // Sign in via mock OIDC as owner.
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

    let accounts_get = fixture
        .client
        .get(format!("{}/zipthink/v1/accounts", fixture.origin))
        .header("host", "workspace.invalid")
        .header("x-zipthink-terminator", &fixture.pin)
        .header("cookie", &session_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(accounts_get.status(), 404);

    let session = fixture
        .client
        .get(format!("{}/zipthink/v1/session", fixture.origin))
        .header("host", "workspace.invalid")
        .header("x-zipthink-terminator", &fixture.pin)
        .header("cookie", &session_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(session.status(), 200);
    let session_body: Value = serde_json::from_slice(&session.bytes().await.unwrap()).unwrap();
    let csrf = session_body["csrf_token"].as_str().unwrap();

    let login_post = fixture
        .client
        .post(format!(
            "{}/zipthink/v1/accounts/claude/login",
            fixture.origin
        ))
        .header("host", "workspace.invalid")
        .header("x-zipthink-terminator", &fixture.pin)
        .header("cookie", &session_cookie)
        .header("origin", "https://workspace.invalid")
        .header(CSRF_HEADER, csrf)
        .header("content-type", "application/json")
        .body(r#"{"method":"browser"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(login_post.status(), 404);

    fixture.accounts.shutdown().await;
}
