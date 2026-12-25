use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc};

use sqlx::{Connection, SqliteConnection, migrate::Migrator, sqlite::SqliteConnectOptions};
use zipthink_core::{
    Admission, Admitted, AttemptId, AttemptState, Cursor, EndpointId, Event, EventKind,
    Fingerprint, IdempotencyKey, PageRequest, PrincipalId, ProjectId, RunId, RunStore, SessionId,
    Stage, StoreError, TaskId, TraceId,
};
use zipthink_store::{MIGRATOR, MemoryStore, OpenError, SqliteStore, sqlite::DATABASE_FILE};
use zipthink_test_support::FakeClock;

const KEY: &str = "client-key-7f3a";
const INPUT: &[u8] = b"prompt-marker-91be";

fn project(name: &str) -> ProjectId {
    ProjectId::new(name).unwrap()
}

fn attempt(name: &str) -> AttemptId {
    AttemptId::new(name).unwrap()
}

/// A run of a new task in session `s`.
fn admission(in_project: &str, run: &str) -> Admission {
    Admission {
        project_id: project(in_project),
        principal_id: PrincipalId::new("caller").unwrap(),
        session_id: Some(SessionId::new("s").unwrap()),
        task_id: TaskId::new(format!("task-{run}")).unwrap(),
        resumes_task: false,
        run_id: RunId::new(run).unwrap(),
        trace_id: TraceId::new(format!("trace-{run}")).unwrap(),
        endpoint: EndpointId::new("v1.messages").unwrap(),
        key: None,
        fingerprint: Fingerprint::of(&[INPUT]),
    }
}

fn event(of: &Admission, kind: EventKind) -> Event {
    Event {
        version: "1".into(),
        project_id: of.project_id.clone(),
        task_id: of.task_id.clone(),
        run_id: of.run_id.clone(),
        trace_id: of.trace_id.clone(),
        attempt_id: None,
        at_unix_ms: 1,
        stage: Stage::Dispatch,
        kind,
        reason_code: None,
        delivery: None,
        usage: None,
    }
}

/// A temporary directory that only this user can read, as the store requires.
fn private() -> tempfile::TempDir {
    let mode = fs::Permissions::from_mode(0o700);
    tempfile::Builder::new()
        .permissions(mode)
        .tempdir()
        .unwrap()
}

async fn open(directory: &Path) -> SqliteStore {
    SqliteStore::open(directory, Arc::new(FakeClock::new()))
        .await
        .unwrap()
}

async fn sql(store: &SqliteStore, statement: &'static str) -> Result<(), StoreError> {
    store
        .write(move |c| {
            Box::pin(async move {
                let done = sqlx::query(statement).execute(c).await;
                done.map(drop).map_err(zipthink_store::store_error)
            })
        })
        .await
}

async fn assert_sound(store: &SqliteStore) {
    let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(store.reader())
        .await
        .unwrap();
    assert_eq!(integrity, "ok");
    let broken = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(store.reader())
        .await
        .unwrap();
    assert!(broken.is_empty());
}

#[tokio::test]
async fn test_c01_1() {
    let directory = private();
    let store = open(directory.path()).await;
    let memory = MemoryStore::new(Arc::new(FakeClock::new()));
    for backend in [&store as &dyn RunStore, &memory] {
        // The same session, run and attempt IDs live side by side.
        for name in ["P", "Q"] {
            backend.admit(admission(name, "r")).await.unwrap();
            let made =
                backend.create_attempt(project(name), RunId::new("r").unwrap(), attempt("a"));
            made.await.unwrap();
        }
        let again = backend.create_attempt(project("P"), RunId::new("r").unwrap(), attempt("a"));
        assert_eq!(again.await, Err(StoreError::Conflict));
        let foreign = backend.run(project("Q"), RunId::new("only-p").unwrap());
        backend.admit(admission("P", "only-p")).await.unwrap();
        assert_eq!(foreign.await, Err(StoreError::NotFound));
    }

    // The schema itself refuses a reference across projects.
    sql(&store, "INSERT INTO sessions VALUES ('P', 'only-in-p', 0)")
        .await
        .unwrap();
    let task = |name| match name {
        "P" => "INSERT INTO tasks VALUES ('P', 't', 'only-in-p', 0)",
        _ => "INSERT INTO tasks VALUES ('Q', 't', 'only-in-p', 0)",
    };
    assert!(sql(&store, task("Q")).await.is_err());
    sql(&store, task("P")).await.unwrap();
    assert_sound(&store).await;
}

async fn races(store: Arc<dyn RunStore>) {
    let keyed = |run: &str| Admission {
        key: IdempotencyKey::new(KEY),
        ..admission("P", run)
    };
    let tasks: Vec<_> = (0..8)
        .map(|n| {
            let (store, submission) = (store.clone(), keyed(&format!("r{n}")));
            tokio::spawn(async move { store.admit(submission).await.unwrap() })
        })
        .collect();
    let mut answers = Vec::new();
    for task in tasks {
        answers.push(task.await.unwrap());
    }
    let new: Vec<_> = answers
        .iter()
        .filter_map(|a| match a {
            Admitted::New(run) => Some(run.clone()),
            Admitted::Existing(_) => None,
        })
        .collect();
    assert_eq!(new.len(), 1);
    let run = new[0].clone();
    let same = |a: &Admitted| matches!(a, Admitted::New(r) | Admitted::Existing(r) if *r == run);
    assert!(answers.iter().all(same));

    let changed = Admission {
        fingerprint: Fingerprint::of(&[b"other"]),
        ..keyed("r9")
    };
    assert_eq!(store.admit(changed).await, Err(StoreError::Conflict));

    let record = store.run(project("P"), run.clone()).await.unwrap();
    let first = Admission {
        task_id: record.task_id.clone(),
        trace_id: record.trace_id,
        run_id: run.clone(),
        ..admission("P", "r0")
    };
    let append = |kind| {
        let (store, event) = (store.clone(), event(&first, kind));
        tokio::spawn(async move { store.append(event).await.unwrap() })
    };
    let (a, b) = (append(EventKind::Admitted), append(EventKind::Failed));
    let mut numbers = [a.await.unwrap(), b.await.unwrap()];
    numbers.sort();
    assert_eq!(numbers, [1, 2]);
    let events = store
        .events(project("P"), run.clone(), 0, 10)
        .await
        .unwrap();
    assert_eq!(events.iter().map(|e| e.0).collect::<Vec<_>>(), [1, 2]);

    // A second run of the same task; an unknown task is refused.
    let resumed = Admission {
        task_id: record.task_id.clone(),
        resumes_task: true,
        ..admission("P", "resumed")
    };
    store.admit(resumed.clone()).await.unwrap();
    let elsewhere = Admission {
        project_id: project("Q"),
        ..resumed
    };
    assert_eq!(store.admit(elsewhere).await, Err(StoreError::NotFound));
    assert_eq!(
        store
            .tasks(project("P"), PageRequest::first(10))
            .await
            .unwrap()
            .len(),
        1
    );

    // Equal timestamps page by ID, newest first, without repeats.
    let newest = store
        .runs(project("P"), PageRequest::first(1))
        .await
        .unwrap();
    let next = PageRequest {
        after: Some(Cursor {
            created_at_unix_ms: newest[0].created_at_unix_ms,
            id: newest[0].id.as_str().into(),
        }),
        limit: 10,
    };
    let rest = store.runs(project("P"), next).await.unwrap();
    assert_eq!(rest.len(), 1);
    assert!(rest[0].id < newest[0].id);

    // A dispatch can be claimed once, and only along legal moves.
    let id = || attempt("a");
    store.create_attempt(project("P"), run, id()).await.unwrap();
    let to = |state| store.transition_attempt(project("P"), id(), state);
    assert_eq!(
        to(AttemptState::Unresolved).await,
        Err(StoreError::Conflict)
    );
    to(AttemptState::DispatchIntent).await.unwrap();
    assert_eq!(
        to(AttemptState::DispatchIntent).await,
        Err(StoreError::Conflict)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn test_c01_2() {
    let directory = private();
    let store = Arc::new(open(directory.path()).await);
    races(store.clone()).await;
    races(Arc::new(MemoryStore::new(Arc::new(FakeClock::new())))).await;

    // Neither the client's key nor its input reaches any file.
    for file in fs::read_dir(directory.path()).unwrap() {
        let bytes = fs::read(file.unwrap().path()).unwrap();
        for secret in [KEY.as_bytes(), INPUT] {
            assert!(!bytes.windows(secret.len()).any(|w| w == secret));
        }
    }
}

/// Builds the schema as it was after the first `version` migrations. Rows use
/// only 0001 columns, so later migrations must keep them valid.
async fn snapshot(directory: &Path, version: usize) {
    let options = SqliteConnectOptions::new()
        .filename(directory.join(DATABASE_FILE))
        .create_if_missing(true);
    let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
    let earlier = Migrator::with_migrations(MIGRATOR.migrations[..version].to_vec());
    earlier
        .run_direct(None, &mut connection, false)
        .await
        .unwrap();
    if version > 0 {
        sqlx::raw_sql(
            "INSERT INTO projects VALUES ('P', 0);
             INSERT INTO tasks VALUES ('P', 't', NULL, 0);
             INSERT INTO runs VALUES
                 ('P', 'r', 't', NULL, 'caller', 'trace', 'v1.messages', NULL, zeroblob(32), 0);
             INSERT INTO attempts VALUES ('P', 'a', 'r', 'dispatch_intent', 0, 0, 0);",
        )
        .execute(&mut connection)
        .await
        .unwrap();
    }
    connection.close().await.unwrap();
}

#[tokio::test]
async fn test_c01_3() {
    let root = private();
    let directory = root.path().join("data");
    let store = open(&directory).await;
    let run = admission("P", "r");
    store.admit(run.clone()).await.unwrap();
    for name in ["sent", "held"] {
        let made = store.create_attempt(project("P"), run.run_id.clone(), attempt(name));
        made.await.unwrap();
    }
    let dispatch =
        store.transition_attempt(project("P"), attempt("sent"), AttemptState::DispatchIntent);
    dispatch.await.unwrap();

    // A second opener gets nothing, and recovers nothing from the live one.
    let second = SqliteStore::open(&directory, Arc::new(FakeClock::new())).await;
    assert_eq!(second.err(), Some(OpenError::Locked));
    let live = store.attempt(project("P"), attempt("sent")).await.unwrap();
    assert_eq!(live.state, AttemptState::DispatchIntent);
    for (path, mode) in [("", 0o700), (DATABASE_FILE, 0o600)]
        .into_iter()
        .chain([("zipthink.db-wal", 0o600), ("zipthink.db-shm", 0o600)])
    {
        let found = fs::metadata(directory.join(path)).unwrap().permissions();
        assert_eq!(found.mode() & 0o777, mode, "{path}");
    }
    store.close().await;

    for recovered in [1, 0] {
        let store = open(&directory).await;
        assert_eq!(store.recovered(), recovered);
        let unresolved = store
            .unresolved_attempts(project("P"), PageRequest::first(10))
            .await
            .unwrap();
        assert_eq!(unresolved.len(), 1);
        assert_eq!(unresolved[0].id, attempt("sent"));
        assert!(unresolved[0].dispatched_at_unix_ms.is_some());
        let held = store.attempt(project("P"), attempt("held")).await.unwrap();
        assert_eq!(held.state, AttemptState::Reserved);
        let events = store.events(project("P"), run.run_id.clone(), 0, 10);
        assert!(events.await.unwrap().is_empty());
        store.close().await;
    }

    // A backup restores into an empty directory.
    let store = open(&directory).await;
    let copy = root.path().join("backup");
    store.backup(&copy).await.unwrap();
    store.close().await;
    let restored = private();
    fs::copy(&copy, restored.path().join(DATABASE_FILE)).unwrap();
    let store = open(restored.path()).await;
    assert_sound(&store).await;
    store.run(project("P"), run.run_id.clone()).await.unwrap();
    store.close().await;

    let link = root.path().join("link");
    std::os::unix::fs::symlink(&directory, &link).unwrap();
    let through_link = SqliteStore::open(&link, Arc::new(FakeClock::new())).await;
    assert_eq!(through_link.err(), Some(OpenError::Insecure));

    // Every earlier schema, from the empty one up, upgrades to the latest.
    let latest = MIGRATOR.migrations.len();
    for version in 0..=latest {
        let directory = private();
        snapshot(directory.path(), version).await;
        let store = open(directory.path()).await;
        let applied: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
            .fetch_one(store.reader())
            .await
            .unwrap();
        assert_eq!(applied, latest as i64);
        assert_eq!(store.recovered(), u64::from(version > 0));
        assert_sound(&store).await;
        store.close().await;
    }

    // Memory takes no path and leaves no file.
    let memory = MemoryStore::new(Arc::new(FakeClock::new()));
    memory.admit(run).await.unwrap();
    let here = fs::read_dir(".").unwrap();
    assert!(
        !here
            .flatten()
            .any(|f| f.file_name().to_string_lossy().starts_with("zipthink."))
    );
}

/// 0015 rebuilds the content table: what it held must survive, unreported as removed.
#[tokio::test]
async fn rebuilding_content_keeps_every_row() {
    let directory = private();
    snapshot(directory.path(), 14).await;
    let options = SqliteConnectOptions::new().filename(directory.path().join(DATABASE_FILE));
    let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
    let insert = "INSERT INTO content VALUES \
        ('P', 'r', 'request', 1, 'caller', 'rule', 'KEY', 5, 9, zeroblob(24), x'c0ffee')";
    sqlx::raw_sql(insert)
        .execute(&mut connection)
        .await
        .unwrap();
    connection.close().await.unwrap();
    open(directory.path()).await.close().await;

    let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
    let held = "SELECT stage || revision || owner_principal_id || expires_at || hex(sealed) \
        FROM content";
    let rows: Vec<String> = sqlx::query_scalar(held)
        .fetch_all(&mut connection)
        .await
        .unwrap();
    assert_eq!(rows, ["request1caller9C0FFEE"]);
    let removed = "SELECT count(*) FROM content_removed";
    let count = |query| sqlx::query_scalar::<_, i64>(query);
    assert_eq!(count(removed).fetch_one(&mut connection).await.unwrap(), 0);
    // The rebuilt table still notes what is deleted from it.
    sqlx::raw_sql("DELETE FROM content")
        .execute(&mut connection)
        .await
        .unwrap();
    assert_eq!(count(removed).fetch_one(&mut connection).await.unwrap(), 1);
    connection.close().await.unwrap();
}
