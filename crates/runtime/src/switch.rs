//! The emergency switch as the coordinator reads it, immediately before every
//! optional send.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use zipthink_core::RunError;

/// Clones share the state. On means direct requests only.
#[derive(Debug, Clone, Default)]
pub struct Switch(Arc<AtomicBool>);

impl Switch {
    pub fn is_on(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    pub fn set(&self, on: bool) {
        self.0.store(on, Ordering::SeqCst);
    }
}

/// The reason field of a call that the switch refused.
pub(crate) const REFUSED: &str = "bypass_on";

/// Whether `error` is the switch refusing a call before it was sent.
pub(crate) fn refused_by_bypass(error: &RunError) -> bool {
    error.safe().fields.iter().any(|f| f.reason == REFUSED)
}
