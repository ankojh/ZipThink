//! F01: the record, each task's obligations, artifacts and client formats.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zipthink_core::{
    ActionLog, ActionRef, EvidenceRef, NativeActionId, NativeEnvelope, PrincipalId, ProjectId,
    Protocol, Reported, RunId, SourceHandle, Trust, capability::NativeFeatures,
};
use zipthink_decision::*;

const BUILD: &str = include_str!("../../../fixtures/decisions/build.json");
const UNKNOWN_STATUS: &str = include_str!("../../../fixtures/decisions/unknown-status.json");
const ABSENT_CAVEAT: &str = include_str!("../../../fixtures/decisions/absent-caveat.json");
const DANGLING: &str = include_str!("../../../fixtures/decisions/dangling-artifact.json");
const CLIENT: &[u8] = include_bytes!("../../../fixtures/decisions/incompatible-client.json");
const PATCH: &[u8] = include_bytes!("../../../fixtures/decisions/valid.patch");
const SCHEMA: &str = include_str!("../../../contracts/v1/decision.schema.json");

fn build() -> Value {
    serde_json::from_str(BUILD).unwrap()
}

/// CI-01 with these fields replaced.
fn with(changes: Value) -> Value {
    let mut record = build();
    for (key, value) in changes.as_object().unwrap() {
        record[key] = value.clone();
    }
    record
}

fn parse(record: &Value) -> Result<DecisionV1, DecisionError> {
    DecisionV1::parse(record.to_string().as_bytes())
}

fn refusal(path: &str, reason: Reason) -> DecisionError {
    DecisionError {
        path: path.into(),
        reason,
    }
}

/// What one run can prove: the CI log, no actions and no artifacts.
struct Run {
    sources: BTreeMap<String, ResolvedSource>,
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
        let log = ResolvedSource {
            handle: SourceHandle::new("src_fixture"),
            revision: 1,
            lines: 10_004,
        };
        Self {
            sources: BTreeMap::from([("log".to_owned(), log)]),
            receipts: Receipts::new(scope.project.clone(), None),
            artifacts: Artifacts::new(scope.clone()),
            scope,
        }
    }

    fn check(&self, record: &Value) -> Result<(), DecisionError> {
        let record = parse(record)?;
        let grounds = Grounds {
            sources: &self.sources,
            receipts: &self.receipts,
            artifacts: &self.artifacts,
            scope: &self.scope,
        };
        profile(record.task, 1).unwrap().check(&record, &grounds)
    }
}

/// One tool call of `turn` that succeeded, as a trusted executor reports it.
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

#[test]
fn test_f01_1() {
    let schema = jsonschema::validator_for(&serde_json::from_str(SCHEMA).unwrap()).unwrap();
    let record = DecisionV1::parse(BUILD.as_bytes()).unwrap();
    let written: Value = serde_json::to_value(&record).unwrap();
    assert_eq!(written, build());
    assert_eq!(written["version"], "1");
    assert!(schema.is_valid(&written));
    assert!(record.actions_taken.is_empty());
    assert_eq!(Run::new().check(&build()), Ok(()));
    assert!(!format!("{record:?}").contains("API_BASE_URL"));

    let finding = json!([{"claim": "It failed.", "evidence": []}]);
    let unsupported = with(json!({"findings": finding}));
    assert!(!schema.is_valid(&unsupported));
    let error = parse(&unsupported).unwrap_err();
    assert_eq!(
        error,
        refusal("findings[0].evidence", Reason::EmptyEvidence)
    );

    // A newer major version is named as such, whatever else it holds.
    let newer = with(json!({"version": "2", "new_field": 1}));
    assert!(!schema.is_valid(&newer));
    let error = parse(&newer).unwrap_err();
    assert_eq!(error, refusal("version", Reason::UnsupportedVersion));

    let unknown: Value = serde_json::from_str(UNKNOWN_STATUS).unwrap();
    assert!(!schema.is_valid(&unknown));
    let error = parse(&unknown).unwrap_err();
    assert_eq!(error, refusal("status", Reason::UnknownValue));

    // A refusal names the object, never the text it refused.
    let secret = with(json!({"sk-SYNTHETIC-MARKER": true}));
    assert!(!schema.is_valid(&secret));
    let error = parse(&secret).unwrap_err();
    assert_eq!(error, refusal("", Reason::UnknownField));
    assert!(!format!("{error} {error:?}").contains("MARKER"));
    let twice = BUILD.replacen('{', r#"{"status": "verified","#, 1);
    let error = DecisionV1::parse(twice.as_bytes()).unwrap_err();
    assert_eq!(error.reason, Reason::Malformed);
}

#[test]
fn test_f01_2() {
    let mut run = Run::new();
    let absent: Value = serde_json::from_str(ABSENT_CAVEAT).unwrap();
    assert_eq!(
        run.check(&absent),
        Err(refusal("unknowns", Reason::Required))
    );

    // Missing context is never complete.
    let wanted = json!([{"ref": "log", "revision": 1}]);
    let waiting = with(json!({"needs_context": wanted}));
    assert_eq!(
        run.check(&waiting),
        Err(refusal("needs_context", Reason::Forbidden))
    );
    let incomplete = with(json!({"status": "incomplete", "needs_context": wanted}));
    assert_eq!(run.check(&incomplete), Ok(()));
    let profile = profile(Task::ExplainCiFailure, 1).unwrap();
    assert!(!profile.rule(Status::Incomplete).unwrap().complete);
    let early = profile.transition(Some(Status::Incomplete), Status::Verified);
    assert_eq!(early, Err(refusal("status", Reason::Transition)));
    let refused = profile.transition(Some(Status::Refused), Status::Diagnosed);
    assert_eq!(refused, Err(refusal("status", Reason::Transition)));

    let cited = |source: &str| {
        let findings = json!([{"claim": "The limit is 50 ms.", "evidence": [source]}]);
        with(json!({"task": "cited_answer", "status": "answered", "findings": findings}))
    };
    assert_eq!(run.check(&cited("log:82")), Ok(()));
    for missing in ["other:82", "log:10005"] {
        let error = refusal("findings[0].evidence[0]", Reason::UnresolvedSource);
        assert_eq!(run.check(&cited(missing)), Err(error));
    }

    // A claimed action holds only on a receipt with its ID and target.
    let claim = |action: &str, target: &str| json!({"action": action, "target": target, "state": "confirmed"});
    let claimed = |actions: Value| with(json!({"actions_taken": actions}));
    let edit = claimed(json!([claim("edit", "config/test.ts")]));
    let unproven = Err(refusal("actions_taken[0]", Reason::UnprovenAction));
    assert_eq!(run.check(&edit), unproven);
    let read = succeeded("read", 1);
    run.receipts
        .record(&read, ActionKind::Check, "config/test.ts");
    assert_eq!(run.check(&edit), unproven);
    let change = succeeded("edit", 3);
    run.receipts
        .record(&change, ActionKind::Change, "config/test.ts");
    assert_eq!(run.check(&edit), Ok(()));
    let elsewhere = claimed(json!([claim("edit", "config/prod.ts")]));
    assert_eq!(run.check(&elsewhere), unproven);

    // Verified needs a check after the change; an earlier read is not one.
    let verified = |actions: Value| with(json!({"status": "verified", "actions_taken": actions}));
    let stale = verified(json!([
        claim("edit", "config/test.ts"),
        claim("read", "config/test.ts")
    ]));
    let unverified = Err(refusal("actions_taken", Reason::Unverified));
    assert_eq!(run.check(&stale), unverified);
    let test = succeeded("test", 5);
    run.receipts.record(&test, ActionKind::Check, "npm test");
    let done = verified(json!([
        claim("edit", "config/test.ts"),
        claim("test", "npm test")
    ]));
    assert_eq!(run.check(&done), Ok(()));
}

#[test]
fn test_f01_3() {
    let mut run = Run::new();
    assert!(PATCH.contains(&b'\t') && !PATCH.ends_with(b"\n"));
    let link = run.artifacts.put("text/x-diff", PATCH).unwrap();
    assert_eq!(link.length, PATCH.len() as u64);
    let record = with(json!({"artifacts": [link]}));
    assert_eq!(run.check(&record), Ok(()));
    assert_eq!(
        parse(&record).unwrap().artifacts,
        std::slice::from_ref(&link)
    );
    assert_eq!(run.artifacts.read(&run.scope, &link), Ok(PATCH));

    let embedded = String::from_utf8(PATCH.to_vec()).unwrap();
    let repeated = with(json!({"artifacts": [link], "recommendations": [embedded]}));
    let error = refusal("artifacts[0]", Reason::ArtifactInProse);
    assert_eq!(run.check(&repeated), Err(error));

    // Unknown, altered and foreign look alike.
    let unavailable = Err(refusal("artifacts[0]", Reason::UnavailableArtifact));
    let dangling: Value = serde_json::from_str(DANGLING).unwrap();
    assert_eq!(run.check(&dangling), unavailable);
    let mut altered = link.clone();
    altered.sha256 = "0".repeat(64);
    assert_eq!(
        run.check(&with(json!({"artifacts": [altered]}))),
        unavailable
    );
    let mut foreign = run.scope.clone();
    foreign.run = RunId::new("run_other").unwrap();
    assert!(run.artifacts.read(&foreign, &link).is_err());

    let client = ClientContract {
        executable_output: Asked::No,
        versions: vec![2, 1],
        audience: Audience::Agent,
        ..ClientContract::default()
    };
    let native = |body: &[u8]| {
        let request = NativeEnvelope::parse(Protocol::OpenaiResponses, body).unwrap();
        client.clone().with_request(&NativeFeatures::of(&request))
    };
    let negotiated = |client: &ClientContract| negotiate(Task::ExplainCiFailure, client);
    let plain = native(br#"{"model":"m","max_output_tokens":1,"store":false,"input":[]}"#);
    assert!(matches!(
        negotiated(&plain),
        Negotiation::Decision { profile, .. } if profile.version == 1
    ));
    // A strict schema that forbids extra fields gets no wrapper.
    let only = |reason| Negotiation::NativeOnly(reason);
    assert_eq!(
        negotiated(&native(CLIENT)),
        only(NativeReason::StrictSchema)
    );
    let unknown = ClientContract::default();
    assert_eq!(negotiated(&unknown), only(NativeReason::UnknownContract));
    let newer = ClientContract {
        versions: vec![2],
        ..plain
    };
    assert_eq!(negotiated(&newer), only(NativeReason::UnsupportedVersion));
}
