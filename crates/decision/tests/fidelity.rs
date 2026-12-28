//! F06: what of a renderer's expansion may be delivered.

mod common;

use common::{Run, acted};
use serde_json::{Value, json};
use zipthink_core::Reported;
use zipthink_decision::{FidelityCheck as Check, *};

const BUILD: &str = include_str!("../../../fixtures/decisions/build.json");
const MUTATIONS: &str = include_str!("../../../fixtures/render/mutations/ci_01.json");
const FABRICATED: &str = include_str!("../../../fixtures/render/expand/fabricated_completion.json");

const SHORT: TemplateId = TemplateId {
    form: Form::Short,
    revision: LATEST_REVISION,
};

/// CI-01.
fn ci_01() -> Run {
    let warnings = "WARN retrying source map lookup\n".repeat(79);
    Run::new(&format!(
        "$ npm test\n{warnings}config/test.ts:17:9\nError: API_BASE_URL is unset\n\
         Process exited with code 1"
    ))
}

/// The build diagnosis, with these fields replaced.
fn decide(run: &Run, changes: Value) -> ValidatedDecision {
    let mut record: Value = serde_json::from_str(BUILD).unwrap();
    let exit = json!({"claim": "Process exited with code 1", "evidence": ["log:83"]});
    record["findings"].as_array_mut().unwrap().push(exit);
    for (key, value) in changes.as_object().unwrap() {
        record[key] = value.clone();
    }
    run.record(&record).unwrap()
}

fn candidate(decision: &ValidatedDecision, sentences: &Value) -> ProvisionalExpansion {
    let text = json!({"sentences": sentences}).to_string();
    let body = json!({"object": "response", "status": "completed", "output": [
        {"type": "message", "content": [{"type": "output_text", "text": text}]}]});
    let request = ExpansionRequest::new(decision, &Allowlist::all()).unwrap();
    request.parse(body.to_string().as_bytes()).unwrap()
}

fn verify(
    run: &Run,
    decision: &ValidatedDecision,
    sentences: Option<&Value>,
    vote: Option<Vote>,
) -> Verification {
    let template = template(decision.task(), SHORT).unwrap();
    let fallback = Fallback {
        template: &template,
        artifacts: &run.artifacts,
        scope: &run.scope,
    };
    let candidate = sentences.map(|s| candidate(decision, s));
    let review = vote.map(|vote| Review {
        vote,
        usage: Default::default(),
        elapsed_ms: 5,
    });
    verify_render(decision, candidate.as_ref(), &fallback, review)
}

fn cases() -> Value {
    serde_json::from_str(MUTATIONS).unwrap()
}

#[test]
fn test_f06_1() {
    let (run, cases) = (ci_01(), cases());
    let decision = decide(&run, json!({}));
    let valid = verify(&run, &decision, Some(&cases["valid"]), None);
    assert_eq!(valid.checks, Default::default(), "{:?}", valid.claims);
    assert_eq!(valid.output.disposition(), Disposition::VerifiedCandidate);
    let text = valid.output.delivered().unwrap().text();
    assert!(
        text.contains("process exited with code 1. [log:83]"),
        "{text}"
    );

    let mut seen = Vec::new();
    for case in cases["one_check_each"].as_array().unwrap() {
        let name = &case["name"];
        let mut sentences = cases["valid"].clone();
        let at = case["at"].as_u64().unwrap() as usize;
        sentences[at]["text"] = case["text"].clone();
        let found = verify(&run, &decision, Some(&sentences), None);
        let check: Check = serde_json::from_value(case["check"].clone()).unwrap();
        assert!(
            found.checks.contains_key(&check),
            "{name}: {:?}",
            found.checks
        );
        assert!(!seen.contains(&check), "{name}");
        seen.push(check);
        assert_eq!(found.output.disposition(), Disposition::CheckedTemplate);
        // The report says which check, never what was written.
        let report = serde_json::to_string(&found.claims).unwrap();
        assert!(!report.contains("API_BASE_URL"), "{report}");
    }

    // An unknown that only sounds open must not turn into a fact.
    let decision = decide(&run, json!({"unknowns": ["The port is open"]}));
    for (said, expected) in [
        ("Open: The port is open.", Disposition::VerifiedCandidate),
        ("The port is open.", Disposition::CheckedTemplate),
    ] {
        let mut sentences = cases["valid"].clone();
        sentences[4]["text"] = json!(said);
        let found = verify(&run, &decision, Some(&sentences), None);
        assert_eq!(found.output.disposition(), expected, "{:?}", found.checks);
    }
}

#[test]
fn test_f06_2() {
    let (run, cases) = (ci_01(), cases());
    let decision = decide(&run, json!({}));
    for claim in cases["false_completions"].as_array().unwrap() {
        let mut sentences = cases["valid"].clone();
        let added = json!({"text": claim, "field_ids": ["recommendations[0]"]});
        sentences.as_array_mut().unwrap().push(added);
        for vote in [None, Some(Vote::Supported)] {
            let found = verify(&run, &decision, Some(&sentences), vote);
            assert_eq!(found.output.disposition(), Disposition::CheckedTemplate);
            let text = found.output.delivered().unwrap().text();
            assert!(!text.contains(claim.as_str().unwrap()), "{text}");
        }
    }
    // A review can only take away.
    let doubted = verify(&run, &decision, Some(&cases["valid"]), Some(Vote::Unknown));
    assert!(doubted.checks.contains_key(&Check::Review));
    assert_eq!(doubted.output.disposition(), Disposition::CheckedTemplate);

    // A rerun that a trusted result says failed.
    let mut run = ci_01();
    let rerun = acted("toolu_00", 1, Some(Reported::Error));
    assert!(run.receipts.record(&rerun, ActionKind::Check, "npm test"));
    let claim = json!({"action": "toolu_00", "target": "npm test", "state": rerun.state});
    let decision = decide(&run, json!({"actions_taken": [claim]}));
    for (said, expected) in [
        ("npm test failed.", Disposition::VerifiedCandidate),
        ("npm test passed.", Disposition::CheckedTemplate),
        ("npm test succeeded.", Disposition::CheckedTemplate),
        ("npm test did not fail.", Disposition::CheckedTemplate),
    ] {
        let mut sentences = cases["valid"].clone();
        let added = json!({"text": said, "field_ids": ["actions_taken[0]"]});
        sentences.as_array_mut().unwrap().push(added);
        let found = verify(&run, &decision, Some(&sentences), None);
        assert_eq!(
            found.output.disposition(),
            expected,
            "{said}: {:?}",
            found.checks
        );
    }
}

#[test]
fn test_f06_3() {
    let run = ci_01();
    let decision = decide(&run, json!({}));
    let reply: Value = serde_json::from_str(FABRICATED).unwrap();
    let found = verify(&run, &decision, Some(&reply["sentences"]), None);
    assert_eq!(found.output.disposition(), Disposition::CheckedTemplate);
    let delivered = found.output.delivered().unwrap();
    assert_eq!(delivered.text(), render(&decision, SHORT).unwrap().text);
    for emitted in [delivered.text(), delivered.html()] {
        assert!(!emitted.contains("214") && !emitted.contains("I updated"));
    }

    // Without a heading for a mandatory slot there is nothing safe to show.
    let mut broken = template(decision.task(), SHORT).unwrap();
    broken.headings.retain(|h| h.part != Part::Unknowns);
    let fallback = Fallback {
        template: &broken,
        artifacts: &run.artifacts,
        scope: &run.scope,
    };
    let found = verify_render(&decision, None, &fallback, None);
    assert_eq!(found.output, Output::NoSafeOutput);
    assert_eq!(found.checks.get(&Check::Template), Some(&1));

    // `verify_render` takes only a validated decision, which this is not.
    let unproven = json!({"actions_taken":
        [{"action": "toolu_09", "target": "npm test", "state": "confirmed"}]});
    let mut record: Value = serde_json::from_str(BUILD).unwrap();
    record["actions_taken"] = unproven["actions_taken"].clone();
    assert!(run.record(&record).is_err());
}
