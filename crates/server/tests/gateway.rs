//! The loopback gateway over real sockets.

use std::{
    net::{SocketAddr, TcpListener},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use axum::{
    Router,
    routing::{get, post},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    task::JoinHandle,
};
use zipthink_core::ProjectId;
use zipthink_server::{Authenticator, Gateway, Identity, Shutdown, TRACE_HEADER, bind};
use zipthink_test_support::{FakeClock, LoopbackClient, within};

const KEY: &str = "zt-test-project-key-0123456789";

struct Server {
    addr: SocketAddr,
    host: String,
    origin: String,
    auth: Arc<Authenticator>,
    clock: FakeClock,
    /// Calls that reached a probe handler.
    calls: Arc<AtomicUsize>,
    log: Arc<Mutex<String>>,
    shutdown: Shutdown,
    task: JoinHandle<()>,
}

struct Reply {
    status: u16,
    trace: Option<String>,
    cookie: Option<String>,
    cache: Option<String>,
    cors: bool,
    body: Value,
}

/// A gateway with one probe route on each protected router.
async fn start(max_body: usize) -> Server {
    let clock = FakeClock::new();
    let project = ProjectId::new("prj_test").unwrap();
    let auth = Authenticator::new(project, Arc::new(clock.clone()));
    let auth = Arc::new(auth.with_project_key(KEY).unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let probe = move |identity: Identity| {
        counter.fetch_add(1, Ordering::SeqCst);
        async move { axum::Json(json!({ "project_id": identity.project })) }
    };
    let log = Arc::new(Mutex::new(String::new()));
    let lines = log.clone();
    let gateway = Gateway::new(auth.clone())
        .control_routes(Router::new().route("/probe", get(probe.clone()).post(probe.clone())))
        .native_routes(Router::new().route("/v1/probe", post(probe)))
        .max_request_bytes(max_body)
        .access_log(move |a| lines.lock().unwrap().push_str(&format!("{a:?}\n")));
    let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.addr();
    let shutdown = Shutdown::new();
    let task = tokio::spawn(gateway.serve(listener, shutdown.clone()));
    Server {
        addr,
        host: addr.to_string(),
        origin: format!("http://{addr}"),
        auth,
        clock,
        calls,
        log,
        shutdown,
        task,
    }
}

impl Server {
    async fn send(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Reply {
        within(async {
            let body = body.as_bytes();
            let mut client = LoopbackClient::send_with(&self.host, method, path, headers, body)
                .await
                .unwrap();
            let mut bytes = Vec::new();
            while let Some(chunk) = client.chunk().await.unwrap() {
                bytes.extend(chunk);
            }
            let header = |name| client.header(name).map(str::to_owned);
            Reply {
                status: client.status(),
                trace: header(TRACE_HEADER),
                cookie: header("set-cookie"),
                cache: header("cache-control"),
                cors: header("access-control-allow-origin").is_some(),
                body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            }
        })
        .await
    }

    async fn exchange(&self, code: &str) -> Reply {
        let origin = [("origin", self.origin.as_str())];
        let body = json!({ "code": code }).to_string();
        self.send("POST", "/zipthink/v1/session", &origin, &body)
            .await
    }

    /// The cookie pair and CSRF token of a new session.
    async fn sign_in(&self) -> (String, String) {
        let code = self.auth.issue_code().unwrap();
        let reply = self.exchange(code.expose()).await;
        assert_eq!(reply.status, 200);
        session(&reply)
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

fn session(reply: &Reply) -> (String, String) {
    let cookie = reply.cookie.as_deref().unwrap();
    let pair = cookie.split(';').next().unwrap();
    let csrf = reply.body["csrf_token"].as_str().unwrap();
    (pair.into(), csrf.into())
}

#[tokio::test]
async fn test_b01_1() {
    let server = start(1024).await;
    assert!(server.addr.ip().is_loopback() && server.addr.port() != 0);

    let health = server.send("GET", "/healthz", &[], "").await;
    assert_eq!(
        (health.status, health.body),
        (200, json!({ "status": "ok" }))
    );
    let ready = server.send("GET", "/readyz", &[], "").await;
    assert_eq!(ready.body, json!({ "status": "ready" }));
    assert!(health.trace.unwrap().starts_with("trc_") && !health.cors);

    for remote in ["0.0.0.0:0", "[::]:0", "192.0.2.1:0"] {
        let refused = bind(remote.parse().unwrap()).await.map(|l| l.addr());
        assert_eq!(
            refused.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }

    let key = [("x-api-key", KEY)];
    let large = "a".repeat(2048);
    let reply = server.send("POST", "/v1/probe", &key, &large).await;
    assert_eq!(reply.status, 413);
    assert_eq!(reply.body["error"]["code"], "too_large");
    assert_eq!(reply.body["error"]["trace_id"], reply.trace.unwrap());

    // The same limit holds without Content-Length.
    let chunked = format!(
        "POST /v1/probe HTTP/1.1\r\nhost: {}\r\nx-api-key: {KEY}\r\nconnection: close\r\n\
         transfer-encoding: chunked\r\n\r\n800\r\n{large}\r\n0\r\n\r\n",
        server.host
    );
    let mut stream = TcpStream::connect(server.addr).await.unwrap();
    stream.write_all(chunked.as_bytes()).await.unwrap();
    let mut answer = vec![0; 12];
    within(stream.read_exact(&mut answer)).await.unwrap();
    assert_eq!(answer, b"HTTP/1.1 413");
    assert_eq!(server.calls(), 0);

    let small = server.send("POST", "/v1/probe", &key, "{}").await;
    assert_eq!((small.status, server.calls()), (200, 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_b01_2() {
    let server = start(1024).await;
    let code = server.auth.issue_code().unwrap();
    let (a, b) = tokio::join!(
        server.exchange(code.expose()),
        server.exchange(code.expose())
    );
    let mut statuses = [a.status, b.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 401]);
    let winner = if a.status == 200 { a } else { b };
    assert_eq!(winner.cache.as_deref(), Some("no-store"));
    assert_eq!(winner.body["project_id"], "prj_test");
    let set = winner.cookie.as_deref().unwrap();
    for attribute in ["HttpOnly", "SameSite=Strict", "Path=/zipthink/v1"] {
        assert!(set.contains(attribute), "{attribute}");
    }

    let (cookie, csrf) = session(&winner);
    let signed = [("cookie", cookie.as_str())];
    let read = server.send("GET", "/zipthink/v1/probe", &signed, "").await;
    assert_eq!(read.body["project_id"], "prj_test");
    let write = [
        ("cookie", cookie.as_str()),
        ("origin", server.origin.as_str()),
        ("x-zipthink-csrf", csrf.as_str()),
    ];
    let gone = server
        .send("DELETE", "/zipthink/v1/session", &write, "")
        .await;
    assert_eq!(gone.status, 204);
    let replay = server.send("GET", "/zipthink/v1/probe", &signed, "").await;
    assert_eq!((replay.status, server.calls()), (401, 1));

    // Expired, and burned by repeated wrong guesses.
    let expired = server.auth.issue_code().unwrap();
    server.clock.advance_to(5 * 60 * 1000);
    assert_eq!(server.exchange(expired.expose()).await.status, 401);
    let guessed = server.auth.issue_code().unwrap();
    for _ in 0..5 {
        assert_eq!(server.exchange("00").await.status, 401);
    }
    assert_eq!(server.exchange(guessed.expose()).await.status, 401);

    // A session ends by time, too.
    let (cookie, _) = server.sign_in().await;
    let signed = [("cookie", cookie.as_str())];
    // Still valid after 6 days.
    server.clock.advance_to(6 * 24 * 60 * 60 * 1000);
    let live = server.send("GET", "/zipthink/v1/probe", &signed, "").await;
    assert_eq!((live.status, server.calls()), (200, 2));
    server
        .clock
        .advance_to(7 * 24 * 60 * 60 * 1000 + 5 * 60 * 1000);
    let stale = server.send("GET", "/zipthink/v1/probe", &signed, "").await;
    assert_eq!((stale.status, server.calls()), (401, 2));

    let log = server.log.lock().unwrap();
    assert!(log.contains("/zipthink/v1/session"));
    for secret in [code.expose(), expired.expose(), guessed.expose(), &csrf] {
        assert!(!log.contains(secret), "a secret reached the access log");
    }
}

#[tokio::test]
async fn test_b01_3() {
    let server = start(1024).await;
    let (cookie, csrf) = server.sign_in().await;
    let cookie = ("cookie", cookie.as_str());
    let csrf = ("x-zipthink-csrf", csrf.as_str());
    let origin = ("origin", server.origin.as_str());
    let probe = "/zipthink/v1/probe";

    let other_port = format!("http://127.0.0.1:{}", server.addr.port() ^ 1);
    for foreign in ["http://evil.example", &other_port, "null"] {
        let headers = [cookie, csrf, ("origin", foreign)];
        let reply = server.send("POST", probe, &headers, "{}").await;
        assert_eq!(reply.status, 403, "{foreign}");
        assert!(!reply.cors);
    }
    for headers in [
        vec![cookie, origin],
        vec![cookie, origin, ("x-zipthink-csrf", "wrong")],
        vec![cookie, csrf],
    ] {
        assert_eq!(server.send("POST", probe, &headers, "{}").await.status, 403);
    }
    let port = server.addr.port();
    for host in ["evil.example", "127.0.0.1", &format!("localhost:{port}")] {
        let headers = [cookie, ("host", host)];
        assert_eq!(server.send("GET", probe, &headers, "").await.status, 403);
    }

    let bearer = format!("Bearer {KEY}");
    let bearer = ("authorization", bearer.as_str());
    let key = ("x-api-key", KEY);
    let other = ("x-api-key", "zt-another-project-key-000000");
    for (path, headers, status) in [
        ("/v1/probe", vec![cookie, key], 400),
        (probe, vec![cookie, csrf, origin, bearer], 400),
        ("/v1/probe", vec![other, bearer], 401),
        ("/v1/probe", vec![other], 401),
        ("/v1/probe", vec![cookie], 401),
        (probe, vec![key], 401),
    ] {
        let reply = server.send("POST", path, &headers, "{}").await;
        assert_eq!(reply.status, status, "{path} {headers:?}");
        assert!(reply.trace.is_some());
    }
    assert_eq!(server.calls(), 0);
    let allowed = [cookie, csrf, origin];
    assert_eq!(server.send("POST", probe, &allowed, "{}").await.status, 200);
    for headers in [[bearer].as_slice(), &[key], &[key, bearer]] {
        let reply = server.send("POST", "/v1/probe", headers, "{}").await;
        assert_eq!(reply.status, 200);
    }

    for path in [
        "/v1/unknown",
        "/zipthink/v1/unknown",
        "/zipthink",
        "/healthz/x",
        "//v1/x",
    ] {
        let reply = server.send("GET", path, &[], "").await;
        assert_eq!(reply.status, 404, "{path}");
        assert_eq!(reply.body["error"]["code"], "not_found");
    }
    let wrong_method = server
        .send("PUT", "/zipthink/v1/session", &[origin], "")
        .await;
    assert_eq!(wrong_method.body["error"]["code"], "not_found");
    let page = server.send("GET", "/setup", &[], "").await;
    assert_eq!((page.status, page.body), (200, Value::Null));

    // An idle connection does not hold up the drain or the port.
    let _idle = TcpStream::connect(server.addr).await.unwrap();
    server.shutdown.trigger();
    tokio::time::timeout(std::time::Duration::from_secs(30), server.task)
        .await
        .unwrap()
        .unwrap();
    TcpListener::bind(server.addr).unwrap();
}

/// H01: only the cookie holder can read a session back with its CSRF token.
#[tokio::test]
async fn session_read_is_for_the_cookie_holder() {
    let server = start(1024).await;
    let (cookie, csrf) = server.sign_in().await;
    let path = "/zipthink/v1/session";
    let cookie = ("cookie", cookie.as_str());

    let own = [cookie, ("sec-fetch-site", "same-origin")];
    let read = server.send("GET", path, &own, "").await;
    assert_eq!(read.status, 200);
    assert_eq!(read.body["csrf_token"], csrf.as_str());
    assert_eq!(read.body["project_id"], "prj_test");
    assert_eq!(read.cache.as_deref(), Some("no-store"));
    assert!(!read.cors);

    let bearer = format!("Bearer {KEY}");
    let refused: [(&[(&str, &str)], u16); 5] = [
        (&[], 401),
        (&[("x-api-key", KEY), ("authorization", &bearer)], 401),
        (&[cookie, ("sec-fetch-site", "same-site")], 403),
        (&[cookie, ("sec-fetch-site", "cross-site")], 403),
        (&[cookie, ("origin", "http://127.0.0.1:1")], 403),
    ];
    for (headers, status) in refused {
        let reply = server.send("GET", path, headers, "").await;
        assert_eq!(reply.status, status, "{headers:?}");
        assert!(reply.body.get("csrf_token").is_none(), "{headers:?}");
    }

    server.clock.advance_to(8 * 24 * 60 * 60 * 1000);
    assert_eq!(server.send("GET", path, &own, "").await.status, 401);
    server.shutdown.trigger();
}
