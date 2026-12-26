use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use zipthink_core::{BoxFuture, Clock, ClockError, Moment};

/// The real clock. Waiting needs a Tokio runtime with time enabled.
#[derive(Debug, Clone, Copy)]
pub struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Result<Moment, ClockError> {
        let unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ClockError)?;
        Ok(Moment {
            unix_ms: u64::try_from(unix.as_millis()).map_err(|_| ClockError)?,
            monotonic: self.origin.elapsed(),
        })
    }

    fn sleep_until(&self, deadline: Duration) -> BoxFuture<'_, Result<(), ClockError>> {
        Box::pin(async move {
            match self.origin.checked_add(deadline) {
                Some(at) => tokio::time::sleep_until(at.into()).await,
                // Too far away to represent: it never fires.
                None => std::future::pending().await,
            }
            Ok(())
        })
    }
}

/// Wall time of every [`FrozenClock`].
pub const FROZEN_UNIX_MS: u64 = 1_700_000_000_000;

/// A clock that never moves, so a replay reads the same time on every run. A
/// wait for a later time never ends; its caller cancels it by dropping it.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrozenClock;

impl Clock for FrozenClock {
    fn now(&self) -> Result<Moment, ClockError> {
        Ok(Moment {
            unix_ms: FROZEN_UNIX_MS,
            monotonic: Duration::ZERO,
        })
    }

    fn sleep_until(&self, deadline: Duration) -> BoxFuture<'_, Result<(), ClockError>> {
        Box::pin(async move {
            if !deadline.is_zero() {
                std::future::pending::<()>().await;
            }
            Ok(())
        })
    }
}
