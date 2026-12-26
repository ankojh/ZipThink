//! What the verification of a rendering found, by check ID only.

use std::collections::BTreeMap;

use zipthink_decision::{Disposition, FidelityCheck, Verification};

/// The counts of one verification. It names no field and holds no content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderCheck {
    pub disposition: Disposition,
    pub checks: BTreeMap<FidelityCheck, u32>,
    /// The reason on the cell of an expansion that was not used.
    pub note: Option<&'static str>,
}

/// The note of a cell whose rendering stage was rejected.
const UNVERIFIED: &str = "expansion_unverified";

impl RenderCheck {
    /// `expanded` says whether there was an expansion to compare.
    pub fn of(found: &Verification, expanded: bool) -> Self {
        let disposition = found.output.disposition();
        let rejected = expanded && disposition != Disposition::VerifiedCandidate;
        Self {
            disposition,
            checks: found.checks.clone(),
            note: rejected.then_some(UNVERIFIED),
        }
    }
}
