//! What the verification of a transformed input found, by reason code only.

use std::collections::BTreeMap;

use zipthink_context::{Action, ValidationReport};

/// The counts of one verification. It names no source and holds no content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputCheck {
    pub action: Action,
    /// Restored ranges by reason code.
    pub reasons: BTreeMap<&'static str, u32>,
    /// The reason that stands for the whole, `None` if every edit was applied.
    pub note: Option<&'static str>,
}

impl InputCheck {
    pub fn of(report: &ValidationReport) -> Self {
        let mut reasons = BTreeMap::new();
        for range in report.blocks.iter().flat_map(|b| &b.ranges) {
            for reason in &range.reasons {
                *reasons.entry(reason.as_str()).or_default() += 1;
            }
        }
        let note = match report.action {
            Action::Applied => None,
            Action::Restored => Some("partly_restored"),
            // The findings are in order of precedence.
            Action::Original => report.reasons.first().map(|r| r.as_str()),
        };
        Self {
            action: report.action,
            reasons,
            note,
        }
    }
}
