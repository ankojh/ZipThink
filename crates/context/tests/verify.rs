//! Verification: which edits stand, which are undone and why.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use zipthink_context::{
    Action, Block, BlockId, ByteCount, Changes, Context, EditKind, Grant, Operation, Options,
    Profile, ProposedEdit, Route, Source, TextSpan, brief, clean, verify, verify_change,
};
use zipthink_core::{
    ByteRange, NativeEnvelope, Protocol, RunId, SourceMapping, TraceId, policy::Alias,
};

fn main_alias() -> Alias {
    Alias::new("main").unwrap()
}

fn index(body: &[u8]) -> Context {
    let native = NativeEnvelope::parse(Protocol::AnthropicMessages, body).unwrap();
    let grant = Grant {
        destinations: BTreeSet::from([main_alias()]),
        ..Grant::default()
    };
    let run = RunId::new("run_a").unwrap();
    let trace = TraceId::new("trc_00000000000000000000000000000000").unwrap();
    Context::index(&native, &run, &trace, &grant).unwrap()
}

fn body(documents: &[&str]) -> Vec<u8> {
    let mut content: Vec<Value> = documents
        .iter()
        .map(|text| {
            json!({"type": "document",
                "source": {"type": "text", "media_type": "text/plain", "data": text}})
        })
        .collect();
    content.push(json!({"type": "text", "text": "Why did the deploy stall?"}));
    json!({"model": "m", "max_tokens": 16, "messages": [{"role": "user", "content": content}]})
        .to_string()
        .into_bytes()
}

/// An edit that writes `replacement` over the first `part` of a document, with
/// what its block really is.
fn edit(context: &Context, part: &str, replacement: &str) -> (ProposedEdit, SourceMapping) {
    let holds = |b: &&Block| b.text.as_ref().is_some_and(|t| t.content().contains(part));
    let block = context.blocks().iter().find(holds).unwrap();
    let text = block.text.as_ref().unwrap();
    let start = text.content().find(part).unwrap();
    let span = TextSpan {
        start,
        end: start + part.len(),
    };
    let quoted = serde_json::to_string(replacement).unwrap();
    let change = ProposedEdit {
        block: block.id.clone(),
        raw: text.raw_span(span).unwrap(),
        replacement: quoted[1..quoted.len() - 1].to_owned(),
        kind: EditKind::Omission,
        depends: Vec::new(),
        role: block.source,
        trust: block.trust,
        destinations: block.destinations.clone(),
    };
    let source = SourceMapping {
        source: block.id.as_str().to_owned(),
        revision: 1,
        ranges: vec![ByteRange::new(span.start as u64, span.end as u64)],
    };
    (change, source)
}

#[test]
fn test_e06_1() {
    let original = body(&[
        "Do not restart the worker.",
        "Deploys run at noon, except on release days.",
        "The nightly job builds the bundle and uploads it to the bucket.",
    ]);
    let context = index(&original);

    let negation = edit(&context, "Do not restart", "Do restart");
    let exception = edit(
        &context,
        "noon, except on release days.",
        "noon. Except on release days,",
    );
    let free = "builds the bundle and uploads it";
    let mut role = edit(&context, free, free);
    role.0.role = Source::Instructions;
    let noop = edit(&context, free, free);

    let mut reasons = Vec::new();
    for (change, source) in [negation, exception, role] {
        let found = verify_change(&context, &change, &source);
        assert_eq!(found.len(), 1, "{found:?}");
        reasons.extend(found.iter().map(|f| f.as_str()));
        // And nothing but the original would be sent.
        let whole = verify(&context, &[change], &[source], &ByteCount);
        assert_eq!(whole.final_envelope.body(), original);
        assert_eq!(whole.restored, [0]);
    }
    assert_eq!(
        reasons,
        ["negation_changed", "exception_changed", "role_changed"]
    );
    assert!(verify_change(&context, &noop.0, &noop.1).is_empty());
}

#[test]
fn test_e06_2() {
    let filler = "The gateway keeps a small cache of routes and answers a lookup from that \
                  memory and leaves the store behind the gateway alone";
    let tail = "The same cache also holds the address of the upstream host, which lets the \
                gateway pick a route and spares the store a slow trip";
    let mut numeric = format!("{filler}. Each lookup must finish within 50 ms. {tail}.\n\n");
    for name in ["gateway", "router", "balancer", "resolver", "proxy"] {
        numeric.push_str(&format!(
            "The {name} leaves a short note about the route it picked and the host that \
             served the lookup, and keeps that note beside the cache for the person who is on call.\n\n"
        ));
    }
    let log = "WARN retrying source map lookup\n".repeat(40);
    let original = body(&[&numeric, &log]);
    let context = index(&original);
    let numbers: BlockId = context.blocks()[0].id.clone();

    let alias = main_alias();
    let route = Route {
        connection: &alias,
        external: false,
        local_only: false,
    };
    let plan = brief::plan(&context, &route).unwrap();
    let candidate = plan
        .accept(&plan.scripted_reply(), Profile::Labeled, &ByteCount)
        .unwrap();
    let mut changes = Changes::default();
    let rewrites = candidate.proposals();
    for (edit, source) in rewrites.edits.into_iter().zip(rewrites.source_map) {
        if edit.block == numbers {
            changes.edits.push(edit);
            changes.source_map.push(source);
        }
    }
    let briefs = changes.edits.len();
    changes.extend(clean(&context, &Options::default()).proposals(&context));
    assert!(briefs >= 2 && changes.edits.len() > briefs);

    // The rewrite beside the limit now restates it, a thousand times longer.
    changes.edits[0].replacement.push_str("within 50 s ");

    let found = verify(&context, &changes.edits, &changes.source_map, &ByteCount);
    let reasons: BTreeSet<&str> = found.reasons.iter().map(|f| f.as_str()).collect();
    assert_eq!(
        reasons,
        BTreeSet::from(["number_changed", "restored_with_group"])
    );
    // Both rewrites of the paragraph with the number go; the warning edit stays.
    assert_eq!(found.restored, [0, 1]);
    assert_eq!(found.accepted.len(), changes.edits.len() - 2);
    assert!(found.accepted.iter().any(|&i| i >= briefs));
    assert_eq!(found.report.action, Action::Restored);
    let sent: Value = serde_json::from_slice(found.final_envelope.body()).unwrap();
    let data = |n: usize| {
        sent["messages"][0]["content"][n]["source"]["data"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert!(data(0).starts_with(&format!(
        "{filler}. Each lookup must finish within 50 ms. {tail}."
    )));
    assert!(data(1).len() < log.len() / 2);
    assert_eq!(found.final_envelope.original(), original);
    let shown = format!("{:?} {found:?}", changes.edits);
    for text in ["50 s", "lookup", "Evidence", "WARN"] {
        assert!(!shown.contains(text), "{text}");
    }

    // Every paragraph marker is undone; the line markers do not depend on them.
    let paragraph = format!("{filler}.\n{tail}.\n");
    let context = index(&body(&[&format!("{paragraph}\n{paragraph}\n{log}")]));
    let mut both = clean(&context, &Options::default()).proposals(&context);
    let mut lines = Vec::new();
    for (at, edit) in both.edits.iter_mut().enumerate() {
        match edit.kind {
            EditKind::Marker {
                operation: Operation::Lines,
                ..
            } => lines.push(at),
            _ => edit.replacement.push('!'),
        }
    }
    assert!(!lines.is_empty() && lines.len() < both.edits.len());
    let found = verify(&context, &both.edits, &both.source_map, &ByteCount);
    assert_eq!(found.accepted, lines, "{:?}", found.reasons);
}
