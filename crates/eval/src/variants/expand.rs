//! The `template` and `expand` arms: the `compact` request, and then a final
//! text made from the validated decision. `template` writes it locally and
//! `expand` also asks a smaller model to explain the decision, once, after the
//! main answer. The explanation is scored only if `verify_render` accounts for
//! all of it by the decision; otherwise, and in `template`, the checked
//! template text is. A reply that does not validate is treated exactly as
//! `compact` treats it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zipthink_core::{PrincipalId, ProjectId, RunError, RunId};
use zipthink_decision::{
    ArtifactScope, Artifacts, Disposition, EXPANSION_PROMPT_VERSION, ExpansionRequest, Fallback,
    FidelityCheck, Form, LATEST_REVISION, ProvisionalExpansion, Rejected, TemplateId,
    ValidatedDecision, template, verify_render,
};
use zipthink_fixtures::Scenario;

use super::{Controls, compact, compact::Compact};
use crate::{
    cases::Case,
    checks::render::RenderCheck,
    jobs::{Armed, JobMode, Variant},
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
    /// The digest of the expansion, used or not.
    pub expansion: Option<String>,
    /// What the renderer's response reported; its charge is in the ledger.
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    /// What the final text is. Absent in rows from before it was checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disposition: Option<Disposition>,
    /// The checks that failed, and how often.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub checks: BTreeMap<FidelityCheck, u32>,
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
    /// A well-formed expansion. `disposition` says whether it was used.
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
            disposition: None,
            checks: BTreeMap::new(),
        }
    }
}

/// A record of which not even the template may be delivered.
pub(crate) const UNDELIVERABLE: &str = "no_safe_output";

/// The final text of a trial: the expansion if it verifies, else the template.
/// `None` if neither may be delivered. A job has no artifacts of its own, so a
/// decision that links one has none to read.
pub(crate) fn verified(
    decision: &ValidatedDecision,
    expansion: Option<&ProvisionalExpansion>,
    rendering: &mut Rendering,
) -> Option<(Option<String>, RenderCheck)> {
    let scope = ArtifactScope {
        project: ProjectId::new("eval").ok()?,
        principal: PrincipalId::new("eval").ok()?,
        run: RunId::new("eval").ok()?,
    };
    let fallback = Fallback {
        template: &template(decision.task(), TEMPLATE)?,
        artifacts: &Artifacts::new(scope.clone()),
        scope: &scope,
    };
    // No judge is asked: a comparison makes no further paid call.
    let found = verify_render(decision, expansion, &fallback, None);
    let check = RenderCheck::of(&found, expansion.is_some());
    rendering.disposition = Some(check.disposition);
    rendering.checks = check.checks.clone();
    let text = found.output.delivered().map(|text| text.text().to_owned());
    Some((text, check))
}

/// The stand-in reply of an offline run's renderer: each field as the prompt
/// asks for it.
pub(crate) fn scripted(request: &ExpansionRequest) -> Result<ProvisionalExpansion, Rejected> {
    let sent: Value = serde_json::from_str(request.user()).map_err(|_| Rejected::Malformed)?;
    let part = |of: &Value, key: &str| of[key].as_str().unwrap_or_default().to_owned();
    let status = &sent["status"];
    let line = [part(status, "wording"), part(status, "confirmation")].join(" ");
    let mut sentences = vec![json!({"text": line.trim(), "field_ids": [status["id"]]})];
    for field in sent["fields"].as_array().into_iter().flatten() {
        let exception = field["section"] == "exceptions";
        let start = if exception { "Exception, " } else { "" };
        let said = part(field, "text") + &part(field, "placeholder");
        let text = format!("{start}{}: {said}", part(field, "label"));
        sentences.push(json!({"text": text, "field_ids": [field["id"]]}));
    }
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

    fn rendered(&self, case: &Case, reply: &[u8]) -> Option<ValidatedDecision> {
        compact::decision(case, reply)
    }
}
