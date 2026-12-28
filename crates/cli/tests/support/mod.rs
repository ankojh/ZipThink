//! The built `zipthink` binary as a child process on a temporary directory,
//! against mocks on loopback. Only children started here are ever killed.

#![allow(dead_code)] // Each test file uses its own part.

pub mod remote;

use std::{
    fs,
    io::{BufRead, BufReader, Read},
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteConnectOptions};
use zipthink_core::config::EXAMPLE_CONFIG;
use zipthink_fixtures::{MockServer, Scenario, Script, SystemClock};
use zipthink_test_support::LoopbackClient;

/// The project key of every gateway here.
pub const KEY: &str = "zipthink-local-test-key";

/// The example settings with a mock provider at `upstream`, a free port and
/// room to spend the mock's synthetic rates.
pub fn settings(upstream: &str) -> String {
    let mock = format!("provider: mock\n    base_url: \"http://{upstream}\"\n");
    let edits = [
        ("127.0.0.1:8787", "127.0.0.1:0"),
        ("provider: mock\n", mock.as_str()),
        ("project_limit_usd: \"0.00\"", "project_limit_usd: \"1\""),
        ("max_spend_usd: \"0.00\"", "max_spend_usd: \"1\""),
    ];
    let mut text = EXAMPLE_CONFIG.to_owned();
    for (from, to) in edits {
        assert!(text.contains(from), "the example lacks {from:?}");
        text = text.replacen(from, to, 1);
    }
    text
}

pub fn write_private(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// A mock provider answering every request as `response` says: a `response` or
/// a `fault` of a scenario step.
pub async fn mock(response: serde_json::Value) -> (MockServer, Arc<Script>) {
    let mut step = serde_json::json!({"id": "s", "method": "POST", "path": "/v1/responses"});
    for (name, value) in response.as_object().unwrap() {
        step[name] = value.clone();
    }
    serve_steps(serde_json::json!({
        "version": 1, "name": "j04", "repeat": true, "steps": [step]
    }))
    .await
}

/// A mock provider answering these steps in order, once each.
pub async fn mock_steps(steps: Vec<serde_json::Value>) -> (MockServer, Arc<Script>) {
    serve_steps(serde_json::json!({"version": 1, "name": "j04", "steps": steps})).await
}

async fn serve_steps(scenario: serde_json::Value) -> (MockServer, Arc<Script>) {
    let scenario: Scenario = serde_json::from_value(scenario).unwrap();
    let script = Script::new(scenario).unwrap();
    let address = SocketAddr::from(([127, 0, 0, 1], 0));
    let server = MockServer::bind(script.clone(), Arc::new(SystemClock::default()), address)
        .await
        .unwrap();
    (server, script)
}

/// A complete answer whose text is `text`.
pub fn answer(text: &str) -> serde_json::Value {
    let body = serde_json::json!({
        "id": "resp_j04", "object": "response", "model": "mock-small", "status": "completed",
        "output": [{"type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": text}]}],
        "usage": {"input_tokens": 10, "output_tokens": 5}
    })
    .to_string();
    serde_json::json!({"response": {
        "headers": {"content-type": "application/json"}, "chunks": [{"text": body}]
    }})
}

/// The binary with a clean environment.
pub fn command(args: &[&str], config: &Path, env: &[(String, String)]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zipthink"));
    command
        .env_clear()
        .env("ZIPTHINK_API_KEY", KEY)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .args(args)
        .arg("--config")
        .arg(config)
        .stdin(Stdio::null());
    command
}

pub fn run(args: &[&str], config: &Path, env: &[(String, String)]) -> Output {
    command(args, config, env).output().unwrap()
}

/// A running `zipthink serve`, killed when dropped.
pub struct Gateway {
    child: Child,
    pub addr: String,
    output: Arc<Mutex<Vec<u8>>>,
}

fn collect(mut from: impl Read + Send + 'static, into: Arc<Mutex<Vec<u8>>>) {
    thread::spawn(move || {
        let mut piece = [0; 4096];
        while let Ok(read @ 1..) = from.read(&mut piece) {
            into.lock().unwrap().extend_from_slice(&piece[..read]);
        }
    });
}

impl Gateway {
    pub fn start(config: &Path, env: &[(String, String)]) -> Self {
        Self::spawn(command(&["serve"], config, env))
    }

    /// Starts a prepared `serve` and waits for the line naming its address.
    pub fn spawn(mut command: Command) -> Self {
        let child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = Arc::new(Mutex::new(Vec::new()));
        let mut gateway = Self {
            child,
            addr: String::new(),
            output: output.clone(),
        };
        collect(gateway.child.stderr.take().unwrap(), output.clone());
        let mut lines = BufReader::new(gateway.child.stdout.take().unwrap());
        loop {
            let mut line = String::new();
            let read = lines.read_line(&mut line).unwrap();
            output.lock().unwrap().extend_from_slice(line.as_bytes());
            if read == 0 {
                // Give the other stream a moment to be read before reporting it.
                let _ = gateway.child.wait();
                thread::sleep(Duration::from_millis(100));
                panic!("serve did not start: {}", gateway.output());
            }
            if let Some(rest) = line.strip_prefix("zipthink serving http://") {
                gateway.addr = rest.split_whitespace().next().unwrap().to_owned();
                break;
            }
        }
        collect(lines, output);
        gateway
    }

    /// Everything the process has printed on either stream.
    pub fn output(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    /// Ends this child without any chance to finish its work.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.kill();
    }
}

/// What one request got back.
#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub body: String,
    /// The body reached its proper end.
    pub complete: bool,
}

pub async fn read(client: &mut LoopbackClient) -> Reply {
    let mut bytes = Vec::new();
    let complete = loop {
        match client.chunk().await {
            Ok(Some(chunk)) => bytes.extend_from_slice(&chunk),
            Ok(None) => break true,
            Err(_) => break false,
        }
    };
    Reply {
        status: client.status(),
        body: String::from_utf8_lossy(&bytes).into_owned(),
        complete,
    }
}

pub async fn send(
    addr: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Reply {
    let mut client = LoopbackClient::send_with(addr, method, path, headers, body.as_bytes())
        .await
        .unwrap();
    read(&mut client).await
}

pub const NATIVE_HEADERS: [(&str, &str); 2] =
    [("x-api-key", KEY), ("content-type", "application/json")];

pub fn request(text: &str, stream: bool) -> String {
    serde_json::json!({
        "model": "mock-small", "max_output_tokens": 64, "store": false,
        "stream": stream, "input": [{"role": "user", "content": text}]
    })
    .to_string()
}

pub fn database(config: &Path) -> PathBuf {
    config.parent().unwrap().join("data/zipthink.db")
}

pub async fn connect(database: &Path) -> SqliteConnection {
    let options = SqliteConnectOptions::new()
        .filename(database)
        .busy_timeout(Duration::from_secs(5));
    SqliteConnection::connect_with(&options).await.unwrap()
}

/// The first column of every row, as text.
pub async fn column(database: &Path, sql: &'static str) -> Vec<String> {
    let mut connection = connect(database).await;
    let rows = sqlx::query(sql).fetch_all(&mut connection).await.unwrap();
    connection.close().await.unwrap();
    rows.iter().map(|row| row.get::<String, _>(0)).collect()
}

/// Returns once some other process has held the database's write lock without a
/// break for half a second: longer than any write of ours, so it is stuck.
pub async fn stuck_in_a_write(database: &Path) {
    let options = SqliteConnectOptions::new()
        .filename(database)
        .busy_timeout(Duration::ZERO);
    let mut probe = SqliteConnection::connect_with(&options).await.unwrap();
    let start = Instant::now();
    let mut since = None;
    loop {
        match sqlx::raw_sql("BEGIN IMMEDIATE; ROLLBACK")
            .execute(&mut probe)
            .await
        {
            Ok(_) => since = None,
            Err(_) => {
                let since = since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_millis(500) {
                    break;
                }
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "the barrier was not reached"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    probe.close().await.unwrap();
}

/// Adds a trigger to the test's own database whose query never ends: whoever
/// does the write it names stays inside that transaction until killed.
pub async fn block_writes(database: &Path, place: &str) {
    let text = format!(
        "CREATE VIEW j04_endless AS WITH RECURSIVE r(x) AS \
         (SELECT 1 UNION ALL SELECT x + 1 FROM r) SELECT x FROM r; \
         CREATE TRIGGER j04_barrier {place} BEGIN SELECT count(*) FROM j04_endless; END"
    );
    let mut connection = connect(database).await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(text))
        .execute(&mut connection)
        .await
        .unwrap();
    connection.close().await.unwrap();
}

pub async fn unblock_writes(database: &Path) {
    let mut connection = connect(database).await;
    sqlx::raw_sql("DROP TRIGGER j04_barrier; DROP VIEW j04_endless")
        .execute(&mut connection)
        .await
        .unwrap();
    connection.close().await.unwrap();
}
