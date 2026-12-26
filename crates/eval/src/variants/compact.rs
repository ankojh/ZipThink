//! The `compact` arm: the selected main model is asked for a decision record
//! in place of its usual prose. It is compared only; nothing delivers a record.
//! A cell's verdict is what the validator found, with no receipts or
//! artifacts, and no repair is sent: a record it rejects is a paid failure.

use serde_json::json;
use zipthink_core::{
    ErrorCode, HandleSource, NativeEnvelope, OsHandles, PrincipalId, ProjectId, Protocol, RunError,
    RunId,
};
use zipthink_decision::{
    ArtifactScope, Artifacts, Asked, ClientContract, FailureClass, Generated, Grounds,
    NativeReason, Place, Prepared, Reason, Receipts, RequestContext, SourceLabel, SourceTexts,
    Task, ValidatedDecision, ValidationFailure, generate, prepare, profile, validate,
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
/// [`crate::variants::original_request`] and its text.
fn sources(case: &Case) -> Vec<(SourceLabel, &str)> {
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
            found.push((label, text.unwrap_or_default()));
        }
    }
    found
}

/// The case's sources as a validator reads them.
fn texts(case: &Case) -> Option<SourceTexts> {
    let mut texts = SourceTexts::default();
    for (label, text) in sources(case) {
        texts.insert(&label.alias, OsHandles.handle()?, label.revision, text);
    }
    Some(texts)
}

/// Reads the reply of a compact request of `case`, for a validator. `None` if
/// its task has no profile or no handle can be issued.
pub fn read(case: &Case, reply: &[u8]) -> Option<Generated> {
    let (task, _) = contract(case);
    // The job read the whole body before it got here.
    Some(generate(
        profile(task, PROFILE_VERSION)?,
        reply,
        true,
        &texts(case)?,
    ))
}

/// The decision a reply holds, if it passes every check.
pub(super) fn decision(case: &Case, reply: &[u8]) -> Option<ValidatedDecision> {
    checked(case, reply)?.ok()
}

/// A reply taken through the validator.
fn checked(case: &Case, reply: &[u8]) -> Option<Result<ValidatedDecision, ValidationFailure>> {
    let outcome = read(case, reply)?.outcome;
    // A job has no actions or artifacts of its own.
    let scope = ArtifactScope {
        project: ProjectId::new("eval").ok()?,
        principal: PrincipalId::new("eval").ok()?,
        run: RunId::new("eval").ok()?,
    };
    let receipts = Receipts::new(scope.project.clone(), None);
    let artifacts = Artifacts::new(scope.clone());
    let texts = texts(case)?;
    let grounds = Grounds {
        sources: &texts,
        receipts: &receipts,
        artifacts: &artifacts,
        scope: &scope,
    };
    Some(validate(outcome, &grounds, &texts))
}

/// The cell's verdict on a reply: the reason noted on a completed cell, or the
/// one it failed with.
fn judge(case: &Case, reply: &[u8]) -> Option<Result<Option<&'static str>, &'static str>> {
    Some(match checked(case, reply)? {
        Ok(decision) if decision.fully_supported() => Ok(None),
        Ok(_) => Ok(Some(UNVERIFIED)),
        Err(failure) => match (failure.class, failure.error.reason) {
            (FailureClass::MissingContext, _) => Ok(Some("missing_context")),
            (FailureClass::Rejected, _) => Err(REJECTED),
            // Scored like a refusal of any other arm: a case may call for one.
            (_, Reason::Refused) => Ok(Some("refusal")),
            (_, Reason::Truncated) => Err(LIMIT),
            (_, Reason::Incomplete) => Err(INCOMPLETE),
            (_, Reason::NativeAction) => Err(ACTION),
            _ => Err(MALFORMED),
        },
    })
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
const REJECTED: &str = "answer_rejected";
/// A completed cell whose record states something nothing has verified. The
/// case's own checks still decide its score, as they do for prose, which
/// nobody verifies either.
const UNVERIFIED: &str = "claims_unverified";
const WRONG_ANSWERS: [&str; 6] = [
    LIMIT,
    INCOMPLETE,
    ACTION,
    MALFORMED,
    REJECTED,
    super::expand::UNDELIVERABLE,
];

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
        judge(case, reply).unwrap_or(Err("answer_unreadable"))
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
