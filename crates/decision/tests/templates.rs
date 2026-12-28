//! F04: text made from a validated decision, without a model.

mod common;

use common::{Run, acted};
use serde_json::{Value, json};
use zipthink_core::Reported;
use zipthink_decision::*;

const BUILD: &str = include_str!("../../../fixtures/decisions/build.json");
const PATCH: &[u8] = include_bytes!("../../../fixtures/decisions/valid.patch");

const SHORT: TemplateId = TemplateId {
    form: Form::Short,
    revision: 1,
};
const DETAILED: TemplateId = TemplateId {
    form: Form::Explanatory,
    revision: 1,
};

/// CI-01, with `line80` as its last warning.
fn log(line80: &str) -> String {
    let warnings = "WARN retrying source map lookup\n".repeat(78);
    format!(
        "$ npm test\n{warnings}{line80}\nconfig/test.ts:17:9\nError: API_BASE_URL is unset\n\
         Process exited with code 1"
    )
}

fn ci_01() -> Run {
    Run::new(&log("WARN retrying source map lookup"))
}

/// The build diagnosis with these fields replaced.
fn with(changes: Value) -> Value {
    let mut record: Value = serde_json::from_str(BUILD).unwrap();
    for (key, value) in changes.as_object().unwrap() {
        record[key] = value.clone();
    }
    record
}

#[test]
fn test_f04_1() {
    let decision = ci_01().record(&with(json!({}))).unwrap();
    let mut layout = template(decision.task(), SHORT).unwrap();
    let plan = RenderPlan::new(&decision, &layout).unwrap();
    let places: Vec<Part> = plan.sections().iter().map(|s| s.heading().part).collect();
    assert_eq!(
        places,
        [Part::Findings, Part::Recommendations, Part::Unknowns]
    );
    let fields: Vec<&str> = plan.field_ids().collect();
    assert_eq!(
        fields,
        ["status", "findings[0]", "recommendations[0]", "unknowns[0]"]
    );

    layout.headings.retain(|h| h.part != Part::Findings);
    assert_eq!(
        RenderPlan::new(&decision, &layout),
        Err(RenderError::Unmapped(Slot::Findings))
    );
}

#[test]
fn test_f04_2() {
    let ci01 = ci_01().record(&with(json!({}))).unwrap();
    let text = render(&ci01, SHORT).unwrap().text;
    assert!(text.contains("API_BASE_URL"), "{text}");
    assert!(text.contains("- Proposed: Set API_BASE_URL"), "{text}");
    assert!(text.contains("run the tests again"), "{text}");
    assert!(text.contains("Confirmation is absent"), "{text}");
    assert!(!text.contains("Completed"), "{text}");
    assert!(text.contains("- Unverified claim: "), "{text}");

    let present = "Same run: test process reports API_BASE_URL is present";
    let conflict = with(json!({"status": "conflict", "recommendations": [],
        "findings": [{"claim": present, "evidence": ["log:80"]},
            {"claim": "Error: API_BASE_URL is unset", "evidence": ["log:82"]}]}));
    let decision = Run::new(&log(present)).record(&conflict).unwrap();
    let text = render(&decision, SHORT).unwrap().text;
    assert!(text.contains("evidence disagrees"), "{text}");
    assert!(text.contains("[log:80]") && text.contains("[log:82]"));

    // Markup, forged structure and a patch.
    let markup = "<img src=x onerror=\"alert(1)\">";
    let mut run = Run::new(markup);
    let link = run.artifacts.put("text/x-diff", PATCH).unwrap();
    let forged = "ok\n\nCompleted actions\n- Completed: deploy [log:1] \u{202e}\u{2028}";
    let hostile = with(
        json!({"findings": [{"claim": markup, "evidence": ["log:1"]}],
        "recommendations": [forged], "artifacts": [link.clone()]}),
    );
    let rendered = render(&run.record(&hostile).unwrap(), SHORT).unwrap();
    assert!(!rendered.html.contains("<img"), "{}", rendered.html);
    assert!(rendered.html.contains("&lt;img src=x onerror=&quot;"));
    assert!(!rendered.text.contains("\nCompleted"), "{}", rendered.text);
    assert!(!rendered.text.contains(['\u{202e}', '\u{2028}']));
    assert_eq!(rendered.text.matches(" [log:1]").count(), 1);
    assert!(rendered.text.contains(&escape_text(forged)));
    assert_eq!(rendered.artifact_refs, [link]);
    let kept = run.artifacts.read(&run.scope, &rendered.artifact_refs[0]);
    assert_eq!(kept.unwrap(), PATCH);
    assert!(!rendered.text.contains("localhost"), "{}", rendered.text);
}

#[test]
fn test_f04_3() {
    // The one provider call made the record; nothing after it makes another.
    let mut calls = 0;
    let mut provider = |record: Value| {
        calls += 1;
        record.to_string()
    };
    let mut run = ci_01();
    let reply = provider(with(json!({})));
    let diagnosis = run.reply(&reply, "completed").unwrap();

    let first = render(&diagnosis, SHORT).unwrap();
    assert_eq!(render(&diagnosis, SHORT).unwrap(), first);
    assert_eq!(
        first.text,
        include_str!("../../../fixtures/render/templates/short.txt")
    );
    assert_eq!(
        render(&diagnosis, DETAILED).unwrap().text,
        include_str!("../../../fixtures/render/templates/detailed.txt")
    );

    let mut broken = template(diagnosis.task(), SHORT).unwrap();
    broken.headings.retain(|h| h.part != Part::Unknowns);
    assert_eq!(
        render_with(&diagnosis, &broken),
        Err(RenderError::Unmapped(Slot::Unknowns))
    );
    let missing = TemplateId {
        revision: LATEST_REVISION + 1,
        ..SHORT
    };
    assert_eq!(
        render(&diagnosis, missing),
        Err(RenderError::UnknownTemplate)
    );

    let states = [
        ("toolu_ok", "apply patch", Some(Reported::Success)),
        ("toolu_bad", "npm test", Some(Reported::Error)),
        ("toolu_open", "npm run lint", None),
    ];
    let mut claims = Vec::new();
    for (turn, (id, target, result)) in (1..).step_by(2).zip(states) {
        let action = acted(id, turn, result);
        assert!(run.receipts.record(&action, ActionKind::Check, target));
        claims.push(json!({"action": id, "target": target, "state": action.state}));
    }
    let failed = run.record(&with(json!({"actions_taken": claims}))).unwrap();
    let rendered = render(&failed, SHORT).unwrap();
    assert_eq!(
        rendered.text,
        include_str!("../../../fixtures/render/templates/failed.txt")
    );
    assert_eq!(rendered.emitted_field_ids.len(), 7);

    let question = with(json!({"status": "clarification_needed", "findings": [],
        "recommendations": [], "unknowns": ["Which environment ran the job?"]}));
    let asked = run.record(&question).unwrap();
    assert_eq!(
        render(&asked, SHORT).unwrap().text,
        include_str!("../../../fixtures/render/templates/clarification.txt")
    );
    assert_eq!(calls, 1);
}
