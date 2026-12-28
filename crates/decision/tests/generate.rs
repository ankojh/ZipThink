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
    let native = NativeEnvelope::parse(Protocol::OpenaiResponses, body.as_bytes().to_vec());
    prepare(&RequestContext {
        native: &native.unwrap(),
        client,
        task: Task::ExplainCiFailure,
        sources: &[SourceLabel {
            alias: "log".into(),
            revision: 1,
            place: Place {
                item: Some(1),
                block: 2,
            },
        }],
        structured: None,
    })
}

#[test]
fn test_f02_1() {
    let body = r#"{"model":"m","max_output_tokens":900, "store":false,
        "reasoning":{"effort":"high"},
        "instructions":"Be careful.\u0021",
        "input":[{"role":"user","content":[{"type":"input_text","text":"Why?"},
        {"type":"input_text","text":"PRIVATE line 1\nPRIVATE line 2"}]}]}"#;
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

    // The instruction is added after the client's; every other byte is the same.
    let sent = String::from_utf8(sent).unwrap();
    let kept = body.find(r#"\u0021""#).unwrap() + 6;
    assert!(sent.starts_with(&body[..kept]) && sent.ends_with(&body[kept..]));
    let value: Value = serde_json::from_str(&sent).unwrap();
    let added = value["instructions"].as_str().unwrap();
    let added = added.strip_prefix("Be careful.!\n\n").unwrap();
    assert!(added.contains("- log (revision 1): input item 1, content block 2"));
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
    let tools = body.replacen(
        r#""model""#,
        r#""tools":[{"type":"function","name":"run"}],"model""#,
        1,
    );
    assert!(matches!(
        ask(&tools, &client()),
        Prepared::Native(NativeReason::Tools)
    ));
    let cached = body.replacen(r#""model""#, r#""prompt_cache_key":"logs","model""#, 1);
    assert!(matches!(
        ask(&cached, &client()),
        Prepared::Native(NativeReason::CachedPrefix)
    ));

    // A string is a user's one message; a turn of the model's is not.
    for (input, compact) in [
        (r#""input":"Why?""#, true),
        (r#""input":[{"role":"assistant","content":"So"}]"#, false),
    ] {
        let body = format!(r#"{{"model":"m","store":false,{input}}}"#);
        let prepared = ask(&body, &client());
        assert_eq!(
            matches!(prepared, Prepared::Compact { .. }),
            compact,
            "{input}"
        );
    }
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
    let read = |status: &str, output: Value, complete: bool| {
        let (status, reason) = match status {
            "completed" => (status, Value::Null),
            reason => ("incomplete", json!({ "reason": reason })),
        };
        let body = json!({"object": "response", "status": status, "output": output,
            "incomplete_details": reason, "usage": {"output_tokens": 7}});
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
    let message = |part: Value| json!({"type": "message", "role": "assistant", "content": [part]});
    let text = |text: &str| json!([message(json!({"type": "output_text", "text": text}))]);
    let thought = json!({"type": "reasoning", "summary": [{"type": "summary_text",
        "text": "THOUGHT"}]});

    let whole = json!([thought, text(&record)[0]]);
    assert!(matches!(
        read("completed", whole.clone(), true),
        Outcome::Candidate(_)
    ));
    assert!(matches!(
        read("content_filter", whole.clone(), true),
        Outcome::Refusal
    ));
    let refused = json!([message(json!({"type": "refusal", "refusal": "SECRET"}))]);
    assert!(matches!(read("completed", refused, true), Outcome::Refusal));
    assert!(matches!(
        read("max_output_tokens", whole.clone(), true),
        Outcome::Limit
    ));
    assert!(matches!(
        read("completed", whole, false),
        Outcome::Incomplete
    ));
    let cut = text(&record[..record.len() / 2]);
    assert!(matches!(
        read("max_output_tokens", cut.clone(), true),
        Outcome::Limit
    ));
    assert!(matches!(
        read("completed", cut, true),
        Outcome::Malformed(_)
    ));
    let call = json!([text(&record)[0],
        {"type": "function_call", "call_id": "t", "name": "run", "arguments": "{}"}]);
    assert!(matches!(
        read("completed", call, true),
        Outcome::NativeAction
    ));

    // A request for more names the issued handle, never an unknown alias.
    let wants = record.replace(
        r#""needs_context":[]"#,
        r#""needs_context":[{"ref":"log","revision":1},{"ref":"other","revision":1}]"#,
    );
    let Outcome::MissingContext(missing) = read("completed", text(&wants), true) else {
        panic!("missing context");
    };
    assert_eq!(missing.unknown, 1);
    assert_eq!(missing.requests[0].handle, "src_fixture");
}
