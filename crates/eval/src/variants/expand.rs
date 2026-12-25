//! The `template` and `expand` arms: the `compact` request, and then a final
//! text made from the validated decision. `template` writes it locally and
//! `expand` also asks a smaller model to explain the decision, once, after the
//! main answer. That explanation stays provisional: the template text is what
//! is scored in both arms. A reply that does not validate is treated exactly
//! as `compact` treats it.

use serde::{Deserialize, Serialize};
use serde_json::json;
use zipthink_core::RunError;
use zipthink_decision::{
    EXPANSION_PROMPT_VERSION, ExpansionRequest, Form, LATEST_REVISION, ProvisionalExpansion,
    Rejected, TemplateId, ValidatedDecision, render,
};
use zipthink_fixtures::Scenario;

use super::{Controls, compact, compact::Compact};
use crate::{
    cases::Case,
    jobs::{Armed, JobMode, Rendered, Variant},
};

const TEMPLATE: TemplateId = TemplateId {
    form: Form::Short,
    revision: LATEST_REVISION,
};

/// Where a trial's final text came from and what became of the expansion. It
/// holds no content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rendering {
    /// The digest of the validated decision.
    pub decision: String,
    /// The renderer's instruction. `None` for an arm that asks no renderer.
    pub prompt_version: Option<String>,
    pub state: RenderState,
    /// Why a reply was rejected.
    pub rejection: Option<Rejected>,
    /// The digest of the provisional expansion, whose text is not kept.
    pub expansion: Option<String>,
    /// What the renderer's response reported; its charge is in the ledger.
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderState {
    /// The template alone: no renderer is asked.
    Template,
    /// The destination may not be sent a field the decision needs.
    Blocked,
    /// No call left the process.
    NotSent,
    TimedOut,
    Failed,
    Rejected,
    /// A well-formed expansion, not verified.
    Succeeded,
    /// An offline job's stand-in: no model and nothing sent.
    Scripted,
}

impl Rendering {
    pub(crate) fn of(decision: &ValidatedDecision, asks: bool) -> Self {
        Self {
            decision: decision.digest(),
            prompt_version: asks.then(|| EXPANSION_PROMPT_VERSION.to_owned()),
            state: if asks {
                RenderState::NotSent
            } else {
                RenderState::Template
            },
            rejection: None,
            expansion: None,
            input_tokens: None,
            output_tokens: None,
        }
    }
}

/// The stand-in reply of an offline run's renderer.
pub(crate) fn scripted(request: &ExpansionRequest) -> Result<ProvisionalExpansion, Rejected> {
    let sentences: Vec<_> = request
        .field_ids()
        .take(64)
        .map(|id| json!({"text": "Scripted explanation.", "field_ids": [id]}))
        .collect();
    let text = json!({ "sentences": sentences }).to_string();
    let body = json!({"stop_reason": "end_turn", "content": [{"type": "text", "text": text}]});
    request.parse(body.to_string().as_bytes())
}

pub(super) struct Render {
    /// Whether it also asks a renderer.
    pub(super) expand: bool,
}

impl Variant for Render {
    fn id(&self) -> &str {
        if self.expand { "expand" } else { "template" }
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

    fn renders(&self) -> bool {
        self.expand
    }

    fn rendered(&self, case: &Case, reply: &[u8]) -> Option<Rendered> {
        let decision = compact::decision(case, reply)?;
        let text = render(&decision, TEMPLATE).ok()?.text;
        Some(Rendered { decision, text })
    }
}
