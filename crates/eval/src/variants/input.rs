//! The input-only pipeline as two arms. Both send the original request with
//! its exact repeats cleaned up; `input_local` also extracts, and
//! `input_assisted` also asks a helper for a brief of what cleanup left.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use zipthink_context::{Grant, Profile};
use zipthink_core::RunError;
use zipthink_runtime::{Input, InputOptions, InputRecord, Second, draft, plan_input};

use crate::{
    jobs::{Accepted, HelperPlan, HelperRoute, JobMode, Variant},
    variants::{
        Controls,
        brief::{MAX_HELPER_TOKENS, to_route},
        index, index_under,
    },
};

/// What one plan did, by stage: reason codes and counts, no content.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputStages {
    pub reasons: Vec<String>,
    /// Changes in the body that was sent, by transform.
    pub changes: BTreeMap<String, u32>,
    /// Proposed changes whose original bytes were sent after all.
    pub restored: u32,
}

impl InputStages {
    fn of(record: &InputRecord) -> Self {
        let mut stages = Self {
            reasons: record.reasons.iter().map(|&r| r.to_owned()).collect(),
            ..Self::default()
        };
        for change in &record.changes {
            match change.restored {
                true => stages.restored += 1,
                false => *stages.changes.entry(change.transform.into()).or_default() += 1,
            }
        }
        stages
    }

    fn unchanged(reason: &str) -> Self {
        Self {
            reasons: vec![reason.to_owned()],
            ..Self::default()
        }
    }
}

/// The body to send, why something was kept, and the stage record.
fn outcome(original: &[u8], input: Input) -> (Vec<u8>, Option<&'static str>, InputStages) {
    match input {
        Input::Original(reason) => (
            original.to_vec(),
            Some(reason),
            InputStages::unchanged(reason),
        ),
        Input::Verified(envelope, record) => (
            envelope.body().to_vec(),
            record.note,
            InputStages::of(&record),
        ),
    }
}

fn local(original: &[u8]) -> (Vec<u8>, Option<&'static str>, InputStages) {
    let input = match index(original) {
        Some(context) => plan_input(&context, &InputOptions::local()),
        None => Input::Original("unsupported_request"),
    };
    outcome(original, input)
}

/// Cleanup and extraction, both here: one main call and no helper.
pub(super) struct Local;

impl Variant for Local {
    fn id(&self) -> &str {
        "input_local"
    }

    fn modes(&self) -> &[JobMode] {
        &[JobMode::Offline, JobMode::Paid]
    }

    fn prepare(&self, original: &[u8], controls: &Controls) -> Result<Vec<u8>, RunError> {
        Ok(self.arm(original, controls)?.0)
    }

    fn arm(
        &self,
        original: &[u8],
        _: &Controls,
    ) -> Result<(Vec<u8>, Option<&'static str>), RunError> {
        let (body, note, _) = local(original);
        Ok((body, note))
    }

    fn stages(&self, original: &[u8]) -> Option<InputStages> {
        Some(local(original).2)
    }
}

/// Cleanup here, and at most one helper call for a brief of the rest.
pub(super) struct Assisted;

fn options(route: Option<&HelperRoute<'_>>) -> (Grant, InputOptions<'static>) {
    let grant = Grant {
        destinations: route.map(|r| r.destinations.clone()).unwrap_or_default(),
        ..Grant::default()
    };
    (grant, InputOptions::default())
}

/// Plans with `reply`, from the same bytes as the call that asked for it.
fn assisted(
    original: &[u8],
    route: &HelperRoute<'_>,
    reply: Option<&str>,
) -> Result<Accepted, &'static str> {
    let (grant, mut options) = options(Some(route));
    options.second = Second::Brief(to_route(route.connection), Profile::Labeled);
    let context = index_under(original, &grant).ok_or("unsupported_request")?;
    match draft(&context, &options).finish(reply.map(Ok)) {
        Input::Original(reason) => Err(reason),
        Input::Verified(envelope, record) => {
            let stages = InputStages::of(&record);
            Ok((envelope, record.note, Some(stages)))
        }
    }
}

impl Variant for Assisted {
    fn id(&self) -> &str {
        "input_assisted"
    }

    fn modes(&self) -> &[JobMode] {
        &[JobMode::Offline, JobMode::Paid]
    }

    /// The one a job freezes for `assisted` too.
    fn encoder(&self) -> Option<&str> {
        Some(zipthink_context::brief::VERSION)
    }

    fn helper(&self, original: &[u8], route: &HelperRoute<'_>) -> Result<HelperPlan, &'static str> {
        let (grant, mut options) = options(Some(route));
        options.second = Second::Brief(to_route(route.connection), Profile::Labeled);
        let context = index_under(original, &grant).ok_or("unsupported_request")?;
        let planned = draft(&context, &options);
        let Some(ask) = planned.ask() else {
            return Err(match planned.finish(None) {
                Input::Original(reason) => reason,
                Input::Verified(_, record) => record.note.unwrap_or("no_gain"),
            });
        };
        let (original, connection) = (original.to_vec(), route.connection.clone());
        let destinations = route.destinations.clone();
        Ok(HelperPlan {
            system: ask.system,
            user: ask.user,
            max_tokens: MAX_HELPER_TOKENS,
            scripted: ask.scripted,
            accept: Box::new(move |reply| {
                let route = HelperRoute {
                    connection: &connection,
                    destinations,
                };
                assisted(&original, &route, Some(reply))
            }),
        })
    }

    /// With no brief to ask for, the cleanup still goes out.
    fn unasked(&self, original: &[u8], route: &HelperRoute<'_>) -> Option<Accepted> {
        assisted(original, route, None).ok()
    }
}
