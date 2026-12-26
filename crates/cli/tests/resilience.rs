//! A process killed at each barrier of `tests/resilience/matrix.json`, then
//! restarted on the same store. The mock's count of received calls is the proof
//! that nothing is sent again.
//!
//! A provider barrier is a mock that stops answering. A write barrier is a
//! trigger, added to the test's own database, whose query never ends: the
//! gateway stays inside that transaction until it is killed. Nothing in the
//! shipped binary knows about either.

mod support;

use std::{path::Path, process::Stdio};

use serde::Deserialize;
use serde_json::{Value, json};
use support::{Gateway, KEY, NATIVE_HEADERS, column, connect, database, request};
use zipthink_test_support::{LoopbackClient, within};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Matrix {
    cases: Vec<FaultCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FaultCase {
    barrier: String,
    mode: Mode,
    request: String,
    /// The status the client had seen when the process died.
    client_status: Option<u16>,
    /// Calls the provider may have received, before and after the restart.
    max_sends: u64,
    /// Attempt states after the restart.
    terminal_states: Vec<String>,
    /// Reservation states after the restart.
    expected_holds: Vec<String>,
    /// Ledger journal entries after the restart.
    residue: Vec<String>,
    restart_check: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    /// The `response` or `fault` of the mock's step.
    Provider(Value),
    /// Where the trigger that never returns goes.
    Write(String),
}

const ENDLESS: &str = "CREATE VIEW j04_endless AS WITH RECURSIVE r(x) AS \
    (SELECT 1 UNION ALL SELECT x + 1 FROM r) SELECT x FROM r";

async fn sql(database: &Path, text: String) {
    let mut connection = connect(database).await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(text))
        .execute(&mut connection)
        .await
        .unwrap();
}

async fn run_case(case: &FaultCase) {
    let name = &case.barrier;
    let response = match &case.mode {
        Mode::Provider(response) => response.clone(),
        Mode::Write(_) => support::answer("Done."),
    };
    let (provider, script) = support::mock(response).await;
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.yaml");
    support::write_private(&config, &support::settings(&provider.addr().to_string()));
    let mut gateway = Gateway::start(&config, &[]);
    let db = database(&config);

    // A policy is imported before the barrier is set; activating it is the request.
    let mut revision = String::new();
    if case.request == "policy" {
        let file = root.path().join("policy.json");
        std::fs::write(&file, json!({"version": 1, "mode": "observe"}).to_string()).unwrap();
        let file = file.to_str().unwrap();
        let args = ["policy", "import", "build", file, "--listen", &gateway.addr];
        let out = support::run(&args, &config, &[]);
        let text = String::from_utf8(out.stdout).unwrap();
        revision = text.split_whitespace().nth(1).expect(&text).to_owned();
    }
    if let Mode::Write(place) = &case.mode {
        let trigger = format!(
            "{ENDLESS}; CREATE TRIGGER j04_barrier {place} \
             BEGIN SELECT count(*) FROM j04_endless; END"
        );
        sql(&db, trigger).await;
    }

    let mut client = None;
    let mut activation = None;
    let task = if case.request == "policy" {
        let args = ["policy", "activate", "build", &revision, "--listen", &gateway.addr];
        let mut command = support::command(&args, &config, &[]);
        activation = Some(command.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
        None
    } else {
        let addr = gateway.addr.clone();
        let body = request("Why did the build fail?", case.request == "stream");
        Some(tokio::spawn(async move {
            let path = "/v1/messages";
            LoopbackClient::send_with(&addr, "POST", path, &NATIVE_HEADERS, body.as_bytes()).await
        }))
    };

    // Wait until the process is at the barrier.
    if matches!(case.mode, Mode::Write(_)) {
        support::stuck_in_a_write(&db).await;
    } else {
        within(async {
            while script.sends() < 1 {
                tokio::task::yield_now().await;
            }
        })
        .await;
    }
    let mut seen = String::new();
    if case.client_status.is_some() {
        let task = task.expect("a native request");
        let mut answered = within(task).await.unwrap().unwrap();
        if name == "before_final_event" {
            // The first event is in the client's hands before the process dies.
            while !seen.contains("message_start") {
                let chunk = within(answered.chunk()).await.unwrap().unwrap();
                seen.push_str(&String::from_utf8_lossy(&chunk));
            }
        }
        client = Some(answered);
    } else if let Some(task) = task {
        assert!(!task.is_finished(), "{name}: answered before the barrier");
        gateway.kill();
        let ended = within(task).await.unwrap();
        assert!(ended.is_err(), "{name}: an answer arrived");
    }
    gateway.kill();
    if let Some(mut activation) = activation {
        assert!(!activation.wait().unwrap().success(), "{name}: activation succeeded");
    }
    if let Some(mut client) = client {
        assert_eq!(Some(client.status()), case.client_status, "{name}");
        let reply = within(support::read(&mut client)).await;
        seen.push_str(&reply.body);
        assert!(seen.matches("msg_j04").count() <= 1, "{name}: {seen}");
        if case.request == "stream" {
            assert!(!seen.contains("message_stop"), "{name}: {seen}");
        }
    }

    if matches!(case.mode, Mode::Write(_)) {
        sql(&db, "DROP TRIGGER j04_barrier; DROP VIEW j04_endless".into()).await;
    }
    let sends = script.sends();
    assert_eq!(sends, case.max_sends, "{name}");

    // Restart twice on the same store: recovery is stable and sends nothing.
    for _ in 0..2 {
        let restarted = Gateway::start(&config, &[]);
        drop(restarted);
        assert_eq!(script.sends(), sends, "{name}: a restart sent a call");
        let attempts = column(&db, "SELECT state FROM attempts ORDER BY id").await;
        assert_eq!(attempts, case.terminal_states, "{name}: {}", case.restart_check);
        let holds = column(&db, "SELECT DISTINCT state FROM reservations ORDER BY state").await;
        assert_eq!(holds, case.expected_holds, "{name}: {}", case.restart_check);
        let journal = column(&db, "SELECT kind FROM ledger_journal ORDER BY seq").await;
        assert_eq!(journal, case.residue, "{name}: {}", case.restart_check);
        // The budget holds exactly what is still held.
        let adrift = column(
            &db,
            "SELECT scope_kind FROM budgets b WHERE held <> (SELECT COALESCE(SUM(amount), 0) \
             FROM reservations r WHERE r.project_id = b.project_id AND \
             r.scope_kind = b.scope_kind AND r.scope_id = b.scope_id AND r.state = 'held')",
        )
        .await;
        assert_eq!(adrift, Vec::<String>::new(), "{name}");
        if case.request == "policy" {
            let active = column(&db, "SELECT revision FROM policy_active").await;
            let audited = column(&db, "SELECT action FROM policy_events").await;
            assert_eq!((active.len(), audited.len()), (0, 0), "{name}");
        }
    }

    // The restarted gateway still serves a new request, as one new call.
    if case.request != "policy" && matches!(case.mode, Mode::Write(_)) {
        let restarted = Gateway::start(&config, &[]);
        let body = request("And now?", false);
        let reply =
            within(support::send(&restarted.addr, "POST", "/v1/messages", &NATIVE_HEADERS, &body))
                .await;
        assert_eq!(reply.status, 200, "{name}: {}", reply.body);
        assert_eq!(script.sends(), sends + 1, "{name}");
        assert!(!restarted.output().contains(KEY), "{name}");
    }
}

/// J04.1: block at each barrier, kill only the test process and restart on its
/// store. Unsent holds are released with evidence, sent attempts stay
/// unresolved, and a committed response never gets a replacement.
#[tokio::test(flavor = "multi_thread")]
async fn test_j04_1() {
    let matrix = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/resilience/matrix.json");
    let matrix: Matrix = serde_json::from_slice(&std::fs::read(matrix).unwrap()).unwrap();
    let covered: Vec<&str> = matrix.cases.iter().map(|c| c.barrier.as_str()).collect();
    for barrier in [
        "before_reserve",
        "after_durable_dispatch",
        "before_first_byte",
        "before_final_event",
        "during_settlement",
        "during_policy_update",
    ] {
        assert!(covered.contains(&barrier), "the matrix lacks {barrier}");
    }
    for case in &matrix.cases {
        run_case(case).await;
    }
}
