//! Test-only helpers: a fake clock, seeded IDs, the offline guard, a loopback
//! client and assertions. Production crates must not depend on this.

mod clock;
mod ids;
mod offline;

pub use clock::{FAKE_EPOCH_MS, FakeClock, drive, poll_once, within};
pub use ids::SeededIds;
pub use offline::{ClientError, LoopbackClient, NonLocalTarget, loopback_addr};

use zipthink_fixtures::Script;

/// Teardown check: panics, naming only the case and step, if a dispatch was
/// refused or a required step never ran.
#[track_caller]
pub fn assert_finished(script: &Script) {
    if let Err(error) = script.check_finished() {
        panic!("{error}");
    }
}
