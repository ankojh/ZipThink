//! Captured content: what reaches the disk, and finishing a deletion.

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use zipthink_core::{
    Admission, BoxFuture, EndpointId, Fingerprint, NativeEnvelope, PartialPolicy, PolicyV1,
    PrincipalId, ProjectId, Protocol, RunId, RunStore, Scope, StoreError, TaskId, TraceId,
    compile_policy, run::Operation,
};
use zipthink_store::{
    CaptureSettings, ContentError, ContentRead, ContentStage, ContentStore, DerivedPurger,
    KeyError, KeyLookup, MemoryStore, Persistence, PurgeItem, PurgeKind, SqliteStore, resolve,
};
use zipthink_test_support::FakeClock;

const KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

fn policy(yaml: &str) -> PolicyV1 {
    let layer = PartialPolicy::from_yaml(format!("version: 1\n{yaml}").as_bytes()).unwrap();
    let none = PartialPolicy::default();
    let compiled = compile_policy(&layer, &none, &none, &none).unwrap();
    compiled.policy().clone()
}

fn capturing() -> PolicyV1 {
    policy("privacy:\n  capture_content: true\n")
}

fn keys(value: Option<&'static str>) -> KeyLookup {
    Arc::new(move |_| value.map(OsString::from))
}

fn settings(keys: KeyLookup) -> Option<CaptureSettings> {
    Some(CaptureSettings {
        key_ref: "CONTENT_KEY".into(),
        keys,
        ttl: Duration::from_millis(100),
        secrets: vec!["SERVERKEY-abc".into()],
    })
}

fn scope() -> Scope {
    Scope {
        principal: PrincipalId::new("prn_a").unwrap(),
        project: ProjectId::new("prj_a").unwrap(),
        operations: BTreeSet::from([Operation::ReadContent, Operation::DeleteContent]),
    }
}

fn run(name: &str) -> RunId {
    RunId::new(name).unwrap()
}

async fn admit(store: &dyn RunStore, name: &str) {
    store
        .admit(Admission {
            project_id: scope().project,
            principal_id: scope().principal,
            session_id: None,
            task_id: TaskId::new(format!("task_{name}")).unwrap(),
            resumes_task: false,
            run_id: run(name),
            trace_id: TraceId::new(format!("trc_{name}")).unwrap(),
            endpoint: EndpointId::new("messages").unwrap(),
            key: None,
            fingerprint: Fingerprint::of(&[name.as_bytes()]),
        })
        .await
        .unwrap();
}

fn body(text: &str) -> NativeEnvelope {
    NativeEnvelope::opaque(Protocol::AnthropicMessages, text.as_bytes())
}

async fn open(
    policy: &PolicyV1,
    directory: &Path,
    keys: KeyLookup,
    clock: &FakeClock,
) -> Result<(Arc<SqliteStore>, Arc<ContentStore>), ContentError> {
    let clock = Arc::new(clock.clone());
    match resolve(policy, directory, settings(keys), clock).await? {
        Persistence::Metadata(store, content) | Persistence::Capture(store, content) => {
            Ok((store, content))
        }
        Persistence::NoStorage(_) => panic!("expected a database"),
    }
}

async fn close(store: Arc<SqliteStore>, content: Arc<ContentStore>) {
    drop(content);
    Arc::into_inner(store).unwrap().close().await;
}

/// Every byte of every file, including the WAL.
fn disk(directory: &Path) -> String {
    let files = fs::read_dir(directory).unwrap();
    files
        .map(|f| String::from_utf8_lossy(&fs::read(f.unwrap().path()).unwrap()).into_owned())
        .collect()
}

#[tokio::test]
async fn test_c04_1() {
    let request = r#"{"model":"m","system":"MARK_SYSTEM",
        "metadata":{"user_id":"LEAK_UNLISTED"},"api_key":"LEAK_TOP",
        "messages":[
          {"role":"user","content":"MARK_INPUT sk-LEAKPREFIX123456 password=LEAK_ASSIGNED"},
          {"role":"assistant","content":[{"type":"tool_use","id":"t","name":"http","input":{
            "query":"MARK_TOOL","password":"LEAK_PASSWORD","headers":{"a":"LEAK_HEADER"},
            "cmd":"curl -H 'Authorization: Bearer LEAKBEARER12345'"}}]},
          {"role":"user","content":[{"type":"tool_result","tool_use_id":"t",
            "content":"MARK_RESULT SERVERKEY-abc {\"Cookie\": \"LEAK_COOKIE\"}"}]},
          {"role":"assistant","tool_calls":[{"function":{"name":"f","arguments":
            "{\"q\":\"MARK_ARGUMENT\",\"headers\":{\"a\":\"LEAK_ENCODED\"}}"}}]}]}"#;
    let response = r#"{"content":[{"type":"text","text":"MARK_RESPONSE"}]}"#;
    let clock = FakeClock::new();
    let root = tempfile::tempdir().unwrap();

    // No storage: no file, and memory stays bounded.
    let none = root.path().join("none");
    let nothing = policy("privacy:\n  storage: none\n");
    let memory = resolve(
        &nothing,
        &none,
        settings(keys(Some(KEY))),
        Arc::new(clock.clone()),
    );
    let Ok(Persistence::NoStorage(memory)) = memory.await else {
        panic!("expected memory")
    };
    for n in 0..=MemoryStore::MAX_RUNS {
        admit(&*memory, &format!("r{n}")).await;
    }
    let oldest = memory.run(scope().project, run("r0")).await;
    assert_eq!(oldest, Err(StoreError::NotFound));
    assert!(!none.exists());

    // Without a usable key nothing is created.
    let refused = root.path().join("refused");
    for (value, error) in [
        (None, KeyError::Missing),
        (Some("abc"), KeyError::Malformed),
    ] {
        let result = open(&capturing(), &refused, keys(value), &clock).await;
        assert_eq!(result.err(), Some(ContentError::Key(error)));
        assert!(!refused.exists());
    }

    // Metadata: the run, and no payload.
    let plain = root.path().join("metadata");
    let metadata = policy("");
    let (store, content) = open(&metadata, &plain, keys(Some(KEY)), &clock)
        .await
        .unwrap();
    admit(&*store, "m").await;
    let (who, m, sent) = (scope(), run("m"), body(request));
    let put = content.put(&who, &metadata, &m, ContentStage::Request, 0, &sent);
    assert_eq!(put.await, Err(ContentError::NotPermitted));
    let written = disk(&plain);
    assert!(!written.contains("MARK_") && !written.contains("LEAK"));

    // Capture: readable through the API only, without the credentials.
    let data = root.path().join("capture");
    let present = Arc::new(AtomicBool::new(true));
    let lookup: KeyLookup = {
        let present = present.clone();
        Arc::new(move |_| present.load(Ordering::SeqCst).then(|| KEY.into()))
    };
    let (store, content) = open(&capturing(), &data, lookup.clone(), &clock)
        .await
        .unwrap();
    admit(&*store, "c").await;
    for (stage, text) in [
        (ContentStage::Request, request),
        (ContentStage::Response, response),
    ] {
        content
            .put(&scope(), &capturing(), &run("c"), stage, 0, &body(text))
            .await
            .unwrap();
    }
    let written = disk(&data);
    for absent in ["MARK_", "LEAK", "SERVERKEY", KEY] {
        assert!(!written.contains(absent), "{absent} is on disk");
    }
    let mut read = String::new();
    for stage in [ContentStage::Request, ContentStage::Response] {
        let ContentRead::Allowed(text) = content.read_content(&scope(), &run("c"), stage).await
        else {
            panic!("unreadable")
        };
        read += &String::from_utf8(text).unwrap();
    }
    for kept in ["SYSTEM", "INPUT", "TOOL", "RESULT", "ARGUMENT", "RESPONSE"] {
        assert!(read.contains(&format!("MARK_{kept}")), "{kept}: {read}");
    }
    assert!(
        !read.contains("LEAK") && !read.contains("SERVERKEY"),
        "{read}"
    );

    // A lost key stops capture, and a different one is refused.
    present.store(false, Ordering::SeqCst);
    let (capture, c) = (capturing(), run("c"));
    let put = content.put(&who, &capture, &c, ContentStage::Request, 1, &sent);
    assert_eq!(put.await, Err(ContentError::Key(KeyError::Missing)));
    close(store, content).await;
    let other = keys(Some(
        "ff0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
    ));
    let result = open(&capturing(), &data, other, &clock).await;
    assert_eq!(result.err(), Some(ContentError::Key(KeyError::Wrong)));
}

/// Removes one kind, unless told to fail.
struct Purger {
    kind: PurgeKind,
    fails: bool,
    removed: Arc<Mutex<Vec<String>>>,
}

impl DerivedPurger for Purger {
    fn kind(&self) -> PurgeKind {
        self.kind
    }

    fn purge<'a>(&'a self, item: &'a PurgeItem) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            if self.fails {
                return Err(StoreError::Unavailable);
            }
            self.removed.lock().unwrap().push(item.reference.clone());
            Ok(())
        })
    }
}

fn add_purgers(content: &ContentStore, search_fails: bool, removed: &Arc<Mutex<Vec<String>>>) {
    for (kind, fails) in [
        (PurgeKind::Diff, false),
        (PurgeKind::SearchRecord, search_fails),
    ] {
        let removed = removed.clone();
        content.add_purger(Arc::new(Purger {
            kind,
            fails,
            removed,
        }));
    }
}

#[tokio::test]
async fn test_c04_3() {
    let clock = FakeClock::new();
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let removed = Arc::default();
    let lookup = keys(Some(KEY));
    let (store, content) = open(&capturing(), &data, lookup.clone(), &clock)
        .await
        .unwrap();
    admit(&*store, "a").await;
    let request = body(r#"{"messages":[]}"#);
    let stage = ContentStage::Request;
    content
        .put(&scope(), &capturing(), &run("a"), stage, 0, &request)
        .await
        .unwrap();
    let project = scope().project;
    for (kind, name) in [(PurgeKind::Diff, "diff"), (PurgeKind::SearchRecord, "hit")] {
        content
            .register_derived(&project, &run("a"), kind, name)
            .await
            .unwrap();
    }
    let snapshot = root.path().join("snapshot");
    store.backup(&snapshot).await.unwrap();

    let trace = TraceId::new("trc_a").unwrap();
    assert_eq!(content.delete_trace(&scope(), &trace).await, Ok(3));
    add_purgers(&content, true, &removed);
    assert_eq!(content.cleanup(100).await, Ok(2));
    assert_eq!(*removed.lock().unwrap(), ["diff"]);
    assert_eq!(content.cleanup_pending(&project).await, Ok(1));
    let read = content.read_content(&scope(), &run("a"), stage).await;
    assert_eq!(read, ContentRead::Unavailable);
    close(store, content).await;

    // A restart finishes what was left.
    let (store, content) = open(&capturing(), &data, lookup.clone(), &clock)
        .await
        .unwrap();
    let read = content.read_content(&scope(), &run("a"), stage).await;
    assert_eq!(read, ContentRead::Unavailable);
    add_purgers(&content, false, &removed);
    assert_eq!(content.cleanup(100).await, Ok(1));
    assert_eq!(*removed.lock().unwrap(), ["diff", "hit"]);
    assert_eq!(content.cleanup_pending(&project).await, Ok(0));
    close(store, content).await;

    // The older copy holds the content. Without the list it is not served.
    let restored = root.path().join("restored");
    fs::create_dir(&restored).unwrap();
    fs::set_permissions(&restored, fs::metadata(&data).unwrap().permissions()).unwrap();
    fs::copy(&snapshot, restored.join("zipthink.db")).unwrap();
    let result = open(&capturing(), &restored, lookup.clone(), &clock).await;
    assert_eq!(result.err(), Some(ContentError::Revocations));
    fs::copy(
        data.join("content.revoked"),
        restored.join("content.revoked"),
    )
    .unwrap();
    let (store, content) = open(&capturing(), &restored, lookup, &clock).await.unwrap();
    let read = content.read_content(&scope(), &run("a"), stage).await;
    assert_eq!(read, ContentRead::Unavailable);
    assert_eq!(content.cleanup_pending(&project).await, Ok(3));

    // A derived object rebuilt after it expired is not removed as the old one.
    admit(&*store, "b").await;
    let b = run("b");
    content
        .put(&scope(), &capturing(), &b, stage, 0, &request)
        .await
        .unwrap();
    content
        .register_derived(&project, &b, PurgeKind::CachedView, "view")
        .await
        .unwrap();
    clock.advance_to(100);
    content.cleanup(100).await.unwrap();
    content
        .put(&scope(), &capturing(), &b, stage, 1, &request)
        .await
        .unwrap();
    let rebuilt = content
        .register_derived(&project, &b, PurgeKind::CachedView, "view")
        .await;
    assert_eq!(rebuilt, Ok(2));
    content.add_purger(Arc::new(Purger {
        kind: PurgeKind::CachedView,
        fails: false,
        removed: removed.clone(),
    }));
    content.cleanup(100).await.unwrap();
    assert!(!removed.lock().unwrap().contains(&"view".to_owned()));
}
