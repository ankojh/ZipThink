//! Selection: what ranks first and what may never be parted.

use std::{collections::BTreeSet, fs, path::Path};

use serde_json::{Value, json};
use zipthink_context::{Context, Grant, Link, OmissionReason, Selection, SelectionOptions, select};
use zipthink_core::{NativeEnvelope, Protocol, RunId, TraceId, policy::Alias};

fn fixture(name: &str) -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/context/retrieval");
    fs::read_to_string(dir.join(name)).unwrap()
}

fn body(document: &str, question: &str) -> Vec<u8> {
    json!({"model": "m", "max_tokens": 16, "messages": [{"role": "user", "content": [
        {"type": "document", "source":
            {"type": "text", "media_type": "text/plain", "data": document}},
        {"type": "text", "text": question}]}]})
    .to_string()
    .into_bytes()
}

fn index(body: &[u8]) -> Context {
    let native = NativeEnvelope::parse(Protocol::AnthropicMessages, body).unwrap();
    let grant = Grant {
        destinations: BTreeSet::from([Alias::new("main").unwrap()]),
        ..Grant::default()
    };
    let run = RunId::new("run_a").unwrap();
    let trace = TraceId::new("trc_00000000000000000000000000000000").unwrap();
    Context::index(&native, &run, &trace, &grant).unwrap()
}

/// No floor, so that only what matches is kept.
fn chosen(body: &[u8], limit: u64) -> Selection {
    let options = SelectionOptions {
        floor: 0,
        limit,
        ..SelectionOptions::default()
    };
    select(&index(body), &options)
}

fn sent(selection: &Selection) -> String {
    let body: Value = serde_json::from_slice(selection.body()).unwrap();
    let data = &body["messages"][0]["content"][0]["source"]["data"];
    data.as_str().unwrap().to_owned()
}

#[test]
fn test_e04_1() {
    let original = body(
        &fixture("ranking.md"),
        "Which service sets retry_backoff, and what about latency?",
    );
    let selection = chosen(&original, 10_000);
    assert_eq!(selection.suppressed(), None);
    let groups = selection.groups();
    let line = |group: usize| groups[group].passages[0].lines.first;
    // The identifier outranks ten copies of one generic word.
    assert_eq!((line(0), groups[0].score.identifiers), (7, 1));
    let generic = groups.iter().find(|g| g.passages[0].lines.first == 3);
    assert_eq!(generic.unwrap().score.terms, 1);
    // Equal scores stay in source order, run after run.
    let tied: Vec<usize> = groups
        .iter()
        .filter(|g| g.score.terms == 1 && !g.mandatory)
        .map(|g| g.passages[0].lines.first)
        .collect();
    assert_eq!(tied, [3, 11, 15]);
    for _ in 0..5 {
        let again = chosen(&original, 10_000);
        assert_eq!(again.groups(), groups);
        assert_eq!(again.body(), selection.body());
    }
    assert!(!sent(&selection).contains("quiet harbour"));
    assert_eq!(selection.expand().unwrap(), original);
    // A maximum too small for the best evidence keeps everything.
    let small = chosen(&body(&fixture("ranking.md"), "Latency?"), 20);
    assert_eq!(small.suppressed(), Some("over_limit"));
    // Long chains, one term everywhere and one huge paragraph.
    let chain = "However the ferry waits.\n\n".repeat(20_000);
    let huge = "ferry [a](# means ".repeat(20_000);
    for text in [chain, huge] {
        let hostile = body(&format!("{text}\n\nThe pier rests.\n"), "ferry pier?");
        let selection = chosen(&hostile, 10);
        assert!(selection.suppressed().is_some() || selection.expand().unwrap() == hostile);
    }
}

#[test]
fn test_e04_2() {
    let document = fixture("timeouts.md");
    let original = body(&document, "What is the lookup timeout?");
    // Room for one line only: the linked group is mandatory all the same.
    let selection = chosen(&original, 60);
    assert_eq!(selection.suppressed(), None);
    let after = sent(&selection);
    let kept = [
        "timeout is 15 ms",
        "Correction: the request timeout is 50 ms",
        "[^load]: The figure holds only while the cache is warm.",
    ];
    let places = kept.map(|text| after.find(text).expect(text));
    assert!(places.is_sorted());
    let group = selection
        .groups()
        .iter()
        .find(|g| g.links.contains(&Link::Correction))
        .unwrap();
    assert!(group.mandatory && group.omitted.is_none() && group.passages.len() == 3);
    assert!(group.links.contains(&Link::Citation));
    assert!(
        after.contains("[left out here: 3 lines, lines 5-7]"),
        "{after}"
    );
    for omission in selection.omissions() {
        assert_eq!(omission.reason, OmissionReason::NotRelevant);
        let range = omission.bytes.start as usize..omission.bytes.end as usize;
        assert!(document[range].contains("quiet harbour"));
    }
    assert_eq!(selection.expand().unwrap(), original);

    // An exception in the next paragraph and a definition used later.
    let original = body(
        &fixture("exception.md"),
        "Where may riders queue on the pier?",
    );
    let selection = chosen(&original, 10_000);
    let after = sent(&selection);
    for kept in [
        "north pier",
        "Except in winter",
        "A warm kiosk means",
        "Riders queue",
    ] {
        assert!(after.contains(kept), "{kept}: {:?}", selection.suppressed());
    }
    assert!(!after.contains("birch crew"), "{after}");
    // The same groups do not fit a small maximum, and are never split.
    let selection = chosen(&original, 100);
    assert_eq!(selection.suppressed(), Some("over_limit"));
    assert_eq!(selection.body(), original);
}
