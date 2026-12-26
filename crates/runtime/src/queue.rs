//! Fair admission: who may have a provider connection open, who waits and who
//! is turned away.
//!
//! One [`Scheduler`] is shared by every [`crate::Coordinator`] of a process.
//! A call takes its global, project and provider permits together under one
//! lock, so it holds all three or none and never waits while holding one.
//! Live calls go before comparison jobs, projects take turns, and jobs cannot
//! use the last [`Limits::live_reserve`] permits of any limit.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, Weak},
    time::Duration,
};

use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, oneshot};
use zipthink_core::{Clock, ProjectId, config::MAX_CONCURRENCY};

use crate::{cancel::Shared, meter::Meter};

/// Whose work a call is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// A caller is waiting for it.
    Live,
    /// A comparison job's.
    Job,
}

/// Why a call was not admitted. Nothing was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// The queue is full, or the process is shutting down.
    Overloaded,
    /// The deadline or the queue wait budget ran out while it waited.
    Expired,
}

/// Every bound of one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Provider connections open at once.
    pub global: usize,
    /// Of those, one project's.
    pub project: usize,
    /// Of those, to one provider.
    pub provider: usize,
    /// Permits of each limit that jobs cannot take. A limit always leaves
    /// jobs at least one.
    pub live_reserve: usize,
    /// Live calls of one project waiting for permits.
    pub queued_live: usize,
    /// Job calls of one project waiting for permits.
    pub queued_jobs: usize,
    /// The longest a live call waits. A job waits until its deadline.
    pub live_wait: Duration,
    /// How long a shutdown lets accepted calls finish before cancelling them.
    pub grace: Duration,
    /// The largest piece of a stream held for a client.
    pub chunk_bytes: usize,
    /// Stream bytes held for all clients together.
    pub buffered_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            global: MAX_CONCURRENCY,
            project: MAX_CONCURRENCY,
            provider: MAX_CONCURRENCY,
            live_reserve: 4,
            queued_live: 64,
            queued_jobs: 8,
            live_wait: Duration::from_secs(30),
            grace: Duration::from_secs(10),
            chunk_bytes: 64 * 1024,
            buffered_bytes: 16 * 1024 * 1024,
        }
    }
}

/// The counters now, and the highest each has been.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub running: usize,
    pub running_jobs: usize,
    pub queued_live: usize,
    pub queued_jobs: usize,
    pub buffered_bytes: usize,
    pub peak_running: usize,
    /// The most any one project had open.
    pub peak_project: usize,
    /// The most open to any one provider.
    pub peak_provider: usize,
    /// The longest one project's live queue was.
    pub peak_queued_live: usize,
    pub peak_queued_jobs: usize,
    pub peak_buffered_bytes: usize,
    pub overloaded: u64,
    pub expired: u64,
}

#[derive(Clone, Copy, Default)]
struct Held {
    all: usize,
    jobs: usize,
}

struct Waiter {
    id: u64,
    provider: String,
    reply: oneshot::Sender<PermitSet>,
}

#[derive(Default)]
struct Project {
    held: Held,
    waiting: [VecDeque<Waiter>; 2],
}

impl Project {
    fn is_idle(&self) -> bool {
        self.held.all == 0 && self.waiting.iter().all(VecDeque::is_empty)
    }
}

#[derive(Default)]
struct State {
    closed: bool,
    aborted: bool,
    next: u64,
    held: Held,
    projects: BTreeMap<ProjectId, Project>,
    providers: HashMap<String, Held>,
    /// The project of each class that had the last turn.
    last: [Option<ProjectId>; 2],
    buffered: usize,
    seen: Snapshot,
    /// The runs to cancel if the grace period ends first.
    runs: Vec<Weak<Shared>>,
}

struct Inner {
    clock: Arc<dyn Clock>,
    limits: Limits,
    meter: Meter,
    state: Mutex<State>,
    bytes: Arc<Semaphore>,
    /// Notified whenever a permit or a place in a queue is given back.
    freed: Notify,
}

type Grants = Vec<(oneshot::Sender<PermitSet>, PermitSet)>;

/// The process's one admission queue. Clones share it.
#[derive(Clone)]
pub struct Scheduler(Arc<Inner>);

/// The global, project and provider permits of one call. Dropping it returns
/// all three.
pub struct PermitSet {
    scheduler: Scheduler,
    project: ProjectId,
    provider: String,
    class: Class,
}

/// Room for one piece of a stream that a client has not taken yet.
pub struct Buffered {
    scheduler: Scheduler,
    permit: OwnedSemaphorePermit,
}

impl Drop for Buffered {
    fn drop(&mut self) {
        self.scheduler.state().buffered -= self.permit.num_permits();
    }
}

impl Scheduler {
    pub fn new(clock: Arc<dyn Clock>, limits: Limits) -> Self {
        Self(Arc::new(Inner {
            clock,
            limits,
            meter: Meter::default(),
            state: Mutex::default(),
            bytes: Arc::new(Semaphore::new(limits.buffered_bytes)),
            freed: Notify::new(),
        }))
    }

    /// The counters of everything that takes these permits.
    pub fn meter(&self) -> &Meter {
        &self.0.meter
    }

    pub fn limits(&self) -> Limits {
        self.0.limits
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn snapshot(&self) -> Snapshot {
        let state = self.state();
        let queued = |class: Class| {
            let projects = state.projects.values();
            projects.map(|p| p.waiting[class as usize].len()).sum()
        };
        Snapshot {
            running: state.held.all,
            running_jobs: state.held.jobs,
            queued_live: queued(Class::Live),
            queued_jobs: queued(Class::Job),
            buffered_bytes: state.buffered,
            ..state.seen
        }
    }

    /// Waits for permits until `deadline`, on the scheduler's monotonic clock,
    /// in the project's queue. Dropping the future gives up its place.
    pub async fn admit(
        &self,
        project: &ProjectId,
        provider: &str,
        class: Class,
        deadline: Duration,
    ) -> Result<PermitSet, Refused> {
        let now = self.0.clock.now().map_err(|_| Refused::Expired)?.monotonic;
        let until = match class {
            Class::Live => deadline.min(now.saturating_add(self.0.limits.live_wait)),
            Class::Job => deadline,
        };
        let limit = match class {
            Class::Live => self.0.limits.queued_live,
            Class::Job => self.0.limits.queued_jobs,
        };
        let (reply, mut granted) = oneshot::channel();
        let (id, grants, full) = {
            let mut state = self.state();
            if state.closed || until <= now {
                return Err(match state.closed {
                    true => {
                        state.seen.overloaded += 1;
                        Refused::Overloaded
                    }
                    false => {
                        state.seen.expired += 1;
                        Refused::Expired
                    }
                });
            }
            state.next += 1;
            let id = state.next;
            let queue =
                &mut state.projects.entry(project.clone()).or_default().waiting[class as usize];
            queue.push_back(Waiter {
                id,
                provider: provider.to_owned(),
                reply,
            });
            let grants = self.grant(&mut state);
            // Still last in a queue that is now too long: it may not wait.
            let mut full = false;
            let mut queued = 0;
            if let Some(entry) = state.projects.get_mut(project) {
                let queue = &mut entry.waiting[class as usize];
                if queue.len() > limit && queue.back().is_some_and(|w| w.id == id) {
                    queue.pop_back();
                    full = true;
                }
                queued = queue.len();
            }
            let peak = match class {
                Class::Live => &mut state.seen.peak_queued_live,
                Class::Job => &mut state.seen.peak_queued_jobs,
            };
            *peak = (*peak).max(queued);
            if full {
                state.seen.overloaded += 1;
                forget(&mut state, project);
            }
            (id, grants, full)
        };
        send(grants);
        if full {
            return Err(Refused::Overloaded);
        }
        let _place = Place {
            scheduler: self,
            project,
            class,
            id,
        };
        let timeout = self.0.clock.sleep_until(until);
        tokio::select! {
            biased;
            _ = timeout => {
                self.state().seen.expired += 1;
                Err(Refused::Expired)
            }
            // The sender is dropped only when a shutdown empties the queues.
            permits = &mut granted => permits.map_err(|_| Refused::Overloaded),
        }
    }

    /// Gives permits to every waiter that now fits, live before jobs and one
    /// project at a time.
    fn grant(&self, state: &mut State) -> Grants {
        let limits = self.0.limits;
        let room = |held: Held, limit: usize, class: Class| {
            let jobs = limit - limits.live_reserve.min(limit.saturating_sub(1));
            held.all < limit && (class == Class::Live || held.jobs < jobs)
        };
        let mut grants = Vec::new();
        for class in [Class::Live, Class::Job] {
            let slot = class as usize;
            while room(state.held, limits.global, class) {
                // From the project after the last one served, then around.
                let after = state.last[slot].clone();
                let later = |id: &ProjectId| after.as_ref().is_none_or(|last| id > last);
                let order = state.projects.keys().filter(|id| later(id));
                let order = order.chain(state.projects.keys().filter(|id| !later(id)));
                let next = order.into_iter().find_map(|id| {
                    let project = &state.projects[id];
                    if !room(project.held, limits.project, class) {
                        return None;
                    }
                    let fits = |waiter: &Waiter| {
                        let held = state.providers.get(&waiter.provider);
                        room(held.copied().unwrap_or_default(), limits.provider, class)
                    };
                    let at = project.waiting[slot].iter().position(fits)?;
                    Some((id.clone(), at))
                });
                let Some((id, at)) = next else { break };
                let Some(project) = state.projects.get_mut(&id) else {
                    break;
                };
                let Some(waiter) = project.waiting[slot].remove(at) else {
                    break;
                };
                let provider = state.providers.entry(waiter.provider.clone()).or_default();
                let jobs = usize::from(class == Class::Job);
                for held in [&mut state.held, &mut project.held, provider] {
                    held.all += 1;
                    held.jobs += jobs;
                }
                let seen = &mut state.seen;
                seen.peak_running = seen.peak_running.max(state.held.all);
                seen.peak_project = seen.peak_project.max(project.held.all);
                seen.peak_provider = seen.peak_provider.max(provider.all);
                state.last[slot] = Some(id.clone());
                let permits = PermitSet {
                    scheduler: self.clone(),
                    project: id,
                    provider: waiter.provider,
                    class,
                };
                grants.push((waiter.reply, permits));
            }
        }
        grants
    }

    /// Waits for room to hold `len` bytes of a stream, at most
    /// [`Limits::chunk_bytes`] at a time.
    pub async fn buffer(&self, len: usize) -> Option<Buffered> {
        let len = len.min(self.0.limits.buffered_bytes);
        let count = u32::try_from(len).ok()?;
        let permit = self.0.bytes.clone().acquire_many_owned(count).await.ok()?;
        let mut state = self.state();
        state.buffered += len;
        state.seen.peak_buffered_bytes = state.seen.peak_buffered_bytes.max(state.buffered);
        drop(state);
        Some(Buffered {
            scheduler: self.clone(),
            permit,
        })
    }

    pub(crate) fn watch(&self, run: &Arc<Shared>) {
        let mut state = self.state();
        if state.aborted {
            run.cancel.cancel();
            return;
        }
        state.runs.retain(|run| run.strong_count() > 0);
        state.runs.push(Arc::downgrade(run));
    }

    /// Admits nothing more. Calls that are still queued are turned away.
    pub fn close(&self) {
        let waiting: Vec<Waiter> = {
            let mut state = self.state();
            state.closed = true;
            let queues = state.projects.values_mut().flat_map(|p| &mut p.waiting);
            let waiting = queues.flat_map(std::mem::take).collect();
            state.projects.retain(|_, p| !p.is_idle());
            waiting
        };
        drop(waiting);
        self.0.freed.notify_waiters();
    }

    /// [`Scheduler::close`], lets the open calls finish for the grace period,
    /// then cancels every run that is left. `false` if any had to be.
    /// A cancelled call that may have been sent keeps its hold.
    pub async fn shutdown(&self) -> bool {
        self.close();
        let idle = async {
            loop {
                let freed = self.0.freed.notified();
                tokio::pin!(freed);
                freed.as_mut().enable();
                if self.state().held.all == 0 {
                    break;
                }
                freed.await;
            }
        };
        let finished = match self.0.clock.now() {
            Ok(now) => {
                let grace = now.monotonic.saturating_add(self.0.limits.grace);
                tokio::select! {
                    biased;
                    () = idle => true,
                    _ = self.0.clock.sleep_until(grace) => false,
                }
            }
            Err(_) => false,
        };
        let runs = {
            let mut state = self.state();
            state.aborted = true;
            std::mem::take(&mut state.runs)
        };
        for run in runs.iter().filter_map(Weak::upgrade) {
            run.cancel.cancel();
        }
        finished
    }
}

fn send(grants: Grants) {
    for (reply, permits) in grants {
        // A waiter that has gone drops the permits here, which returns them.
        let _ = reply.send(permits);
    }
}

fn forget(state: &mut State, project: &ProjectId) {
    if state.projects.get(project).is_some_and(Project::is_idle) {
        state.projects.remove(project);
    }
}

/// A place in a queue, given up when the wait ends.
struct Place<'a> {
    scheduler: &'a Scheduler,
    project: &'a ProjectId,
    class: Class,
    id: u64,
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        let mut state = self.scheduler.state();
        if let Some(entry) = state.projects.get_mut(self.project) {
            entry.waiting[self.class as usize].retain(|w| w.id != self.id);
            forget(&mut state, self.project);
        }
    }
}

impl Drop for PermitSet {
    fn drop(&mut self) {
        let grants = {
            let mut state = self.scheduler.state();
            let jobs = usize::from(self.class == Class::Job);
            let release = |held: &mut Held| {
                held.all -= 1;
                held.jobs -= jobs;
            };
            release(&mut state.held);
            if let Some(provider) = state.providers.get_mut(&self.provider) {
                release(provider);
                if provider.all == 0 {
                    state.providers.remove(&self.provider);
                }
            }
            if let Some(project) = state.projects.get_mut(&self.project) {
                release(&mut project.held);
            }
            forget(&mut state, &self.project);
            self.scheduler.grant(&mut state)
        };
        send(grants);
        self.scheduler.0.freed.notify_waiters();
    }
}
