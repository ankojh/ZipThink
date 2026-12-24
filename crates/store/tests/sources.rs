//! Retained sources: a later turn of the same session, and nothing else.

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use zipthink_context::CallerStore;
use zipthink_core::{
    Admission, BoxFuture, ByteRange, CallerRecord, CallerSources, EndpointId, Fingerprint,
    NewSource, PartialPolicy, PolicyV1, PrincipalId, ProjectId, PutError, Resolve, RunId, RunStore,
    Scope, SessionId, SourceCaller, SourceHandle, SourceLimits, SourceMapping, SourceStore, TaskId,
    TraceId, Unavailable, compile_policy, policy::Alias, run::Operation,
};
use zipthink_store::{
    CaptureSettings, ContentError, ContentStore, KeyLookup, Persistence, SessionSources,
    SqliteStore, resolve,
};
use zipthink_test_support::{FakeClock, drive};

const KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
const TEXT: &str = "MARK_ORIGINAL failing test output";

fn policy(yaml: &str) -> PolicyV1 {
    let layer = PartialPolicy::from_yaml(format!("version: 1\n{yaml}").as_bytes()).unwrap();
    let none = PartialPolicy::default();
    let compiled = compile_policy(&layer, &none, &none, &none).unwrap();
    compiled.policy().clone()
}

/// Retention on and capture off.
fn retaining() -> PolicyV1 {
    policy("privacy:\n  source_retention: session\n  allowed_connections: [main]\n")
}

fn settings() -> CaptureSettings {
    let keys: KeyLookup = Arc::new(|_| Some(OsString::from(KEY)));
    CaptureSettings {
        key_ref: "CONTENT_KEY".into(),
        keys,
        ttl: Duration::from_millis(1000),
        secrets: vec!["SERVERKEY-abc".into()],
    }
}

fn caller(session: &str, run: &str, policy: &PolicyV1) -> SourceCaller {
    let scope = Scope {
        principal: PrincipalId::new("prn_a").unwrap(),
        project: ProjectId::new("prj_a").unwrap(),
        operations: BTreeSet::from([Operation::Run, Operation::DeleteContent]),
    };
    let session = Some(SessionId::new(session).unwrap());
    let run = RunId::new(run).unwrap();
    SourceCaller::new(scope, session, run, Duration::from_secs(60)).with_retention(policy)
}

async fn admit(store: &dyn RunStore, run: &str) {
    let scope = caller("ses_a", run, &retaining()).scope;
    store
        .admit(Admission {
            project_id: scope.project,
            principal_id: scope.principal,
            session_id: Some(SessionId::new("ses_a").unwrap()),
            task_id: TaskId::new(format!("task_{run}")).unwrap(),
            resumes_task: false,
            run_id: RunId::new(run).unwrap(),
            trace_id: TraceId::new(format!("trc_{run}")).unwrap(),
            endpoint: EndpointId::new("messages").unwrap(),
            key: None,
            fingerprint: Fingerprint::of(&[run.as_bytes()]),
        })
        .await
        .unwrap();
}

async fn open(
    policy: &PolicyV1,
    directory: &Path,
    clock: &FakeClock,
) -> (Arc<SqliteStore>, Arc<ContentStore>) {
    let clock = Arc::new(clock.clone());
    match resolve(policy, directory, None, clock).await.unwrap() {
        Persistence::Metadata(store, content) => (store, content),
        _ => panic!("expected metadata"),
    }
}

async fn session_store(content: &Arc<ContentStore>) -> SessionSources {
    let limits = SourceLimits::default();
    SessionSources::open(content.clone(), &retaining(), settings(), limits)
        .await
        .unwrap()
}

fn mapping(text: &str) -> SourceMapping {
    SourceMapping {
        source: "run_1/messages/0/content".into(),
        revision: 0,
        ranges: vec![ByteRange::new(0, text.len() as u64)],
    }
}

async fn put(
    store: &dyn SourceStore,
    caller: &SourceCaller,
    text: &str,
) -> Result<SourceHandle, PutError> {
    let allowed = mapping(text);
    let destinations = BTreeSet::from([Alias::new("main").unwrap()]);
    let source = NewSource {
        allowed: &allowed,
        text,
        destinations: &destinations,
    };
    store.put(caller, source).await
}

fn request(handle: &SourceHandle) -> Resolve {
    Resolve {
        handle: handle.clone(),
        revision: 0,
        ranges: vec![ByteRange::new(0, TEXT.len() as u64)],
        destination: Alias::new("main").unwrap(),
    }
}

async fn read(
    store: &dyn SourceStore,
    caller: &SourceCaller,
    handle: &SourceHandle,
) -> Result<Vec<u8>, Unavailable> {
    let found = store.resolve(caller, &request(handle)).await?;
    Ok(found.bytes().to_vec())
}

fn disk(directory: &Path) -> String {
    let files = fs::read_dir(directory).unwrap();
    files
        .map(|f| String::from_utf8_lossy(&fs::read(f.unwrap().path()).unwrap()).into_owned())
        .collect()
}

/// A caller's store that keeps one record and can stop answering.
#[derive(Default)]
struct Theirs {
    record: Mutex<Option<CallerRecord>>,
    stalled: Mutex<bool>,
    fetches: AtomicU32,
}

impl CallerSources for Theirs {
    fn save(&self, record: CallerRecord) -> BoxFuture<'_, bool> {
        *self.record.lock().unwrap() = Some(record);
        Box::pin(async { true })
    }

    fn fetch<'a>(&'a self, _: &'a SourceHandle) -> BoxFuture<'a, Option<CallerRecord>> {
        self.fetches.fetch_add(1, Ordering::Relaxed);
        if *self.stalled.lock().unwrap() {
            return Box::pin(std::future::pending());
        }
        let record = self.record.lock().unwrap().clone();
        Box::pin(async { record })
    }

    fn remove<'a>(&'a self, _: &'a SourceHandle) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
}

#[tokio::test]
async fn test_e02_3() {
    let clock = FakeClock::new();
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let (store, content) = open(&retaining(), &data, &clock).await;
    let sources = session_store(&content).await;
    admit(&*store, "run_1").await;
    let first = caller("ses_a", "run_1", &retaining());
    let handle = put(&sources, &first, TEXT).await.unwrap();

    // A later turn of the same session reads the exact bytes; no one else does.
    let second = caller("ses_a", "run_2", &retaining());
    assert_eq!(read(&sources, &second, &handle).await, Ok(TEXT.into()));
    let other = caller("ses_b", "run_2", &retaining());
    assert_eq!(read(&sources, &other, &handle).await, Err(Unavailable));
    assert_eq!(sources.revoke(&other, &handle).await, Err(Unavailable));
    let off = caller("ses_a", "run_2", &policy(""));
    assert_eq!(read(&sources, &off, &handle).await, Err(Unavailable));

    // Sealed, never altered, and refused rather than redacted.
    assert!(!disk(&data).contains("MARK_ORIGINAL"));
    for secret in [
        "password=LEAK_1",
        "key SERVERKEY-abc",
        r#"{"headers":{"a":"LEAK_2"}}"#,
    ] {
        let refused = put(&sources, &first, secret).await;
        assert_eq!(refused, Err(PutError::Sensitive), "{secret}");
    }
    for policy in [policy(""), policy("privacy:\n  storage: none\n")] {
        let limits = SourceLimits::default();
        let refused = SessionSources::open(content.clone(), &policy, settings(), limits).await;
        assert_eq!(refused.err(), Some(ContentError::NotPermitted));
    }

    // Revoked and deleted sources stay gone, also in a restored older copy.
    let revoked = put(&sources, &first, TEXT).await.unwrap();
    let snapshot = root.path().join("snapshot");
    store.backup(&snapshot).await.unwrap();
    assert_eq!(sources.revoke(&second, &revoked).await, Ok(()));
    assert_eq!(read(&sources, &second, &revoked).await, Err(Unavailable));
    let restored = root.path().join("restored");
    fs::create_dir(&restored).unwrap();
    fs::set_permissions(&restored, fs::metadata(&data).unwrap().permissions()).unwrap();
    fs::copy(&snapshot, restored.join("zipthink.db")).unwrap();
    fs::copy(
        data.join("content.revoked"),
        restored.join("content.revoked"),
    )
    .unwrap();
    {
        let (store, content) = open(&retaining(), &restored, &clock).await;
        let sources = session_store(&content).await;
        assert_eq!(read(&sources, &second, &revoked).await, Err(Unavailable));
        assert_eq!(read(&sources, &second, &handle).await, Ok(TEXT.into()));
        let trace = TraceId::new("trc_run_1").unwrap();
        content.delete_trace(&first.scope, &trace).await.unwrap();
        assert_eq!(read(&sources, &second, &handle).await, Err(Unavailable));
        let refused = put(&sources, &first, TEXT).await;
        assert_eq!(refused, Err(PutError::NotPermitted));
        drop((sources, content));
        Arc::into_inner(store).unwrap().close().await;
    }

    // Expiry, then restarting with retention off ends what was retained.
    admit(&*store, "run_3").await;
    let third = caller("ses_a", "run_3", &retaining());
    let kept = put(&sources, &third, TEXT).await.unwrap();
    clock.advance_to(999);
    assert_eq!(read(&sources, &second, &handle).await, Ok(TEXT.into()));
    clock.advance_to(1000);
    assert_eq!(read(&sources, &second, &handle).await, Err(Unavailable));
    assert_eq!(sources.expire().await, Ok(2));
    let kept_too = put(&sources, &third, TEXT).await.unwrap();
    assert_eq!(read(&sources, &second, &kept).await, Err(Unavailable));
    drop((sources, content));
    Arc::into_inner(store).unwrap().close().await;
    for policy in [policy(""), retaining()] {
        let (store, content) = open(&policy, &data, &clock).await;
        if policy.source_retention == retaining().source_retention {
            let sources = session_store(&content).await;
            assert_eq!(read(&sources, &second, &kept_too).await, Err(Unavailable));
        }
        drop(content);
        Arc::into_inner(store).unwrap().close().await;
    }

    // A caller's store: its answers are checked, and a stall ends with the run.
    let clock = FakeClock::new();
    let theirs = Arc::new(Theirs::default());
    let time = Arc::new(clock.clone());
    let limits = SourceLimits::default();
    let ttl = Duration::from_secs(600);
    let wrapped = CallerStore::new(time, theirs.clone(), limits, ttl);
    let handle = drive(&clock, put(&wrapped, &first, TEXT)).unwrap();
    let found = drive(&clock, read(&wrapped, &second, &handle));
    assert_eq!(found, Ok(TEXT.into()));
    theirs.record.lock().unwrap().as_mut().unwrap().project = ProjectId::new("prj_b").unwrap();
    let foreign = drive(&clock, read(&wrapped, &second, &handle));
    assert_eq!(foreign, Err(Unavailable));
    *theirs.stalled.lock().unwrap() = true;
    let before = theirs.fetches.load(Ordering::Relaxed);
    let stalled = drive(&clock, read(&wrapped, &second, &handle));
    assert_eq!(stalled, Err(Unavailable));
    assert_eq!(theirs.fetches.load(Ordering::Relaxed), before + 1);
}
