//! A clock that moves only when a test moves it.

use std::{
    collections::BTreeMap,
    future::Future,
    pin::{Pin, pin},
    sync::{Arc, Mutex, MutexGuard},
    task::{Context, Poll, Waker},
    time::Duration,
};

use tokio::sync::watch;
use zipthink_core::{BoxFuture, Clock, ClockError, Moment};

/// Wall time of a fake clock at monotonic zero.
pub const FAKE_EPOCH_MS: u64 = 1_700_000_000_000;

/// Real time a test may take before it is declared hung.
const WATCHDOG: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Timers {
    now: Duration,
    next_id: u64,
    completed: u64,
    waits: BTreeMap<u64, (Duration, Option<Waker>)>,
}

struct Shared {
    timers: Mutex<Timers>,
    pending: watch::Sender<usize>,
}

impl Shared {
    fn timers(&self) -> MutexGuard<'_, Timers> {
        self.timers.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish(&self, timers: &Timers) {
        let waits = timers.waits.values();
        let count = waits.filter(|(at, _)| *at > timers.now).count();
        self.pending.send_replace(count);
    }
}

/// A fake monotonic clock. Clones share one time.
#[derive(Clone)]
pub struct FakeClock(Arc<Shared>);

impl Default for FakeClock {
    fn default() -> Self {
        Self(Arc::new(Shared {
            timers: Mutex::default(),
            pending: watch::Sender::new(0),
        }))
    }
}

impl FakeClock {
    pub fn new() -> Self {
        Self::default()
    }

    /// Moves to `ms` after the start and wakes every wait that is due.
    pub fn advance_to(&self, ms: u64) {
        self.set(Duration::from_millis(ms));
    }

    fn set(&self, now: Duration) {
        let mut timers = self.0.timers();
        assert!(now >= timers.now, "a monotonic clock cannot go back");
        timers.now = now;
        let due: Vec<Waker> = timers
            .waits
            .values_mut()
            .filter(|(at, _)| *at <= now)
            .filter_map(|(_, waker)| waker.take())
            .collect();
        self.0.publish(&timers);
        drop(timers);
        due.into_iter().for_each(Waker::wake);
    }

    /// Waits that are registered and not yet due.
    pub fn pending(&self) -> usize {
        *self.0.pending.borrow()
    }

    /// Waits that have completed.
    pub fn completed(&self) -> u64 {
        self.0.timers().completed
    }

    /// Waits until exactly `count` waits are pending, for work running in
    /// other tasks. Panics instead of hanging.
    pub async fn wait_for_pending(&self, count: usize) {
        let mut pending = self.0.pending.subscribe();
        within(pending.wait_for(|now| *now == count))
            .await
            .expect("the clock is alive");
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Result<Moment, ClockError> {
        let now = self.0.timers().now;
        Ok(Moment {
            unix_ms: FAKE_EPOCH_MS + u64::try_from(now.as_millis()).map_err(|_| ClockError)?,
            monotonic: now,
        })
    }

    fn sleep_until(&self, deadline: Duration) -> BoxFuture<'_, Result<(), ClockError>> {
        let mut timers = self.0.timers();
        let id = timers.next_id;
        timers.next_id += 1;
        timers.waits.insert(id, (deadline, None));
        self.0.publish(&timers);
        drop(timers);
        Box::pin(Sleep {
            shared: self.0.clone(),
            id,
            deadline,
        })
    }
}

struct Sleep {
    shared: Arc<Shared>,
    id: u64,
    deadline: Duration,
}

impl Future for Sleep {
    type Output = Result<(), ClockError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut timers = self.shared.timers();
        if timers.now >= self.deadline {
            if timers.waits.remove(&self.id).is_some() {
                timers.completed += 1;
            }
            Poll::Ready(Ok(()))
        } else {
            if let Some(wait) = timers.waits.get_mut(&self.id) {
                wait.1 = Some(cx.waker().clone());
            }
            Poll::Pending
        }
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        let mut timers = self.shared.timers();
        timers.waits.remove(&self.id);
        self.shared.publish(&timers);
    }
}

/// Polls a future once, without a runtime.
pub fn poll_once<F: Future + ?Sized>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

/// Runs a future that does no real I/O, advancing the clock to each wait in
/// turn. Panics at once if it stalls or waits on something the clock does not
/// drive.
pub fn drive<F: Future>(clock: &FakeClock, future: F) -> F::Output {
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(output) = poll_once(future.as_mut()) {
            return output;
        }
        let timers = clock.0.timers();
        let now = timers.now;
        let next = timers
            .waits
            .values()
            .map(|(at, _)| *at)
            .filter(|at| *at > now && *at < Duration::MAX)
            .min();
        drop(timers);
        clock.set(next.expect("the future is stalled: no fake wait can wake it"));
    }
}

/// Fails a test that would hang. It bounds real time, so use it for waits on
/// I/O; needs a Tokio runtime.
pub async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(WATCHDOG, future)
        .await
        .expect("timed out: a wait never fired")
}
