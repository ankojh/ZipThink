//! The `handoff` arm: the `compact` request, and the validated decision handed
//! on as a record with no renderer call. The content of the envelope is what is
//! scored, by the checks every other arm's answer passes; the recipient of a
//! comparison is authorized for no source. A reply that does not validate is
//! treated exactly as `compact` treats it.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;
use zipthink_core::RunError;
use zipthink_decision::{Audience, HandoffV1, RecipientScope};
use zipthink_fixtures::Scenario;

use super::{Controls, compact, compact::Compact};
use crate::{
    cases::Case,
    jobs::{Armed, JobMode, Variant},
};

pub(super) struct Handoff;

impl Variant for Handoff {
    fn id(&self) -> &str {
        "handoff"
    }

    fn modes(&self) -> &[JobMode] {
        Compact.modes()
    }

    fn arm_for(
        &self,
        original: &[u8],
        controls: &Controls,
        case: &Case,
    ) -> Result<Armed, RunError> {
        Compact.arm_for(original, controls, case)
    }

    fn verdict(&self, case: &Case, reply: &[u8]) -> Result<Option<&'static str>, &'static str> {
        Compact.verdict(case, reply)
    }

    fn script(&self, case: &Case) -> Option<Scenario> {
        Compact.script(case)
    }

    fn record(&self, case: &Case, reply: &[u8]) -> Option<String> {
        let decision = compact::decision(case, reply)?;
        let scope = RecipientScope {
            audience: Audience::Agent,
            project: "eval".into(),
            principal: "eval".into(),
            session: None,
        };
        let sent = HandoffV1::new(&decision, scope, &BTreeSet::new(), &BTreeMap::new());
        // The fields under the names a decision record uses for them.
        let mut content = serde_json::to_value(&sent.decision).ok()?;
        content["status"] = json!(sent.status);
        content["unknowns"] = json!(sent.unknowns);
        Some(content.to_string())
    }
}
