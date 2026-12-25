//! The `compact` arm: the selected main model is asked for a decision record
//! in place of its usual prose. It is compared only; nothing delivers a record,
//! and it is a candidate until a validator has checked it.

use std::collections::BTreeMap;

use serde_json::json;
use zipthink_core::{ErrorCode, HandleSource, NativeEnvelope, OsHandles, Protocol, RunError};
use zipthink_decision::{
    Asked, ClientContract, Generated, NativeReason, Outcome, Place, Prepared, RequestContext,
    ResolvedSource, SourceLabel, Task, generate, prepare, profile,
};
use zipthink_fixtures::Scenario;

use crate::{
    cases::{Case, Part, Speaker, TaskProfile},
    jobs::{Armed, CellState, JobCell, JobMode, Variant, variant_error},
    variants::Controls,
};

/// The revision of every source of a case.
const REVISION: u32 = 1;
/// The newest profile version this arm opts into.
const PROFILE_VERSION: u32 = 1;

/// The task of a case and what its client can take. `None` for a task with no
/// profile. A case that expects exact or schema-bound output is a client that
/// needs it, so only that fact is read from the expectations.
fn contract(case: &Case) -> (Task, ClientContract) {
    let spec = case.spec();
    let mut client = ClientContract {
        strict_schema: Asked::No,
        json_only: Asked::No,
        executable_output: Asked::No,
        tools: Asked::No,
        versions: vec![PROFILE_VERSION],
        ..ClientContract::default()
    };
    let task = match spec.profile {
        TaskProfile::Diagnosis => Task::ExplainCiFailure,
        TaskProfile::CitedAnswer => Task::CitedAnswer,
        TaskProfile::Review => Task::Review,
        TaskProfile::ShortAnswer => Task::ShortAnswer,
        TaskProfile::Json => {
            client.json_only = Asked::Yes;
            Task::ShortAnswer
        }
        TaskProfile::Patch => {
            client.executable_output = Asked::Yes;
            Task::ShortAnswer
        }
        // What reads these answers is not known.
        TaskProfile::Handoff | TaskProfile::Gateway => {
            client = ClientContract::default();
            Task::ShortAnswer
        }
    };
    if spec.expected.output_schema.is_some() {
        client.strict_schema = Asked::Yes;
    }
    if spec.expected.exact_output.is_some() && client.executable_output != Asked::Yes {
        client.json_only = Asked::Yes;
    }
    (task, client)
}

fn native_reason(reason: NativeReason) -> &'static str {
    match reason {
        NativeReason::StrictSchema => "strict_schema",
        NativeReason::JsonOnly => "json_only",
        NativeReason::ExecutableOutput => "executable_output",
        NativeReason::Tools => "tools",
        NativeReason::UnsupportedVersion => "unsupported_version",
        NativeReason::CachedPrefix => "cached_prefix",
        NativeReason::UnsupportedRequest => "unsupported_request",
        // `UnknownContract`, and whatever is added later.
        _ => "unknown_contract",
    }
}

/// The case's part IDs as the aliases the model cites, with where each sits in
/// [`crate::variants::original_request`] and how many lines it has.
fn sources(case: &Case) -> Vec<(SourceLabel, u32)> {
    let (mut system, mut message) = (0, 0);
    let mut found = Vec::new();
    for turn in &case.spec().public.messages {
        let in_system = turn.role == Speaker::System;
        message += u32::from(!in_system);
        let mut block = 0;
        for part in &turn.parts {
            let place = if in_system {
                system += 1;
                Place {
                    message: None,
                    block: system,
                }
            } else {
                block += 1;
                Place {
                    message: Some(message),
                    block,
                }
            };
            let (id, text) = match part {
                Part::Text { id, text, .. } => (id, Some(text.as_str())),
                Part::Attachment { id, .. } => (id, case.source(id)),
                Part::ToolResult { id, content, .. } => (id, Some(content.as_str())),
                Part::ToolCall { .. } => continue,
            };
            let label = SourceLabel {
                alias: id.clone(),
                revision: REVISION,
                place,
            };
            let lines = text.map_or(0, |t| t.lines().count());
            found.push((label, u32::try_from(lines).unwrap_or(u32::MAX)));
        }
    }
    found
}

/// Reads the reply of a compact request of `case`, for a validator. `None` if
/// its task has no profile or no handle can be issued.
pub fn read(case: &Case, reply: &[u8]) -> Option<Generated> {
    let (task, _) = contract(case);
    let aliases: BTreeMap<String, ResolvedSource> = sources(case)
        .into_iter()
        .map(|(label, lines)| {
            let source = ResolvedSource {
                handle: OsHandles.handle()?,
                revision: label.revision,
                lines,
            };
            Some((label.alias, source))
        })
        .collect::<Option<_>>()?;
    // The job read the whole body before it got here.
    Some(generate(
        profile(task, PROFILE_VERSION)?,
        reply,
        true,
        &aliases,
    ))
}

/// Whether the model answered and the answer is not what was asked for. Its
/// cell failed, but its outcome is known: a paid failure of the arm, which a
/// comparison has to count rather than leave out.
pub(crate) fn wrong_answer(cell: &JobCell) -> bool {
    let reason = cell.reason.as_deref().unwrap_or_default();
    cell.state == CellState::Failed && WRONG_ANSWERS.contains(&reason)
}

const LIMIT: &str = "answer_limit";
const INCOMPLETE: &str = "answer_incomplete";
const ACTION: &str = "native_action";
const MALFORMED: &str = "answer_malformed";
const WRONG_ANSWERS: [&str; 4] = [LIMIT, INCOMPLETE, ACTION, MALFORMED];

pub(super) struct Compact;

impl Variant for Compact {
    fn id(&self) -> &str {
        "compact"
    }

    fn modes(&self) -> &[JobMode] {
        &[JobMode::Offline, JobMode::Paid]
    }

    fn arm_for(&self, original: &[u8], _: &Controls, case: &Case) -> Result<Armed, RunError> {
        let native = NativeEnvelope::parse(Protocol::AnthropicMessages, original)
            .map_err(|_| variant_error(ErrorCode::Unsupported))?;
        let (task, client) = contract(case);
        let labels: Vec<SourceLabel> = sources(case).into_iter().map(|(l, _)| l).collect();
        // No capability row certifies the schema for a live model, so the
        // reply format is never set: the text contract applies.
        let prepared = prepare(&RequestContext {
            native: &native,
            client: &client,
            task,
            sources: &labels,
            structured: None,
        });
        Ok(match prepared {
            Prepared::Compact { body, binding, .. } => Armed {
                sent: body,
                note: None,
                contract: Some(binding),
            },
            Prepared::Native(reason) => Armed {
                sent: original.to_vec(),
                note: Some(native_reason(reason)),
                contract: None,
            },
        })
    }

    fn verdict(&self, case: &Case, reply: &[u8]) -> Result<Option<&'static str>, &'static str> {
        let generated = read(case, reply).ok_or("answer_unreadable")?;
        match generated.outcome {
            // Dropped until a validator takes it over.
            Outcome::Candidate(_) => Ok(None),
            Outcome::MissingContext(_) => Ok(Some("missing_context")),
            // Scored like a refusal of any other arm: a case may call for one.
            Outcome::Refusal => Ok(Some("refusal")),
            Outcome::Limit => Err(LIMIT),
            Outcome::Incomplete => Err(INCOMPLETE),
            Outcome::NativeAction => Err(ACTION),
            Outcome::Malformed(_) => Err(MALFORMED),
        }
    }

    /// A well-formed record that claims nothing.
    fn script(&self, case: &Case) -> Option<Scenario> {
        let (task, _) = contract(case);
        let record = json!({"version": "1", "task": task, "status": "uncertain",
            "findings": [], "exceptions": [], "recommendations": [], "actions_taken": [],
            "unknowns": ["Scripted answer."], "needs_context": [], "artifacts": []});
        let message = json!({"type": "message", "role": "assistant", "stop_reason": "end_turn",
            "content": [{"type": "text", "text": record.to_string()}]});
        let script = json!({"version": 1, "name": "offline-compact", "steps": [{"id": "answer",
            "method": "POST", "path": "/v1/messages",
            "response": {"chunks": [{"text": message.to_string()}]}}]});
        Scenario::from_json(script.to_string().as_bytes()).ok()
    }
}
