//! One run over one log, and replies taken through the real checks.

use serde_json::{Value, json};
use zipthink_core::{
    ActionLog, ActionRef, EvidenceRef, NativeActionId, PrincipalId, ProjectId, Reported, RunId,
    SourceHandle, Trust,
};
use zipthink_decision::*;

pub struct Run {
    pub sources: SourceTexts,
    pub receipts: Receipts,
    pub artifacts: Artifacts,
    pub scope: ArtifactScope,
}

impl Run {
    pub fn new(log: &str) -> Self {
        let scope = ArtifactScope {
            project: ProjectId::new("prj_test").unwrap(),
            principal: PrincipalId::new("prn_test").unwrap(),
            run: RunId::new("run_test").unwrap(),
        };
        let mut sources = SourceTexts::default();
        sources.insert("log", SourceHandle::new("src_fixture"), 1, log);
        Self {
            sources,
            receipts: Receipts::new(scope.project.clone(), None),
            artifacts: Artifacts::new(scope.clone()),
            scope,
        }
    }

    pub fn reply(&self, text: &str, stop: &str) -> Result<ValidatedDecision, ValidationFailure> {
        let body = json!({"type": "message", "role": "assistant", "stop_reason": stop,
            "content": [{"type": "text", "text": text}],
            "usage": {"input_tokens": 10, "output_tokens": 10}});
        let profile = profile(Task::ExplainCiFailure, 1).unwrap();
        let generated = generate(profile, body.to_string().as_bytes(), true, &self.sources);
        let grounds = Grounds {
            sources: &self.sources,
            receipts: &self.receipts,
            artifacts: &self.artifacts,
            scope: &self.scope,
        };
        validate(generated.outcome, &grounds, &self.sources)
    }

    pub fn record(&self, record: &Value) -> Result<ValidatedDecision, ValidationFailure> {
        self.reply(&record.to_string(), "end_turn")
    }
}

/// A call asked for in `turn`, with the result a trusted executor reported.
pub fn acted(id: &str, turn: u32, result: Option<Reported>) -> ActionRef {
    let mut log = ActionLog::new(ProjectId::new("prj_test").unwrap(), None);
    let id = NativeActionId::new(id).unwrap();
    log.request(turn, id.clone());
    if let Some(reported) = result {
        let evidence = EvidenceRef::new("evd_1").unwrap();
        log.result(turn + 1, &id, reported, Trust::TrustedExecutor, evidence);
    }
    log.actions().next().unwrap().clone()
}

// Not every test binary uses it.
#[allow(dead_code)]
pub fn succeeded(id: &str, turn: u32) -> ActionRef {
    acted(id, turn, Some(Reported::Success))
}
