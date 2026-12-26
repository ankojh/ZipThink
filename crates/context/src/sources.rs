//! Request memory for one run, and the guard around a caller's own store.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt,
    future::{Future, poll_fn},
    ops::Deref,
    sync::{Arc, Mutex, MutexGuard},
    task::Poll,
    time::Duration,
};

use zipthink_core::{
    BoxFuture, ByteRange, CallerRecord, CallerSources, Clock, HandleSource, NewSource, OsHandles,
    PutError, Recovered, Resolve, SourceCaller, SourceHandle, SourceLimits, SourceMapping,
    SourceStore, Unavailable,
    policy::Alias,
    sources::{authorized_bytes, check_new, total_length},
};

use crate::blocks::{Block, TextSpan};

/// The mapping of `spans` of a block's decoded text, in order. `None` if the
/// block has no text or a span is empty, out of order or splits a character.
pub fn map_block(block: &Block, revision: u32, spans: &[TextSpan]) -> Option<SourceMapping> {
    let text = block.text.as_ref()?.content();
    let ranges = spans
        .iter()
        .map(|s| {
            Some(ByteRange::new(
                s.start.try_into().ok()?,
                s.end.try_into().ok()?,
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    total_length(text, &ranges, ranges.len())?;
    Some(SourceMapping {
        source: block.id.as_str().to_owned(),
        revision,
        ranges,
    })
}

fn same_owner(a: &SourceCaller, b: &SourceCaller) -> bool {
    a.project() == b.project()
        && a.principal() == b.principal()
        && a.session == b.session
        && a.run == b.run
}

struct Item {
    revision: u32,
    allowed: Vec<ByteRange>,
    destinations: BTreeSet<Alias>,
    text: String,
}

#[derive(Default)]
struct Memory {
    closed: bool,
    used: u64,
    stored: usize,
    items: HashMap<SourceHandle, Item>,
}

impl Memory {
    fn close(&mut self) {
        self.closed = true;
        self.items = HashMap::new();
    }
}

/// The originals of one run, in memory only. They end at the run's deadline or
/// when the run's [`RunSourcesGuard`] is dropped, whichever is first.
pub struct RunSources {
    clock: Arc<dyn Clock>,
    owner: SourceCaller,
    limits: SourceLimits,
    handles: Arc<dyn HandleSource>,
    memory: Mutex<Memory>,
}

/// Held by the run. Dropping it, on completion, error, timeout or cancellation,
/// revokes every handle of the run.
#[must_use = "dropping it revokes the run's sources"]
pub struct RunSourcesGuard(Arc<RunSources>);

impl RunSourcesGuard {
    /// A handle on the store that does not keep it open past the guard.
    pub fn shared(&self) -> Arc<RunSources> {
        self.0.clone()
    }
}

impl Deref for RunSourcesGuard {
    type Target = RunSources;

    fn deref(&self) -> &RunSources {
        &self.0
    }
}

impl Drop for RunSourcesGuard {
    fn drop(&mut self) {
        self.0.memory().close();
    }
}

impl fmt::Debug for RunSources {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunSources").finish_non_exhaustive()
    }
}

impl RunSources {
    pub fn open(
        clock: Arc<dyn Clock>,
        owner: SourceCaller,
        limits: SourceLimits,
    ) -> RunSourcesGuard {
        Self::with_handles(clock, owner, limits, Arc::new(OsHandles))
    }

    pub fn with_handles(
        clock: Arc<dyn Clock>,
        owner: SourceCaller,
        limits: SourceLimits,
        handles: Arc<dyn HandleSource>,
    ) -> RunSourcesGuard {
        RunSourcesGuard(Arc::new(Self {
            clock,
            owner,
            limits,
            handles,
            memory: Mutex::default(),
        }))
    }

    fn memory(&self) -> MutexGuard<'_, Memory> {
        // Every change leaves it consistent, so a panic elsewhere is harmless.
        self.memory.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn live(&self) -> bool {
        let now = self.clock.now();
        now.is_ok_and(|now| now.monotonic < self.owner.deadline)
    }

    fn keep(&self, caller: &SourceCaller, source: NewSource<'_>) -> Result<SourceHandle, PutError> {
        if !caller.may_run() || !same_owner(caller, &self.owner) {
            return Err(PutError::NotPermitted);
        }
        let length = check_new(&source, &self.limits)?;
        let handle = self.handles.handle().ok_or(PutError::Unavailable)?;
        let mut memory = self.memory();
        if memory.closed || !self.live() {
            return Err(PutError::NotPermitted);
        }
        let used = memory
            .used
            .checked_add(length)
            .filter(|&used| used <= self.limits.run_bytes && memory.stored < self.limits.items)
            .ok_or(PutError::TooLarge)?;
        if memory.items.contains_key(&handle) {
            return Err(PutError::Unavailable);
        }
        let item = Item {
            revision: source.allowed.revision,
            allowed: source.allowed.ranges.clone(),
            destinations: source.destinations.clone(),
            text: source.text.to_owned(),
        };
        (memory.used, memory.stored) = (used, memory.stored + 1);
        memory.items.insert(handle.clone(), item);
        Ok(handle)
    }

    /// Checks and copies under one lock, so that a revocation is either before
    /// the whole read or after it.
    fn read(&self, caller: &SourceCaller, request: &Resolve) -> Option<Recovered> {
        if !caller.may_run() || !same_owner(caller, &self.owner) {
            return None;
        }
        let memory = self.memory();
        let item = memory.items.get(&request.handle)?;
        if item.revision != request.revision
            || !item.destinations.contains(&request.destination)
            || !self.live()
        {
            return None;
        }
        authorized_bytes(&item.text, &item.allowed, &request.ranges, &self.limits)
    }
}

impl SourceStore for RunSources {
    fn put<'a>(
        &'a self,
        caller: &'a SourceCaller,
        source: NewSource<'a>,
    ) -> BoxFuture<'a, Result<SourceHandle, PutError>> {
        Box::pin(async move { self.keep(caller, source) })
    }

    fn resolve<'a>(
        &'a self,
        caller: &'a SourceCaller,
        request: &'a Resolve,
    ) -> BoxFuture<'a, Result<Recovered, Unavailable>> {
        Box::pin(async move { self.read(caller, request).ok_or(Unavailable) })
    }

    fn revoke<'a>(
        &'a self,
        caller: &'a SourceCaller,
        handle: &'a SourceHandle,
    ) -> BoxFuture<'a, Result<(), Unavailable>> {
        Box::pin(async move {
            if !same_owner(caller, &self.owner) {
                return Err(Unavailable);
            }
            let removed = self.memory().items.remove(handle);
            removed.map(drop).ok_or(Unavailable)
        })
    }

    fn expire(&self) -> BoxFuture<'_, Result<u32, Unavailable>> {
        Box::pin(async move {
            if self.live() {
                return Ok(0);
            }
            let mut memory = self.memory();
            let count = u32::try_from(memory.items.len()).unwrap_or(u32::MAX);
            memory.close();
            Ok(count)
        })
    }
}

/// A [`CallerSources`] behind the same checks as ZipThink's own stores. It
/// needs the session grant, never waits past the run's deadline, and on any
/// failure answers [`Unavailable`] without asking another store.
pub struct CallerStore {
    clock: Arc<dyn Clock>,
    inner: Arc<dyn CallerSources>,
    limits: SourceLimits,
    ttl: Duration,
    /// Denied here even if the inner store still returns them.
    revoked: Mutex<HashSet<SourceHandle>>,
}

impl CallerStore {
    /// `ttl` is how long a saved source may be read.
    pub fn new(
        clock: Arc<dyn Clock>,
        inner: Arc<dyn CallerSources>,
        limits: SourceLimits,
        ttl: Duration,
    ) -> Self {
        Self {
            clock,
            inner,
            limits,
            ttl,
            revoked: Mutex::default(),
        }
    }

    fn is_revoked(&self, handle: &SourceHandle) -> bool {
        let revoked = self.revoked.lock().unwrap_or_else(|e| e.into_inner());
        revoked.contains(handle)
    }

    /// `work`, unless the run's time is up first. It is not started after that.
    async fn within<T>(&self, deadline: Duration, work: impl Future<Output = T>) -> Option<T> {
        if self.clock.now().ok()?.monotonic >= deadline {
            return None;
        }
        let mut timeout = self.clock.sleep_until(deadline);
        let mut work = std::pin::pin!(work);
        poll_fn(|cx| {
            if timeout.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            work.as_mut().poll(cx).map(Some)
        })
        .await
    }

    /// Whether the caller owns the record and may read it now.
    fn owns(&self, caller: &SourceCaller, record: &CallerRecord) -> bool {
        &record.project == caller.project()
            && &record.principal == caller.principal()
            && Some(&record.session) == caller.session.as_ref()
    }

    async fn read(&self, caller: &SourceCaller, request: &Resolve) -> Option<Recovered> {
        let grant = caller.grant().filter(|_| caller.may_run())?;
        if !grant.destinations.contains(&request.destination) || self.is_revoked(&request.handle) {
            return None;
        }
        let fetch = self.inner.fetch(&request.handle);
        let record = self.within(caller.deadline, fetch).await??;
        if record.handle != request.handle
            || !self.owns(caller, &record)
            || record.allowed.revision != request.revision
            || !record.destinations.contains(&request.destination)
            || record.length > self.limits.item_bytes
            || u64::try_from(record.bytes.len()) != Ok(record.length)
        {
            return None;
        }
        let text = std::str::from_utf8(&record.bytes).ok()?;
        total_length(text, &record.allowed.ranges, self.limits.ranges)?;
        let found = authorized_bytes(text, &record.allowed.ranges, &request.ranges, &self.limits)?;
        // After the read, which may have been slow.
        let now = self.clock.now().ok()?;
        (now.unix_ms < record.expires_at_unix_ms
            && now.monotonic < caller.deadline
            && !self.is_revoked(&request.handle))
        .then_some(found)
    }
}

impl SourceStore for CallerStore {
    fn put<'a>(
        &'a self,
        caller: &'a SourceCaller,
        source: NewSource<'a>,
    ) -> BoxFuture<'a, Result<SourceHandle, PutError>> {
        Box::pin(async move {
            let (Some(grant), Some(session), true) =
                (caller.grant(), &caller.session, caller.may_run())
            else {
                return Err(PutError::NotPermitted);
            };
            let length = check_new(&source, &self.limits)?;
            let handle = OsHandles.handle().ok_or(PutError::Unavailable)?;
            let now = self.clock.now().map_err(|_| PutError::Unavailable)?;
            let ttl = u64::try_from(self.ttl.as_millis()).unwrap_or(u64::MAX);
            let record = CallerRecord {
                handle: handle.clone(),
                project: caller.project().clone(),
                principal: caller.principal().clone(),
                session: session.clone(),
                allowed: source.allowed.clone(),
                destinations: source
                    .destinations
                    .intersection(&grant.destinations)
                    .cloned()
                    .collect(),
                length,
                expires_at_unix_ms: now.unix_ms.saturating_add(ttl),
                bytes: source.text.as_bytes().to_vec(),
            };
            match self.within(caller.deadline, self.inner.save(record)).await {
                Some(true) => Ok(handle),
                _ => Err(PutError::Unavailable),
            }
        })
    }

    fn resolve<'a>(
        &'a self,
        caller: &'a SourceCaller,
        request: &'a Resolve,
    ) -> BoxFuture<'a, Result<Recovered, Unavailable>> {
        Box::pin(async move { self.read(caller, request).await.ok_or(Unavailable) })
    }

    fn revoke<'a>(
        &'a self,
        caller: &'a SourceCaller,
        handle: &'a SourceHandle,
    ) -> BoxFuture<'a, Result<(), Unavailable>> {
        Box::pin(async move {
            // Ownership first: nobody else can revoke a handle.
            let fetch = self.inner.fetch(handle);
            let record = self.within(caller.deadline, fetch).await.flatten();
            if !record.is_some_and(|r| &r.handle == handle && self.owns(caller, &r)) {
                return Err(Unavailable);
            }
            self.revoked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(handle.clone());
            match self
                .within(caller.deadline, self.inner.remove(handle))
                .await
            {
                Some(true) => Ok(()),
                _ => Err(Unavailable),
            }
        })
    }

    fn expire(&self) -> BoxFuture<'_, Result<u32, Unavailable>> {
        Box::pin(async move { Ok(self.inner.expire().await) })
    }
}
