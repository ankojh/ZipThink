//! Positions of tool calls, media and signed state in a native body.

use zipthink_core::{
    ActionLog, ActionState, EvidenceRef, NativeActionId, NativeEnvelope, ProjectId, Protocol,
    Reported, TraceId, Trust,
};
use zipthink_providers::anthropic::blocks::{self, Kind};

const REQUEST: &[u8] = include_bytes!("../../../fixtures/tools/request.json");

#[test]
fn test_b06_1() {
    let body = NativeEnvelope::parse(Protocol::AnthropicMessages, REQUEST).unwrap();
    let index = blocks::index(&body, &TraceId::generate().unwrap()).unwrap();
    let text = |span: std::ops::Range<usize>| std::str::from_utf8(&REQUEST[span]).unwrap();

    // Two calls of one tool, in input order, with their exact arguments.
    let calls: Vec<(&str, &str)> = index
        .blocks
        .iter()
        .filter(|b| b.kind == Kind::ToolUse)
        .map(|b| {
            let id = b.native_id.as_ref().unwrap().as_str();
            (id, text(b.input.clone().unwrap()))
        })
        .collect();
    let first = concat!(
        r#"{"patch":"@@\n-\tPRIVATE_OLD\n+\tPRIVATE_NEW\u0041","#,
        "\t\"n\":1.0}"
    );
    let second = r#"{ "patch" : "@@\n+\tsecond" }"#;
    assert_eq!(calls, [("toolu_a", first), ("toolu_b", second)]);

    use Kind::{Image, Signed, Text, ToolResult, ToolUse};
    let kinds: Vec<Kind> = index.blocks.iter().map(|b| b.kind).collect();
    let expected = [
        Text, Image, Signed, ToolUse, ToolUse, ToolResult, ToolResult, Image, ToolResult, Text,
    ];
    assert_eq!(kinds, expected);
    let nested = &index.blocks[7];
    assert!(text(nested.span.clone()).starts_with(r#"{"type":"image""#));

    // A repeated ID in the same turn cannot replace an earlier receipt.
    let id = NativeActionId::new("toolu_a").unwrap();
    let evidence = EvidenceRef::new("receipt.1").unwrap();
    let mut log = ActionLog::new(ProjectId::new("prj_test").unwrap(), None);
    assert!(log.request(1, id.clone()));
    let trusted = Trust::TrustedExecutor;
    log.result(2, &id, Reported::Success, trusted, evidence.clone());
    assert!(!log.request(1, id.clone()));
    let all: Vec<_> = log.actions().collect();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].state, ActionState::Confirmed);
    assert_eq!(all[0].evidence_ref, Some(evidence));
    // The same ID in a later turn is another action.
    assert!(log.request(3, id));
    assert_eq!(log.actions().count(), 2);
}
