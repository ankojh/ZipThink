//! F02: the compact request and how its reply is classified.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zipthink_core::{NativeEnvelope, Protocol, SourceHandle};
use zipthink_decision::*;

fn client() -> ClientContract {
    ClientContract {
        strict_schema: Asked::No,
        json_only: Asked::No,
        executable_output: Asked::No,
        tools: Asked::No,
        versions: vec![1],
        ..ClientContract::default()
    }
}

fn ask(body: &str, client: &ClientContract) -> Prepared {
    let native = NativeEnvelope::parse(Protocol::AnthropicMessages, body.as_bytes().to_vec());
    prepare(&RequestContext {
        native: &native.unwrap(),
        client,
        task: Task::ExplainCiFailure,
        sources: &[SourceLabel {
            alias: "log".into(),
            revision: 1,
            place: Place {
                message: Some(1),
                block: 2,
            },
        }],
        structured: None,
    })
}

#[test]
fn test_f02_1() {
    let body = r#"{"model":"m","max_tokens":900, "thinking":{"type":"adaptive"},
        "output_config":{"effort":"high"},
        "system":[{"type":"text","text":"Be careful.","cache_control":{"type":"ephemeral"}}],
        "messages":[{"role":"user","content":[{"type":"text","text":"Why?"},
        {"type":"text","text":"PRIVATE line 1\nPRIVATE line 2"}]}]}"#;
    let Prepared::Compact {
        body: sent,
        binding,
        ..
    } = ask(body, &client())
    else {
        panic!("a compact request");
    };
    assert_eq!(binding.format, TextFormat::TextContract);
    assert_eq!(binding.prompt_version, PROMPT_VERSION);

    // One block is added after the cached one; every other byte is the same.
    let sent = String::from_utf8(sent).unwrap();
    let kept = body.find("}}],").unwrap() + 2;
    assert!(sent.starts_with(&body[..kept]) && sent.ends_with(&body[kept..]));
    let value: Value = serde_json::from_str(&sent).unwrap();
    let added = value["system"][1]["text"].as_str().unwrap();
    assert!(added.contains("- log (revision 1): message 1, content block 2"));
    assert!(!added.contains("PRIVATE"), "{added}");
    let schema: Value =
        serde_json::from_str(include_str!("../../../contracts/v1/decision.schema.json")).unwrap();
    for field in schema["required"].as_array().unwrap() {
        assert!(added.contains(&format!("\"{}\"", field.as_str().unwrap())));
    }

    let exact = ClientContract {
        json_only: Asked::Yes,
        ..client()
    };
    assert!(matches!(
        ask(body, &exact),
        Prepared::Native(NativeReason::JsonOnly)
    ));
    let tools = body.replacen(r#""model""#, r#""tools":[{"name":"run"}],"model""#, 1);
    assert!(matches!(
        ask(&tools, &client()),
        Prepared::Native(NativeReason::Tools)
    ));
    let automatic = body.replacen(
        r#""model""#,
        r#""cache_control":{"type":"ephemeral"},"model""#,
        1,
    );
    assert!(matches!(
        ask(&automatic, &client()),
        Prepared::Native(NativeReason::CachedPrefix)
    ));
}

#[test]
fn test_f02_2() {
    let record = json!({"version": "1", "task": "explain_ci_failure", "status": "uncertain",
        "findings": [], "exceptions": [], "recommendations": [], "actions_taken": [],
        "unknowns": ["SECRET"], "needs_context": [], "artifacts": []})
    .to_string();
    let log = ResolvedSource {
        handle: SourceHandle::new("src_fixture"),
        revision: 1,
        lines: 2,
    };
    let sources = BTreeMap::from([("log".to_owned(), log)]);
    let read = |stop: &str, content: Value, complete: bool| {
        let body = json!({"type": "message", "stop_reason": stop, "content": content,
            "usage": {"output_tokens": 7}});
        let profile = profile(Task::ExplainCiFailure, 1).unwrap();
        let generated = generate(profile, body.to_string().as_bytes(), complete, &sources);
        assert!(generated.usage.is_some());
        let shown = format!("{generated:?}");
        assert!(
            !shown.contains("SECRET") && !shown.contains("THOUGHT"),
            "{shown}"
        );
        generated.outcome
    };
    let text = |text: &str| json!([{"type": "text", "text": text}]);
    let thought = json!({"type": "thinking", "thinking": "THOUGHT", "signature": "s"});

    let whole = json!([thought, {"type": "text", "text": record}]);
    assert!(matches!(
        read("end_turn", whole.clone(), true),
        Outcome::Candidate(_)
    ));
    assert!(matches!(
        read("refusal", whole.clone(), true),
        Outcome::Refusal
    ));
    assert!(matches!(
        read("max_tokens", whole.clone(), true),
        Outcome::Limit
    ));
    assert!(matches!(
        read("end_turn", whole, false),
        Outcome::Incomplete
    ));
    let cut = text(&record[..record.len() / 2]);
    assert!(matches!(
        read("max_tokens", cut.clone(), true),
        Outcome::Limit
    ));
    assert!(matches!(read("end_turn", cut, true), Outcome::Malformed(_)));
    let call = json!([{"type": "tool_use", "id": "t", "name": "run", "input": {}}]);
    assert!(matches!(
        read("tool_use", call.clone(), true),
        Outcome::NativeAction
    ));
    assert!(matches!(
        read("end_turn", call, true),
        Outcome::NativeAction
    ));

    // A request for more names the issued handle, never an unknown alias.
    let wants = record.replace(
        r#""needs_context":[]"#,
        r#""needs_context":[{"ref":"log","revision":1},{"ref":"other","revision":1}]"#,
    );
    let Outcome::MissingContext(missing) = read("end_turn", text(&wants), true) else {
        panic!("missing context");
    };
    assert_eq!(missing.unknown, 1);
    assert_eq!(missing.requests[0].handle, "src_fixture");
}
