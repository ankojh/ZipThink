//! The `combined` and `adaptive` arms.
//!
//! `combined` (strategy `both`) is `compact` and `input_assisted` on one cell:
//! the compact request, then at most one helper brief of it, then the main
//! call, and at most one renderer call to explain the checked record. It sends
//! no repair, recovery or fallback; `run_pipeline` in the runtime has those.
//!
//! `adaptive` stands for the planner's selection. Nothing records the planner
//! history it needs yet, so it sends the original and says why.

use zipthink_core::RunError;
use zipthink_decision::ValidatedDecision;
use zipthink_fixtures::Scenario;
use zipthink_runtime::same_instructions;

use super::{Controls, compact::Compact, compact::decision, input::Assisted};
use crate::{
    cases::Case,
    jobs::{Accepted, Armed, HelperPlan, HelperRoute, JobMode, Variant},
};

/// A brief may not touch the compact instruction the main model answers to.
fn keep(armed: &[u8], accepted: Accepted) -> Result<Accepted, &'static str> {
    if same_instructions(armed, accepted.0.body()) {
        Ok(accepted)
    } else {
        Err("instruction_changed")
    }
}

pub(super) struct Combined;

impl Variant for Combined {
    fn id(&self) -> &str {
        "combined"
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

    fn encoder(&self) -> Option<&str> {
        Assisted.encoder()
    }

    fn helper(&self, armed: &[u8], route: &HelperRoute<'_>) -> Result<HelperPlan, &'static str> {
        let mut plan = Assisted.helper(armed, route)?;
        let (armed, accept) = (armed.to_vec(), plan.accept);
        plan.accept = Box::new(move |reply| keep(&armed, accept(reply)?));
        Ok(plan)
    }

    fn unasked(&self, armed: &[u8], route: &HelperRoute<'_>) -> Option<Accepted> {
        keep(armed, Assisted.unasked(armed, route)?).ok()
    }

    fn verdict(&self, case: &Case, reply: &[u8]) -> Result<Option<&'static str>, &'static str> {
        Compact.verdict(case, reply)
    }

    fn script(&self, case: &Case) -> Option<Scenario> {
        Compact.script(case)
    }

    fn renders(&self) -> bool {
        true
    }

    fn rendered(&self, case: &Case, reply: &[u8]) -> Option<ValidatedDecision> {
        decision(case, reply)
    }
}

pub(super) struct Adaptive;

impl Variant for Adaptive {
    fn id(&self) -> &str {
        "adaptive"
    }

    fn modes(&self) -> &[JobMode] {
        // A paid cell would only buy the direct answer a second time.
        &[JobMode::Offline]
    }

    fn arm(
        &self,
        original: &[u8],
        _: &Controls,
    ) -> Result<(Vec<u8>, Option<&'static str>), RunError> {
        Ok((original.to_vec(), Some("no_history")))
    }
}
