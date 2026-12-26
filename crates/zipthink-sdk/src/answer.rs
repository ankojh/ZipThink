use std::{fmt, sync::Arc, time::Duration};

use bytes::Bytes;
use zipthink_context::{RunSources, RunSourcesGuard};
use zipthink_core::{
    Clock, DeliveryState, ErrorCode, NewSource, ProjectId, Recovered, Resolve, RunError, RunId,
    Scope, SourceCaller, SourceHandle, SourceLimits, SourceStore, TraceId, Unavailable,
    policy::{Alias, PolicyV1},
};
use zipthink_engine::{Body, CancellationToken, Reply};

use crate::client::{InFlight, RunOptions};

/// A run that [`crate::Client::cancel`] can reach, until this is dropped.
pub(crate) struct Registration {
    runs: InFlight,
    key: (ProjectId, TraceId),
}

impl Registration {
    pub(crate) fn new(
        runs: &InFlight,
        project: &ProjectId,
        trace: &TraceId,
        cancel: &CancellationToken,
    ) -> Result<Self, RunError> {
        let key = (project.clone(), trace.clone());
        let mut held = runs.lock().unwrap_or_else(|e| e.into_inner());
        if held.contains_key(&key) {
            return Err(RunError::new(ErrorCode::Conflict, trace.clone())
                .with_field("trace", "already_in_flight"));
        }
        held.insert(key.clone(), cancel.clone());
        Ok(Self {
            runs: runs.clone(),
            key,
        })
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut held = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        held.remove(&self.key);
    }
}

/// Reads back the originals of one run, under the run's own scope.
#[derive(Clone)]
pub struct SourceReader {
    store: Arc<dyn SourceStore>,
    caller: SourceCaller,
    destination: Alias,
    /// In the order the originals were given.
    handles: Vec<SourceHandle>,
}

impl fmt::Debug for SourceReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SourceReader({} originals)", self.handles.len())
    }
}

impl SourceReader {
    pub fn handles(&self) -> &[SourceHandle] {
        &self.handles
    }

    /// The listed ranges of one original, for this run's connection.
    pub async fn resolve(
        &self,
        handle: &SourceHandle,
        revision: u32,
        ranges: Vec<zipthink_core::ByteRange>,
    ) -> Result<Recovered, Unavailable> {
        let request = Resolve {
            handle: handle.clone(),
            revision,
            ranges,
            destination: self.destination.clone(),
        };
        self.store.resolve(&self.caller, &request).await
    }
}

pub(crate) struct Kept {
    reader: SourceReader,
    /// Set when the originals are in memory: dropping it revokes them.
    _guard: Option<RunSourcesGuard>,
}

/// Puts the originals in the application's store if the policy retains them for
/// the session, else in memory that ends with the run.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn keep_originals(
    options: &RunOptions<'_>,
    scope: &Scope,
    policy: &PolicyV1,
    destination: &Alias,
    clock: &Arc<dyn Clock>,
    deadline: Duration,
    store: Option<&Arc<dyn SourceStore>>,
    trace: &TraceId,
) -> Result<Option<Kept>, RunError> {
    if options.originals.is_empty() {
        return Ok(None);
    }
    let failed = |reason| {
        RunError::new(ErrorCode::StoreUnavailable, trace.clone())
            .with_field("originals", reason)
            .with_delivery(DeliveryState::NotSent)
    };
    let now = clock.now().map_err(|_| failed("clock_unavailable"))?;
    // Names the originals' owner; the run has no ID before it is admitted.
    let owner = RunId::generate().map_err(|_| failed("no_randomness"))?;
    let caller = SourceCaller::new(
        scope.clone(),
        options.session.clone(),
        owner,
        now.monotonic.saturating_add(deadline),
    )
    .with_retention(policy);
    let (store, guard) = match store.filter(|_| caller.grant().is_some()) {
        Some(store) => (store.clone(), None),
        None => {
            let limits = SourceLimits::default();
            let guard = RunSources::open(clock.clone(), caller.clone(), limits);
            let store: Arc<dyn SourceStore> = guard.shared();
            (store, Some(guard))
        }
    };
    let destinations = [destination.clone()].into();
    let mut handles = Vec::with_capacity(options.originals.len());
    for original in &options.originals {
        let source = NewSource {
            allowed: &original.allowed,
            text: &original.text,
            destinations: &destinations,
        };
        let put = store.put(&caller, source).await;
        handles.push(put.map_err(|_| failed("not_kept"))?);
    }
    Ok(Some(Kept {
        reader: SourceReader {
            store,
            caller,
            destination: destination.clone(),
            handles,
        },
        _guard: guard,
    }))
}

/// What a run holds while its answer is arriving.
struct Held {
    _registration: Option<Registration>,
    sources: Option<Kept>,
}

/// The provider's status and body. The body is read a chunk at a time, and
/// nothing more is read from the provider while the caller does not ask.
/// Dropping it before the end cancels the run and revokes its in-memory
/// originals.
pub struct Answer {
    trace: TraceId,
    run: RunId,
    status: u16,
    body: Option<Body>,
    cancel: CancellationToken,
    held: Held,
}

impl fmt::Debug for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Answer")
            .field("trace", &self.trace)
            .field("run", &self.run)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl Answer {
    pub(crate) fn new(
        trace: TraceId,
        reply: Reply,
        registration: Registration,
        cancel: CancellationToken,
        sources: Option<Kept>,
    ) -> Self {
        // A whole body has nothing left to cancel.
        let (body, registration) = match reply.body.into_whole() {
            Ok(bytes) => (Body::from(bytes), None),
            Err(body) => (body, Some(registration)),
        };
        Self {
            trace,
            run: reply.run,
            status: reply.status,
            body: Some(body),
            cancel,
            held: Held {
                _registration: registration,
                sources,
            },
        }
    }

    pub fn trace(&self) -> &TraceId {
        &self.trace
    }

    pub fn run(&self) -> &RunId {
        &self.run
    }

    /// The provider's status. An error status comes with the provider's body.
    pub fn status(&self) -> u16 {
        self.status
    }

    /// The originals given to the run, while the answer has not ended.
    pub fn sources(&self) -> Option<SourceReader> {
        self.held.sources.as_ref().map(|kept| kept.reader.clone())
    }

    /// The next chunk, or `None` at the end. An error says that the answer is
    /// incomplete, and comes once.
    pub async fn chunk(&mut self) -> Option<Result<Bytes, RunError>> {
        let chunk = self.body.as_mut()?.chunk().await;
        match chunk {
            Some(Ok(bytes)) => Some(Ok(bytes)),
            Some(Err(_cut)) => {
                self.end();
                let code = match self.cancel.is_cancelled() {
                    true => ErrorCode::Cancelled,
                    false => ErrorCode::Transport,
                };
                Some(Err(RunError::new(code, self.trace.clone())
                    .with_delivery(DeliveryState::Incomplete)))
            }
            None => {
                self.end();
                None
            }
        }
    }

    /// The rest of the body, if it is no longer than `limit` bytes.
    pub async fn read_to_end(&mut self, limit: usize) -> Result<Vec<u8>, RunError> {
        let mut read = Vec::new();
        while let Some(chunk) = self.chunk().await {
            let chunk = chunk?;
            if chunk.len() > limit.saturating_sub(read.len()) {
                self.end();
                return Err(RunError::new(ErrorCode::TooLarge, self.trace.clone()));
            }
            read.extend_from_slice(&chunk);
        }
        Ok(read)
    }

    /// Releases everything; an arriving body stops its provider call.
    fn end(&mut self) {
        self.body = None;
        self.held = Held {
            _registration: None,
            sources: None,
        };
    }
}
