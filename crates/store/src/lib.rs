//! Scoped storage of projects, sessions, tasks, runs, attempts and events.
//!
//! [`SqliteStore`] and [`MemoryStore`] implement the same
//! [`RunStore`](zipthink_core::RunStore) semantics. Neither one can reach a
//! provider, so recovery never resends anything.

mod bypass;
pub mod content;
pub mod history;
mod memory;
mod policies;
mod promotions;
mod redact;
mod responses;
mod restore;
mod revocations;
pub mod sources;
pub mod sqlite;

pub use bypass::{BypassChange, BypassRecord};
pub use content::{
    CaptureSettings, ContentError, ContentRead, ContentStage, ContentStore, DerivedPurger,
    KeyError, KeyLookup, MAX_ITEM_BYTES, Persistence, PurgeItem, PurgeKind, TraceContent, resolve,
};
pub use history::{
    Completion, History, OpenHistoryError, OutcomeError, Page, Position, SessionSummary,
    TaskFilter, TaskSummary, TraceDetail, TraceFilter, TraceSummary,
};
pub use memory::MemoryStore;
pub use policies::{ActivePointer, POLICY_LIST_LIMIT, PolicyEvent, PolicyRevision};
pub use promotions::{PromotionGuard, PromotionRow};
pub use responses::ResponseOwner;
pub use restore::{RestoreError, RestoreSource, Restoring};
pub use revocations::{ACCESS_REVOCATION_FILE, AccessRevocations};
pub use sources::{SessionSources, check_content_key};
pub use sqlite::{MIGRATOR, OpenError, SqliteStore, WriterStats, store_error};

use zipthink_core::{Clock, Event, PageRequest, StoreError};

fn now(clock: &dyn Clock) -> Result<i64, StoreError> {
    let at = clock.now().map_err(|_| StoreError::Unavailable)?;
    millis(at.unix_ms)
}

/// SQLite integers are signed; both backends refuse the same values.
fn millis(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| StoreError::Conflict)
}

fn page_limit(limit: u32) -> usize {
    limit.min(PageRequest::MAX_LIMIT) as usize
}

/// The only free string in an event must be a contract version.
fn check_event(event: &Event) -> Result<(), StoreError> {
    let (major, minor) = event
        .version
        .split_once('.')
        .unwrap_or((&event.version, "0"));
    let version = event.version.len() <= 16
        && major == "1"
        && !minor.is_empty()
        && minor.bytes().all(|b| b.is_ascii_digit());
    millis(event.at_unix_ms)?;
    if version {
        Ok(())
    } else {
        Err(StoreError::Conflict)
    }
}
