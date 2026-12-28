use openidconnect::reqwest::{Client, RequestBuilder, Response, Url, redirect};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::Arc,
};
use zipthink_core::{ProjectId, StoreError};
use zipthink_server::{Authenticator, Gateway, Remote, Shutdown, SystemClock, bind, trace_routes};
use zipthink_store::{SqliteStore, store_error};

struct Fixture {
    _dir: tempfile::TempDir,
    issuer: Child,
    settings: HashMap<&'static str, String>,
    store: Arc<SqliteStore>,
    origin: String,
    stop: Shutdown,
    client: Client,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.trigger();
        let _ = self.issuer.kill();
        let _ = self.issuer.wait();
    }
}
impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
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
        std::fs::write(&ca, info["cert"].as_str().unwrap()).unwrap();
        let store = SqliteStore::open(&dir.path().join("data"), Arc::new(SystemClock::default()))
            .await
            .unwrap();
        Self {
            _dir: dir,
            issuer,
            settings: HashMap::from([
                ("ZIPTHINK_OIDC_CA", ca.to_str().unwrap().into()),
                (
                    "ZIPTHINK_OIDC_ISSUER",
                    info["issuer"].as_str().unwrap().into(),
                ),
                ("ZIPTHINK_OIDC_CLIENT", "workspace".into()),
                ("ZIPTHINK_PUBLIC_ORIGIN", "https://workspace.invalid".into()),
                ("ZIPTHINK_ADMIN_SUBJECT", "owner".into()),
                ("ZIPTHINK_TERMINATOR_PIN", {
                    let mut bytes = [0_u8; 32];
                    getrandom::fill(&mut bytes).unwrap();
                    bytes.map(|b| format!("{b:02x}")).concat()
                }),
            ]),
            store: Arc::new(store),
            origin: String::new(),
            stop: Shutdown::new(),
            client: Client::builder()
                .redirect(redirect::Policy::none())
                .build()
                .unwrap(),
        }
    }

    async fn start(&mut self, missing: &str) -> bool {
        let project = ProjectId::new("P").unwrap();
        let Some(remote) = Remote::open(project.clone(), self.store.clone(), &|k| {
            self.settings
                .get(k)
                .filter(|_| k != missing)
                .map(Into::into)
        })
        .await
        else {
            return false;
        };
        let clock = Arc::new(SystemClock::default());
        let gateway = Gateway::new(Arc::new(Authenticator::new(project, clock.clone())))
            .remote(Some(remote))
            .control_routes(trace_routes(Some(self.store.clone()), clock).unwrap())
            .control_routes(axum::Router::new().route(
                "/traces/{id}/content",
                axum::routing::get(|| async { "private" }),
            ))
            .native_routes(
                axum::Router::new()
                    .route("/v1/responses", axum::routing::post(|| async { "sent" })),
            );
        let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        self.origin = format!("http://{}", listener.addr());
        tokio::spawn(gateway.serve(listener, self.stop.clone()));
        true
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.client
            .get(format!("{}/zipthink/v1{path}", self.origin))
            .header("host", "workspace.invalid")
            .header(
                "x-zipthink-terminator",
                &self.settings["ZIPTHINK_TERMINATOR_PIN"],
            )
    }
    async fn login(&self, fault: &str, subject: &str) -> Response {
        let start = self.get("/oidc/login").send().await.unwrap();
        let location = Url::parse(start.headers()["location"].to_str().unwrap()).unwrap();
        let args: HashMap<_, _> = location.query_pairs().collect();
        self.get("/oidc/callback")
            .header("cookie", cookie(&start))
            .query(&[
                ("state", args["state"].to_string()),
                ("code", format!("{fault}.{}.{subject}", args["nonce"])),
            ])
            .send()
            .await
            .unwrap()
    }
    async fn change(&self, cookie: &str, change: Value) -> Response {
        let session = self
            .get("/session")
            .header("cookie", cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(session.status(), 200);
        let value: Value = serde_json::from_slice(&session.bytes().await.unwrap()).unwrap();
        self.client
            .post(format!("{}/zipthink/v1/access", self.origin))
            .header("host", "workspace.invalid")
            .header(
                "x-zipthink-terminator",
                &self.settings["ZIPTHINK_TERMINATOR_PIN"],
            )
            .header("cookie", cookie)
            .header("origin", &self.settings["ZIPTHINK_PUBLIC_ORIGIN"])
            .header("x-zipthink-csrf", value["csrf_token"].as_str().unwrap())
            .header("content-type", "application/json")
            .body(change.to_string())
            .send()
            .await
            .unwrap()
    }
}
fn cookie(response: &Response) -> &str {
    response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
}

#[tokio::test]
async fn test_j01_1() {
    let mut f = Fixture::new().await;
    for setting in f.settings.keys().copied().collect::<Vec<_>>() {
        if setting != "ZIPTHINK_OIDC_CA" {
            assert!(!f.start(setting).await);
            assert!(f.origin.is_empty());
        }
    }
    let pin = f
        .settings
        .insert("ZIPTHINK_TERMINATOR_PIN", "invalid".into())
        .unwrap();
    assert!(!f.start("").await);
    f.settings.insert("ZIPTHINK_TERMINATOR_PIN", pin);
    assert!(f.start("").await);
    for fault in ["issuer", "audience", "expired"] {
        let response = f.login(fault, "owner").await;
        assert_eq!(response.status(), 401);
        assert!(!response.headers().contains_key("set-cookie"));
        let trace = response.headers()["x-zipthink-trace-id"]
            .to_str()
            .unwrap()
            .to_owned();
        let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(body["error"]["trace_id"], trace);
    }
    assert_eq!(
        f.get("/session")
            .header("x-forwarded-user", "owner")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(f.login("valid", "owner").await.status(), 303);
}

#[tokio::test]
async fn test_j01_2() {
    let mut f = Fixture::new().await;
    assert!(f.start("").await);
    f.store
        .write(|c| {
            Box::pin(async move {
                sqlx::raw_sql(
                    "INSERT INTO projects VALUES ('P',1),('Q',1); INSERT INTO sessions \
                     VALUES('P','mine',1),('Q','theirs',1); INSERT INTO tasks \
                     VALUES('P','shared','mine',1),('Q','shared','theirs',1);",
                )
                .execute(c)
                .await
                .map_err(store_error)?;
                Ok::<_, StoreError>(())
            })
        })
        .await
        .unwrap();
    let admin = f.login("valid", "owner").await;
    let grant = |subject: &str, service: bool| json!({"subject":subject,"service":service,"role":if service{"operator"}else{subject},"expires":4102444800_i64,"content":false});
    for role in ["viewer", "reviewer", "operator"] {
        assert_eq!(
            f.change(cookie(&admin), grant(role, false)).await.status(),
            200
        );
    }
    let viewer = f.login("valid", "viewer").await;
    let tasks = f
        .get("/tasks")
        .header("cookie", cookie(&viewer))
        .header("x-zipthink-project", "Q")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(tasks.contains("shared") && tasks.contains("mine") && !tasks.contains("theirs"));
    let reviewer = f.login("valid", "reviewer").await;
    assert_eq!(
        f.get("/traces/shared/content")
            .header("cookie", cookie(&reviewer))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let operator = f.login("valid", "operator").await;
    assert_eq!(
        f.change(cookie(&operator), grant("viewer", false))
            .await
            .status(),
        403
    );
    let issued = f.change(cookie(&admin), grant("worker", true)).await;
    let result: Value = serde_json::from_slice(&issued.bytes().await.unwrap()).unwrap();
    let send = || {
        f.client
            .post(format!("{}/v1/responses", f.origin))
            .header("host", "workspace.invalid")
            .header(
                "x-zipthink-terminator",
                &f.settings["ZIPTHINK_TERMINATOR_PIN"],
            )
            .bearer_auth(result["secret"].as_str().unwrap())
            .send()
    };
    assert_eq!(send().await.unwrap().status(), 200);
    f.store
        .write(|c| {
            Box::pin(async move {
                sqlx::query("UPDATE workspace_access SET expires=unixepoch()-1 WHERE service=1")
                    .execute(c)
                    .await
                    .map_err(store_error)?;
                Ok::<_, StoreError>(())
            })
        })
        .await
        .unwrap();
    assert_eq!(send().await.unwrap().status(), 401);

    // Renewing one's own admin grant must acknowledge the write, then require login.
    let mut renewal = grant("owner", false);
    renewal["role"] = json!("admin");
    let reply = f.change(cookie(&admin), renewal).await;
    assert_eq!(reply.status(), 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.bytes().await.unwrap()).unwrap(),
        json!({"secret":null})
    );
    assert_eq!(
        f.get("/session")
            .header("cookie", cookie(&admin))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(f.login("valid", "owner").await.status(), 303);
}
