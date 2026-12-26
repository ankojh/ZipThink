//! Request memory: who may read which bytes, and until when.

use std::{
    collections::BTreeSet,
    future::{Future, pending},
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use zipthink_context::{RunSources, sources::RunSourcesGuard};
use zipthink_core::{
    ByteRange, HandleSource, NewSource, PrincipalId, ProjectId, Recovered, Resolve, RunId, Scope,
    SourceCaller, SourceHandle, SourceLimits, SourceMapping, SourceStore, Unavailable,
    policy::Alias, run::Operation,
};
use zipthink_test_support::{FakeClock, drive, poll_once};

/// Predictable handles, one prefix per store.
struct Handles(&'static str, AtomicU32);

impl HandleSource for Handles {
    fn handle(&self) -> Option<SourceHandle> {
        let n = self.1.fetch_add(1, Ordering::Relaxed);
        Some(SourceHandle::new(&format!("{}{n}", self.0)))
    }
}

fn caller(project: &str) -> SourceCaller {
    let scope = Scope {
        principal: PrincipalId::new("prn_a").unwrap(),
        project: ProjectId::new(project).unwrap(),
        operations: BTreeSet::from([Operation::Run]),
    };
    let run = RunId::new("run_a").unwrap();
    SourceCaller::new(scope, None, run, Duration::from_secs(60))
}

fn connection() -> Alias {
    Alias::new("main").unwrap()
}

fn open(clock: &FakeClock, project: &str, prefix: &'static str) -> RunSourcesGuard {
    let limits = SourceLimits {
        resolve_bytes: 8,
        ..SourceLimits::default()
    };
    let handles = Arc::new(Handles(prefix, AtomicU32::new(0)));
    RunSources::with_handles(Arc::new(clock.clone()), caller(project), limits, handles)
}

async fn put(store: &RunSources, project: &str, text: &str) -> SourceHandle {
    let allowed = SourceMapping {
        source: "run_a/messages/0/content".into(),
        revision: 2,
        ranges: vec![ByteRange::new(0, text.len() as u64)],
    };
    let destinations = BTreeSet::from([connection()]);
    let source = NewSource {
        allowed: &allowed,
        text,
        destinations: &destinations,
    };
    store.put(&caller(project), source).await.unwrap()
}

fn request(handle: &SourceHandle, revision: u32, ranges: &[(u64, u64)]) -> Resolve {
    Resolve {
        handle: handle.clone(),
        revision,
        ranges: ranges.iter().map(|&(s, e)| ByteRange::new(s, e)).collect(),
        destination: connection(),
    }
}

fn read(
    clock: &FakeClock,
    store: &RunSources,
    project: &str,
    request: Resolve,
) -> Result<Recovered, Unavailable> {
    drive(clock, store.resolve(&caller(project), &request))
}

#[test]
fn test_e02_1() {
    let clock = FakeClock::new();
    let (p, q) = (open(&clock, "prj_p", "p"), open(&clock, "prj_q", "q"));
    let text = "same bytes";
    let hp = drive(&clock, put(&p, "prj_p", text));
    let hq = drive(&clock, put(&q, "prj_q", text));
    assert_ne!(hp, hq);

    let found = read(&clock, &p, "prj_p", request(&hp, 2, &[(0, 4), (5, 9)]));
    assert_eq!(found.unwrap().bytes(), b"samebyte");

    let absent = SourceHandle::new("p99");
    for refused in [
        read(&clock, &p, "prj_p", request(&hq, 2, &[(0, 4)])),
        read(&clock, &q, "prj_p", request(&hq, 2, &[(0, 4)])),
        read(&clock, &p, "prj_p", request(&hp, 1, &[(0, 4)])),
        read(&clock, &p, "prj_p", request(&absent, 2, &[(0, 4)])),
    ] {
        assert_eq!(refused, Err(Unavailable));
    }
    let mut elsewhere = request(&hp, 2, &[(0, 4)]);
    elsewhere.destination = Alias::new("other").unwrap();
    assert_eq!(read(&clock, &p, "prj_p", elsewhere), Err(Unavailable));
    assert!(!format!("{hp:?}").contains(hp.as_str()));
}

#[test]
fn test_e02_2() {
    let clock = FakeClock::new();
    let store = open(&clock, "prj_p", "p");
    let text = "\u{1F600}abcdefgh";
    let handle = drive(&clock, put(&store, "prj_p", text));
    let at = |ranges: &[(u64, u64)]| read(&clock, &store, "prj_p", request(&handle, 2, ranges));

    assert_eq!(at(&[(0, 4)]).unwrap().bytes(), "\u{1F600}".as_bytes());
    for ranges in [
        &[(1, 4)][..],
        &[(4, 0)],
        &[(4, 6), (5, 7)],
        &[(0, 4), (4, 9)], // nine bytes, over the limit of eight
        &[(4, 13)],
        &[(0, u64::MAX)],
        &[],
    ] {
        assert_eq!(at(ranges), Err(Unavailable), "{ranges:?}");
    }
    for name in ["/etc/passwd", "https://example.com/x", "file:///tmp/a"] {
        let forged = request(&SourceHandle::new(name), 2, &[(0, 4)]);
        assert_eq!(read(&clock, &store, "prj_p", forged), Err(Unavailable));
    }

    // Nothing is read at or after the run's deadline.
    clock.advance_to(60_000);
    assert_eq!(at(&[(0, 4)]), Err(Unavailable));

    // A run cancelled after its first lookup leaves no usable handle.
    let clock = FakeClock::new();
    let guard = open(&clock, "prj_p", "p");
    let shared = guard.shared();
    let handle = drive(&clock, put(&shared, "prj_p", text));
    let lookup = request(&handle, 2, &[(0, 4)]);
    {
        let mut run = pin!(async {
            let found = guard.resolve(&caller("prj_p"), &lookup).await;
            assert!(found.is_ok());
            pending::<()>().await;
            drop(guard);
        });
        assert!(
            poll_once(run.as_mut() as std::pin::Pin<&mut dyn Future<Output = ()>>).is_pending()
        );
    }
    assert_eq!(read(&clock, &shared, "prj_p", lookup), Err(Unavailable));
}
