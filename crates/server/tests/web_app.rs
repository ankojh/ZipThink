//! The web app and the connection setup routes, over real sockets.

use std::{
    ffi::OsString,
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

use serde_json::{Value, json};
use zipthink_core::{
    InstallationConfig, ProjectId,
    config::{EXAMPLE_CONFIG, builtin_registry},
};
use zipthink_server::{
    Authenticator, Gateway, Shutdown, SystemClock, asset_routes, bind, connection_routes,
};
use zipthink_test_support::{LoopbackClient, within};

const KEY: &str = "zt-test-project-key-0123456789";
const PROVIDER_KEY: &str = "sk-planted-fake-provider-key-7f3a";

struct Reply {
    status: u16,
    headers: Vec<Option<String>>,
    text: String,
}

async fn get(host: &str, path: &str, headers: &[(&str, &str)]) -> Reply {
    within(async {
        let mut client = LoopbackClient::send_with(host, "GET", path, headers, b"")
            .await
            .unwrap();
        let mut bytes = Vec::new();
        while let Some(chunk) = client.chunk().await.unwrap() {
            bytes.extend(chunk);
        }
        let names = [
            "content-type",
            "cache-control",
            "x-content-type-options",
            "content-security-policy",
            "set-cookie",
        ];
        Reply {
            status: client.status(),
            headers: names
                .map(|name| client.header(name).map(str::to_owned))
                .to_vec(),
            text: String::from_utf8_lossy(&bytes).into_owned(),
        }
    })
    .await
}

fn env(name: &str) -> Option<OsString> {
    (name == "OPENAI_API_KEY").then(|| PROVIDER_KEY.into())
}

struct Server {
    host: String,
    auth: Arc<Authenticator>,
    log: Arc<Mutex<String>>,
    shutdown: Shutdown,
}

async fn start(build: &Path) -> Server {
    let project = ProjectId::new("prj_test").unwrap();
    let auth = Authenticator::new(project, Arc::new(SystemClock::default()));
    let auth = Arc::new(auth.with_project_key(KEY).unwrap());
    let config = InstallationConfig::from_yaml(EXAMPLE_CONFIG.as_bytes()).unwrap();
    let routes = connection_routes(&config, &builtin_registry().unwrap(), &env, true);
    let log = Arc::new(Mutex::new(String::new()));
    let lines = log.clone();
    let gateway = Gateway::new(auth.clone())
        .control_routes(routes)
        .web_app(asset_routes(build))
        .access_log(move |a| lines.lock().unwrap().push_str(&format!("{a:?}\n")));
    let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let host = listener.addr().to_string();
    let shutdown = Shutdown::new();
    tokio::spawn(gateway.serve(listener, shutdown.clone()));
    Server {
        host,
        auth,
        log,
        shutdown,
    }
}

impl Server {
    async fn cookie(&self) -> String {
        let code = self.auth.issue_code().unwrap();
        let origin = format!("http://{}", self.host);
        let body = json!({ "code": code.expose() }).to_string();
        let headers = [("origin", origin.as_str())];
        let client = within(LoopbackClient::send_with(
            &self.host,
            "POST",
            "/zipthink/v1/session",
            &headers,
            body.as_bytes(),
        ))
        .await
        .unwrap();
        let cookie = client.header("set-cookie").unwrap();
        cookie.split(';').next().unwrap().to_owned()
    }
}

#[tokio::test]
async fn test_h01_1() {
    let directory = tempfile::tempdir().unwrap();
    let build = directory.path().join("dist");
    fs::create_dir_all(build.join("assets")).unwrap();
    fs::write(
        build.join("index.html"),
        "<!doctype html><title>shell</title>",
    )
    .unwrap();
    fs::write(build.join("assets/index-AbCd_123.js"), "export {};").unwrap();
    fs::write(directory.path().join("outside.txt"), "outside-the-build").unwrap();
    let server = start(&build).await;
    let mut seen = String::new();

    // A direct load, then a refresh.
    for path in [
        "/setup",
        "/setup",
        "/",
        "/advanced",
        "/sessions?cursor=1",
        "/experiments/x",
    ] {
        let page = get(&server.host, path, &[]).await;
        assert_eq!(page.status, 200, "{path}");
        assert!(page.text.contains("<title>shell</title>"), "{path}");
        assert_eq!(page.headers[0].as_deref(), Some("text/html; charset=utf-8"));
        assert_eq!(page.headers[1].as_deref(), Some("no-store"));
        assert_eq!(page.headers[2].as_deref(), Some("nosniff"));
        let policy = page.headers[3].clone().unwrap();
        assert!(policy.contains("script-src 'self';") && !policy.contains("unsafe"));
        seen.push_str(&page.text);
    }
    let script = get(&server.host, "/assets/index-AbCd_123.js", &[]).await;
    assert_eq!(script.status, 200);
    assert_eq!(
        script.headers[0].as_deref(),
        Some("text/javascript; charset=utf-8")
    );
    assert!(script.headers[1].as_ref().unwrap().contains("immutable"));

    let cookie = server.cookie().await;
    let signed_in = [("cookie", cookie.as_str())];
    for path in ["/zipthink/v1/missing", "/v1/missing", "/healthz/missing"] {
        let reply = get(&server.host, path, &signed_in).await;
        assert_eq!(reply.status, 404, "{path}");
        let body: Value = serde_json::from_str(&reply.text).unwrap();
        assert_eq!(body["error"]["code"], "not_found", "{path}");
    }
    for path in [
        "/../outside.txt",
        "/assets/../../outside.txt",
        "/assets/%2e%2e/%2e%2e/outside.txt",
        "/assets/..%2f..%2foutside.txt",
    ] {
        let reply = get(&server.host, path, &[]).await;
        assert!(!reply.text.contains("outside-the-build"), "{path}");
    }

    for path in ["/zipthink/v1/connections", "/zipthink/v1/capabilities"] {
        assert_eq!(get(&server.host, path, &[]).await.status, 401, "{path}");
        let reply = get(&server.host, path, &signed_in).await;
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(reply.headers[1].as_deref(), Some("no-store"));
        seen.push_str(&reply.text);
    }
    // The planted key was read: its variable counts as set, and only its name shows.
    assert!(seen.contains("OPENAI_API_KEY") && seen.contains("not_allowed_by_policy"));
    seen.push_str(&server.log.lock().unwrap());
    assert!(!seen.contains("sk-planted") && !seen.contains(PROVIDER_KEY));
    server.shutdown.trigger();

    // Without a build the pages say so and the API still answers.
    let bare = start(&directory.path().join("absent")).await;
    let page = get(&bare.host, "/setup", &[]).await;
    assert_eq!(page.status, 503);
    assert!(page.text.contains("not built"));
    assert_eq!(get(&bare.host, "/healthz", &[]).await.status, 200);
    let cookie = bare.cookie().await;
    let signed_in = [("cookie", cookie.as_str())];
    let reply = get(&bare.host, "/zipthink/v1/connections", &signed_in).await;
    assert_eq!(reply.status, 200);
    bare.shutdown.trigger();
}

#[tokio::test]
async fn session_lasts_seven_days() {
    let directory = tempfile::tempdir().unwrap();
    let build = directory.path().join("dist");
    fs::create_dir_all(&build).unwrap();
    fs::write(build.join("index.html"), "<!doctype html>").unwrap();
    let server = start(&build).await;

    let code = server.auth.issue_code().unwrap();
    let origin = format!("http://{}", server.host);
    let body = json!({ "code": code.expose() }).to_string();
    let headers = [("origin", origin.as_str())];
    let mut client = within(LoopbackClient::send_with(
        &server.host,
        "POST",
        "/zipthink/v1/session",
        &headers,
        body.as_bytes(),
    ))
    .await
    .unwrap();
    assert_eq!(client.status(), 200);
    assert!(
        client
            .header("set-cookie")
            .unwrap()
            .contains("Max-Age=604800")
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = within(client.chunk()).await.unwrap() {
        bytes.extend(chunk);
    }
    let answer: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(answer["expires_in_seconds"], 7 * 24 * 60 * 60);
    server.shutdown.trigger();
}
