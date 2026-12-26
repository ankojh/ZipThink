//! Two projects in one store with their own sentinels, under no-storage,
//! metadata and capture, then with a missing key, a full disk, revoked access,
//! an interrupted purge and a tool call that may have happened. Sentinels are
//! searched for in the raw bytes of every file and in everything printed.

mod support;

use std::{fs, path::Path, process::Command};

use serde_json::{Value, json};
use support::{
    Gateway, column, database,
    remote::{LATER, Remote, Session, call, issuer, send_body},
    write_private,
};
use zipthink_test_support::within;

/// What one project must never leave in the clear.
struct Sentinels {
    project: &'static str,
    source: &'static str,
    credential: &'static str,
    result: &'static str,
}

const A: Sentinels = Sentinels {
    project: "project-a",
    source: "srcA-4b1d9e77c0",
    credential: "keyA-9f02ac3155e1b8c4",
    result: "outA-6e8a0d2f44",
};
const B: Sentinels = Sentinels {
    project: "project-b",
    source: "srcB-a37c5510de",
    credential: "keyB-1c6fe0b98274da0f",
    result: "outB-d0942b7ea1",
};

/// Every file under `directory` except the settings, which name no sentinel.
fn files(directory: &Path) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            // A temporary file may go while we look.
            if let Ok(bytes) = fs::read(&path) {
                found.push((path.display().to_string(), bytes));
            }
        }
    }
    found
}

fn assert_clean(what: &str, directory: &Path, printed: &str) {
    let mut all = files(directory);
    all.push(("process output".into(), printed.as_bytes().to_vec()));
    for (name, bytes) in &all {
        for s in [&A, &B] {
            for sentinel in [s.source, s.credential, s.result] {
                let found = bytes
                    .windows(sentinel.len())
                    .any(|w| w == sentinel.as_bytes());
                assert!(!found, "{what}: {sentinel} is in {name}");
            }
        }
    }
}

/// One installation: two projects' settings beside one data directory, and a
/// temporary directory for the processes inside the searched tree.
struct Site {
    root: tempfile::TempDir,
    remote: Remote,
    _issuer_files: tempfile::TempDir,
}

impl Site {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("tmp")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let remote = issuer(outside.path());
        Self {
            root,
            remote,
            _issuer_files: outside,
        }
    }

    fn settings(
        &self,
        of: &Sentinels,
        upstream: &str,
        edits: &[(&str, &str)],
    ) -> std::path::PathBuf {
        let mut text = support::settings(upstream).replacen(
            "project: mock-project",
            &format!("project: {}", of.project),
            1,
        );
        for (from, to) in edits {
            assert!(text.contains(from), "the example lacks {from:?}");
            text = text.replacen(from, to, 1);
        }
        let path = self.root.path().join(format!("{}.yaml", of.project));
        write_private(&path, &text);
        path
    }

    fn env(&self, of: &Sentinels) -> Vec<(String, String)> {
        let mut env = self.remote.env.clone();
        env.push(("ZIPTHINK_API_KEY".into(), of.credential.into()));
        let tmp = self.root.path().join("tmp").display().to_string();
        env.push(("TMPDIR".into(), tmp));
        env
    }

    fn start(&self, of: &Sentinels, config: &Path) -> Gateway {
        Gateway::start(config, &self.env(of))
    }

    /// Signs in as the administrator, who grants themself content access, and
    /// issues a service token.
    async fn admin<'a>(&'a self, addr: &str) -> (Session<'a>, String) {
        let pin = &self.remote.pin;
        let owner = Session::sign_in(addr, pin).await;
        owner.access("owner", false, true).await;
        let owner = Session::sign_in(addr, pin).await;
        let token = owner.access("worker", true, false).await;
        (owner, token["secret"].as_str().unwrap().to_owned())
    }
}

const CAPTURE: [(&str, &str); 2] = [
    ("capture_content: false", "capture_content: true"),
    ("# capture_key_env:", "capture_key_env:"),
];

/// J04.2: no sentinel is left in the clear; no-storage leaves nothing durable;
/// a missing key or a full disk changes no mode; revoked or deleted content
/// stops a paged read and stays gone through an interrupted purge; an uncertain
/// tool call is never replayed.
#[tokio::test(flavor = "multi_thread")]
async fn test_j04_2() {
    two_projects_under_capture().await;
    metadata_and_no_storage().await;
    a_full_disk().await;
    an_uncertain_tool_call().await;
}

async fn two_projects_under_capture() {
    let site = Site::new();
    let pin = site.remote.pin.clone();
    let (mock_a, _script_a) = support::mock(support::answer(A.result)).await;
    let (mock_b, _script_b) = support::mock(support::answer(B.result)).await;
    let a = site.settings(&A, &mock_a.addr().to_string(), &CAPTURE);
    let b = site.settings(&B, &mock_b.addr().to_string(), &CAPTURE);
    let mut printed = String::new();

    // Without the key, capture does not start as anything else.
    for (name, key) in [
        ("ZIPTHINK_CAPTURE_KEY", None),
        ("ZIPTHINK_CAPTURE_KEY", Some("zz")),
    ] {
        let mut env = site.env(&A);
        env.retain(|(n, _)| n != name);
        env.extend(key.map(|k| (name.to_owned(), k.to_owned())));
        let out = support::run(&["serve"], &a, &env);
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!out.status.success() && said.contains("storage"), "{said}");
        assert!(!database(&a).exists(), "a database without the key");
        printed.push_str(&said);
    }

    let gateway = site.start(&A, &a);
    let (owner, token_a) = site.admin(&gateway.addr).await;
    let (status, trace_a) = call(&gateway.addr, &pin, &token_a, A.source).await;
    assert_eq!(status, 200);
    let (status, text) = owner.content(&trace_a).await;
    assert!(status == 200 && text.contains(A.source), "{status}");
    assert_clean("capture, running", site.root.path(), &gateway.output());
    printed.push_str(&gateway.output());
    drop(gateway);

    // The other project, in the same database, reads nothing of the first.
    let gateway = site.start(&B, &b);
    let (owner, token_b) = site.admin(&gateway.addr).await;
    assert_eq!(owner.content(&trace_a).await.0, 404);
    assert_eq!(call(&gateway.addr, &pin, &token_a, "x").await.0, 401);

    // A body of several pages, read by a member whose access then ends.
    let long = format!("{} {}", B.source, "line of source\n".repeat(3000));
    let (status, trace_b) = send_body(
        &gateway.addr,
        &pin,
        &token_b,
        &support::request(&long, false),
    )
    .await;
    assert_eq!(status, 200);
    owner.change("reader", false, "reviewer", true, LATER).await;
    let reader = Session::sign_in_as(&gateway.addr, &pin, "reader").await;
    let first = format!("/traces/{trace_b}/content?stage=request");
    let next = |page: &Value| format!("{first}&cursor={}", page["next_cursor"].as_str().unwrap());
    let (status, page) = reader.send("GET", &first, &[], "").await;
    assert_eq!(status, 200);
    let second = next(&page);
    assert_eq!(reader.send("GET", &second, &[], "").await.0, 200);
    owner.change("reader", false, "reviewer", true, 0).await;
    let (status, denied) = reader.send("GET", &second, &[], "").await;
    assert_eq!(status, 401, "a revoked member read a page");
    assert!(!denied.to_string().contains("line of source"));

    // The content itself is deleted during another paged read.
    let (status, page) = owner.send("GET", &first, &[], "").await;
    assert_eq!(status, 200);
    let gone = format!("/traces/{trace_b}/content");
    let (status, deletion) = owner.write("DELETE", &gone, "").await;
    assert_eq!(status, 200);
    assert!(
        deletion["cleanup_pending"].as_u64().unwrap() > 0,
        "{deletion}"
    );
    assert_eq!(owner.send("GET", &next(&page), &[], "").await.0, 404);
    printed.push_str(&gateway.output());
    drop(gateway);

    // The purge is cut short: the next start gets stuck removing the first
    // object, and is killed there.
    let db = database(&a);
    let left = "SELECT CAST(COUNT(*) AS TEXT) FROM content_purges";
    assert_ne!(column(&db, left).await, ["0"]);
    support::block_writes(&db, "BEFORE DELETE ON content").await;
    // A local start: a remote one would itself wait for the stuck write.
    let mut local = site.env(&B);
    local.retain(|(n, _)| n == "ZIPTHINK_CAPTURE_KEY" || n == "ZIPTHINK_API_KEY" || n == "TMPDIR");
    let gateway = Gateway::start(&b, &local);
    support::stuck_in_a_write(&db).await;
    printed.push_str(&gateway.output());
    drop(gateway);
    support::unblock_writes(&db).await;
    assert_ne!(
        column(&db, left).await,
        ["0"],
        "the purge was not interrupted"
    );

    let gateway = site.start(&B, &b);
    let (owner, _) = site.admin(&gateway.addr).await;
    assert_eq!(owner.content(&trace_b).await.0, 404);
    within(async {
        while column(&db, left).await != ["0"] {
            tokio::task::yield_now().await;
        }
    })
    .await;
    printed.push_str(&gateway.output());
    drop(gateway);

    // A changed key is refused: nothing is written under it.
    let mut env = site.env(&A);
    env.retain(|(n, _)| n != "ZIPTHINK_CAPTURE_KEY");
    env.push(("ZIPTHINK_CAPTURE_KEY".into(), "1b".repeat(32)));
    let out = support::run(&["serve"], &a, &env);
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        !out.status.success() && said.contains("content key"),
        "{said}"
    );
    printed.push_str(&said);

    let backup = site.root.path().join("backup.db");
    let out = support::run(
        &["backup", "--to", backup.to_str().unwrap()],
        &a,
        &site.env(&A),
    );
    assert!(out.status.success(), "{out:?}");
    printed.push_str(&String::from_utf8_lossy(&out.stdout));
    printed.push_str(&String::from_utf8_lossy(&out.stderr));
    assert_clean("capture", site.root.path(), &printed);
}

async fn metadata_and_no_storage() {
    for storage in ["metadata", "none"] {
        let site = Site::new();
        let (mock, script) = support::mock(support::answer(A.result)).await;
        let chosen = format!("storage: {storage}");
        let edits = [("storage: metadata", chosen.as_str())];
        let config = site.settings(&A, &mock.addr().to_string(), &edits);
        // Local mode: the project key is the native credential.
        let env = [("ZIPTHINK_API_KEY".to_owned(), A.credential.to_owned())];
        let gateway = Gateway::start(&config, &env);
        let headers = [
            ("x-api-key", A.credential),
            ("content-type", "application/json"),
            ("anthropic-version", "2023-06-01"),
        ];
        let body = support::request(A.source, false);
        let reply = within(support::send(
            &gateway.addr,
            "POST",
            "/v1/messages",
            &headers,
            &body,
        ))
        .await;
        if storage == "metadata" {
            assert!(
                reply.status == 200 && reply.body.contains(A.result),
                "{reply:?}"
            );
            assert!(
                !column(&database(&config), "SELECT id FROM runs")
                    .await
                    .is_empty()
            );
        } else {
            // With no ledger a priced call is refused before it is sent.
            assert_ne!(reply.status, 200, "{reply:?}");
            assert_eq!(script.sends(), 0);
            assert!(!database(&config).exists(), "no-storage made a database");
        }
        assert_clean(storage, site.root.path(), &gateway.output());
        let printed = gateway.output();
        drop(gateway);
        assert_clean(storage, site.root.path(), &printed);
    }
}

/// The child may not grow any file past a limit a little above the database,
/// which is what a full disk looks like to it. Nothing real is filled.
async fn a_full_disk() {
    let site = Site::new();
    let pin = site.remote.pin.clone();
    let (mock, script) = support::mock(support::answer(A.result)).await;
    let config = site.settings(&A, &mock.addr().to_string(), &CAPTURE);
    let gateway = site.start(&A, &config);
    let (_, token) = site.admin(&gateway.addr).await;
    drop(gateway);

    let db = database(&config);
    // `ulimit -f` counts 512-byte blocks in `sh`.
    let blocks = (fs::metadata(&db).unwrap().len() + 256 * 1024) / 512;
    let serve = support::command(&["serve"], &config, &site.env(&A));
    let mut limited = Command::new("sh");
    limited
        .env_clear()
        .envs(serve.get_envs().filter_map(|(k, v)| Some((k, v?))))
        .args(["-c", "trap '' XFSZ; ulimit -f \"$0\"; exec \"$@\""])
        .arg(blocks.to_string())
        .arg(serve.get_program())
        .args(serve.get_args());
    let gateway = Gateway::spawn(limited);
    let text = format!("{} {}", A.source, "x".repeat(40 * 1024));
    let body = support::request(&text, false);
    let mut refused = 0;
    for _ in 0..40 {
        let sent = script.sends();
        let (status, _) = send_body(&gateway.addr, &pin, &token, &body).await;
        if status != 200 {
            refused += 1;
            if refused > 1 {
                // Still failing: nothing goes to the provider unrecorded.
                assert_eq!(script.sends(), sent, "sent without a record");
                break;
            }
        }
    }
    assert!(refused > 1, "the limit was never reached");
    assert_clean("full disk", site.root.path(), &gateway.output());
    let printed = gateway.output();
    drop(gateway);
    assert_clean("full disk", site.root.path(), &printed);
    assert_eq!(column(&db, "PRAGMA integrity_check").await, ["ok"]);

    // With room again it is the same store, still capturing.
    let gateway = site.start(&A, &config);
    let (owner, token) = site.admin(&gateway.addr).await;
    let (status, trace) = call(&gateway.addr, &pin, &token, A.source).await;
    assert_eq!(status, 200);
    assert_eq!(owner.content(&trace).await.0, 200);
    let printed = gateway.output();
    drop(gateway);
    assert_clean("after a full disk", site.root.path(), &printed);
}

/// The connection drops inside a tool call: whether the client acted on it is
/// unknown, so it is neither retried nor replayed.
async fn an_uncertain_tool_call() {
    let start = json!({"type": "message_start", "message": {"id": "msg_tool", "type": "message",
        "role": "assistant", "model": "mock-small", "content": [], "stop_reason": null,
        "usage": {"input_tokens": 10, "output_tokens": 1}}});
    let tool = json!({"type": "content_block_start", "index": 0, "content_block":
        {"type": "tool_use", "id": "toolu_j04", "name": "deploy", "input": {}}});
    let event = |name: &str, data: &Value| format!("event: {name}\ndata: {data}\n\n");
    let (mock, script) = support::mock(json!({"response": {
        "headers": {"content-type": "text/event-stream"},
        "chunks": [{"text": event("message_start", &start)},
                   {"text": event("content_block_start", &tool)}],
        "disconnect_at": 2
    }}))
    .await;
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.yaml");
    write_private(&config, &support::settings(&mock.addr().to_string()));
    let gateway = Gateway::start(&config, &[]);
    let body = json!({"model": "mock-small", "max_tokens": 64, "stream": true,
        "tools": [{"name": "deploy", "input_schema": {"type": "object"}}],
        "messages": [{"role": "user", "content": "deploy it"}]})
    .to_string();
    let headers = support::NATIVE_HEADERS;
    let reply = within(support::send(
        &gateway.addr,
        "POST",
        "/v1/messages",
        &headers,
        &body,
    ))
    .await;
    assert!(
        reply.body.contains("toolu_j04") && !reply.complete,
        "{reply:?}"
    );
    assert_eq!(script.sends(), 1);
    drop(gateway);
    for _ in 0..2 {
        drop(Gateway::start(&config, &[]));
        assert_eq!(script.sends(), 1, "the tool call was replayed");
        let db = database(&config);
        assert_eq!(
            column(&db, "SELECT state FROM attempts").await,
            ["unresolved"]
        );
    }
}
