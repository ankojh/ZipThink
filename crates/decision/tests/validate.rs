//! F03: what a reply must pass to be a validated decision.

use serde_json::{Value, json};
use zipthink_core::{
    ActionLog, ActionRef, EvidenceRef, NativeActionId, PrincipalId, ProjectId, Reported, RunId,
    SourceHandle, Trust,
};
use zipthink_decision::*;

const MISSING_ARRAY: &str = include_str!("../../../fixtures/decisions/invalid/missing-array.json");
const FAKE_ACTION: &str = include_str!("../../../fixtures/decisions/invalid/fake-action.json");
const CHANGED_UNIT: &str = include_str!("../../../fixtures/decisions/invalid/changed-unit.json");
const TRUNCATED: &str = include_str!("../../../fixtures/decisions/invalid/truncated.txt");

const LOG: &str = "Running tests.\n\
    ERROR API_BASE_URL was unset.\n\
    The request timed out after 15 ms.\n\
    The retry limit is 1,000 ms.\n\
    The cache was not enabled.\n\
    Unrelated: the disk was checked.";

struct Run {
    sources: SourceTexts,
    receipts: Receipts,
    artifacts: Artifacts,
    scope: ArtifactScope,
}

impl Run {
    fn new() -> Self {
        let scope = ArtifactScope {
            project: ProjectId::new("prj_test").unwrap(),
            principal: PrincipalId::new("prn_test").unwrap(),
            run: RunId::new("run_test").unwrap(),
        };
        let mut sources = SourceTexts::default();
        sources.insert("log", SourceHandle::new("src_fixture"), 1, LOG);
        Self {
            sources,
            receipts: Receipts::new(scope.project.clone(), None),
            artifacts: Artifacts::new(scope.clone()),
            scope,
        }
    }

    fn reply(&self, text: &str, stop: &str) -> Result<ValidatedDecision, ValidationFailure> {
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

    fn record(&self, record: &Value) -> Result<ValidatedDecision, ValidationFailure> {
        self.reply(&record.to_string(), "end_turn")
    }
}

fn succeeded(id: &str, turn: u32) -> ActionRef {
    let mut log = ActionLog::new(ProjectId::new("prj_test").unwrap(), None);
    let id = NativeActionId::new(id).unwrap();
    log.request(turn, id.clone());
    let evidence = EvidenceRef::new("evd_1").unwrap();
    log.result(
        turn + 1,
        &id,
        Reported::Success,
        Trust::TrustedExecutor,
        evidence,
    );
    log.actions().next().unwrap().clone()
}

fn record(changes: Value) -> Value {
    let mut record = json!({"version": "1", "task": "explain_ci_failure", "status": "diagnosed",
        "findings": [{"claim": "API_BASE_URL was unset.", "evidence": ["log:2"]}],
        "exceptions": [], "recommendations": [], "actions_taken": [],
        "unknowns": ["The result of a new test run is unknown."],
        "needs_context": [], "artifacts": []});
    for (key, value) in changes.as_object().unwrap() {
        record[key] = value.clone();
    }
    record
}

fn finding(claim: &str, lines: &str) -> Value {
    record(json!({"findings": [{"claim": claim, "evidence": [lines]}]}))
}

#[track_caller]
fn fails(
    result: Result<ValidatedDecision, ValidationFailure>,
    class: FailureClass,
    reason: Reason,
) {
    let failure = result.expect_err("must fail");
    assert_eq!(
        (failure.class, failure.error.reason),
        (class, reason),
        "{failure:?}"
    );
}

#[test]
fn test_f03_1() {
    use FailureClass::*;
    let run = Run::new();

    fails(
        run.reply(MISSING_ARRAY, "end_turn"),
        Repairable,
        Reason::Missing,
    );
    fails(
        run.reply("I can't help with that.", "refusal"),
        Terminal,
        Reason::Refused,
    );
    fails(
        run.reply(TRUNCATED, "max_tokens"),
        Terminal,
        Reason::Truncated,
    );
    let omitted = record(json!({"status": "incomplete", "findings": [],
        "needs_context": [{"ref": "log", "revision": 1}]}));
    fails(run.record(&omitted), MissingContext, Reason::MissingContext);

    // Valid JSON, with an action that nothing shows.
    fails(
        run.reply(FAKE_ACTION, "end_turn"),
        Rejected,
        Reason::UnprovenAction,
    );
    let prose = record(json!({"recommendations": ["I have rerun the tests."]}));
    fails(run.record(&prose), Rejected, Reason::UnprovenAction);
    // Nor is it sent to repair because it is also misshapen.
    let mut both: Value = serde_json::from_str(FAKE_ACTION).unwrap();
    both.as_object_mut().unwrap().remove("unknowns");
    fails(run.record(&both), Rejected, Reason::UnprovenAction);
    // A refusal written as a record is not repaired either.
    fails(
        run.record(&json!({"status": "refused"})),
        Terminal,
        Reason::Refused,
    );

    // Errors and debug output carry neither claim nor evidence text.
    let failure = run.reply(CHANGED_UNIT, "end_turn").expect_err("wrong unit");
    let shown = format!("{failure:?} {} {:?}", failure.error, run.sources);
    assert!(!shown.contains("timed out"), "{shown}");
    let valid = run.record(&record(json!({}))).unwrap();
    assert!(!format!("{valid:?}").contains("API_BASE_URL"));
}

#[test]
fn test_f03_2() {
    use FailureClass::Rejected;
    let mut run = Run::new();

    let quoted = run.record(&record(json!({}))).unwrap();
    assert!(quoted.fully_supported());
    assert_eq!(quoted.revisions().get("log"), Some(&1));

    // The right document, the wrong line.
    fails(
        run.record(&finding("API_BASE_URL was unset.", "log:6")),
        Rejected,
        Reason::Subject,
    );
    fails(
        run.record(&finding("The request timed out after 15 ms.", "log:99")),
        Rejected,
        Reason::UnresolvedSource,
    );
    fails(run.reply(CHANGED_UNIT, "end_turn"), Rejected, Reason::Unit);
    fails(
        run.record(&finding("The request timed out after 16 ms.", "log:3")),
        Rejected,
        Reason::Number,
    );
    fails(
        run.record(&finding("The cache was enabled.", "log:5")),
        Rejected,
        Reason::Polarity,
    );
    // An exact conversion is the same quantity, but only a paraphrase of it.
    let converted = run
        .record(&finding("Retries stop at 1 s.", "log:4"))
        .unwrap();
    assert!(!converted.fully_supported());

    // Unsupported prose is neither refuted nor verified.
    let prose = run
        .record(&finding("The environment was misconfigured.", "log:2"))
        .unwrap();
    assert_eq!(prose.findings().next().unwrap().1, Support::Uncertain);

    // A proposal never becomes a confirmed action without a receipt.
    let proposed = record(json!({"recommendations": ["Run npm test again."]}));
    assert!(run.record(&proposed).unwrap().actions_taken().is_empty());
    let claimed = record(json!({"status": "verified",
        "actions_taken": [{"action": "toolu_00", "target": "ci.yml", "state": "confirmed"},
            {"action": "toolu_01", "target": "npm test", "state": "confirmed"}]}));
    fails(run.record(&claimed), Rejected, Reason::UnprovenAction);
    // A change, then a check that passed after it.
    let changed = succeeded("toolu_00", 1);
    assert!(run.receipts.record(&changed, ActionKind::Change, "ci.yml"));
    let checked = succeeded("toolu_01", 3);
    assert!(run.receipts.record(&checked, ActionKind::Check, "npm test"));
    let verified = run.record(&claimed).unwrap();
    assert_eq!(verified.status(), Status::Verified);
    let mut unproven = claimed.clone();
    unproven["findings"][0]["claim"] = json!("The environment was misconfigured.");
    assert_eq!(run.record(&unproven).unwrap().status(), Status::Uncertain);
}
