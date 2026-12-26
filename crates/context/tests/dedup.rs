//! Exact repeats: what is grouped, and that every byte comes back.

use std::{collections::BTreeSet, fs, path::Path, sync::Arc, time::Duration};

use serde_json::{Value, json};
use zipthink_context::{Cleaned, Context, Grant, Options, RunSources, clean, dedup::REVISION};
use zipthink_core::{
    NativeEnvelope, PrincipalId, ProjectId, Protocol, Resolve, RunId, Scope, SourceCaller,
    SourceLimits, SourceStore, TraceId, policy::Alias, run::Operation,
};
use zipthink_test_support::{FakeClock, drive};

const WARN: &str = "WARN retrying source map lookup";

fn fixture(name: &str) -> String {
    let shared = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/suites/core/shared");
    fs::read_to_string(shared.join(name)).unwrap()
}

fn document(text: &str) -> Value {
    json!({"type": "document",
        "source": {"type": "text", "media_type": "text/plain", "data": text}})
}

fn body(messages: Value) -> Vec<u8> {
    json!({"model": "m", "max_tokens": 16, "messages": messages})
        .to_string()
        .into_bytes()
}

fn main() -> Alias {
    Alias::new("main").unwrap()
}

fn index(body: &[u8]) -> Context {
    let native = NativeEnvelope::parse(Protocol::AnthropicMessages, body).unwrap();
    let grant = Grant {
        destinations: BTreeSet::from([main()]),
        ..Grant::default()
    };
    let run = RunId::new("run_a").unwrap();
    let trace = TraceId::new("trc_00000000000000000000000000000000").unwrap();
    Context::index(&native, &run, &trace, &grant).unwrap()
}

fn cleanup(body: &[u8]) -> Cleaned {
    clean(&index(body), &Options::default())
}

fn lines(cleaned: &Cleaned) -> Vec<(usize, usize)> {
    let change = &cleaned.changes()[0];
    let runs = change.references.iter();
    runs.map(|r| (r.lines.first, r.lines.last)).collect()
}

fn sent(cleaned: &Cleaned) -> Value {
    serde_json::from_slice(cleaned.body()).unwrap()
}

#[test]
fn test_e03_1() {
    for (file, count, first) in [("ci-01.txt", 10000, 80), ("ci-02.txt", 9999, 79)] {
        let log = fixture(file);
        let original = body(json!([{"role": "user", "content":
            [document(&log), {"type": "text", "text": "Why did CI fail?"}]}]));
        let cleaned = cleanup(&original);
        assert_eq!(cleaned.changes().len(), 1, "{file}");
        assert_eq!(cleaned.changes()[0].count, count);
        assert_eq!(lines(&cleaned), [(2, first), (84, 10004)]);

        let after = sent(&cleaned);
        let after = after["messages"][0]["content"][0]["source"]["data"].as_str();
        let after: Vec<&str> = after.unwrap().lines().collect();
        let log: Vec<&str> = log.lines().collect();
        // The command, one sample, then everything between the runs in place.
        assert_eq!(after[..2], log[..2]);
        let marker = format!("lines 2-{first}, 84-10004;");
        assert!(after[2].contains(&marker), "{}", after[2]);
        assert!(after[2].contains(&format!("occurs {count} times")));
        assert_eq!(after[3..after.len() - 1], log[first..83]);
    }
}

#[test]
fn test_e03_2() {
    // CRLF, no final newline, marker-like text, indented code and paths that
    // differ by one letter.
    let code = "    retry the lookup again\r\n".repeat(4);
    let paragraph = "The cache came back ahead of the build.\r\nThe lookup is a retry of the request, and the lookup takes its time to come back from the map store.\r\n";
    let log = format!(
        "{}[repeat 1: lines 2-3 were that line again]\r\n{code}open src/a/config\r\n\
         open src/b/config\r\n\r\n{paragraph}\r\n{paragraph}\r\n{WARN}",
        format!("{WARN}\r\n").repeat(8),
    );
    let original = body(json!([
        {"role": "user", "content": "Run the build."},
        {"role": "assistant", "content": [{"type": "text", "text": log},
            {"type": "tool_use", "id": "t1", "name": "build", "input": {}}]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": log},
            document(&log),
            {"type": "text", "text": "Why did it fail?"}]}]));
    let mut cleaned = cleanup(&original);
    assert!(cleaned.changed());
    assert_eq!(cleaned.expand().unwrap(), original);
    // The assistant's copy is not touched, and the other two group apart.
    assert_eq!(sent(&cleaned)["messages"][1], {
        let original: Value = serde_json::from_slice(&original).unwrap();
        original["messages"][1].clone()
    });
    let warned: Vec<_> = cleaned.changes().iter().filter(|c| c.count == 8).collect();
    assert_eq!(warned.len(), 2);
    for change in &warned {
        let block = &change.sample.block;
        assert!(change.references.iter().all(|r| &r.block == block));
    }
    let after = sent(&cleaned);
    let after = after["messages"][2]["content"][0]["content"]
        .as_str()
        .unwrap();
    for kept in [&code, "open src/a/config\r\n", "open src/b/config\r\n"] {
        assert!(after.contains(kept), "{kept:?}");
    }
    assert_eq!(after.matches("The lookup is a retry").count(), 1);

    // Through the source mapping.
    let clock = FakeClock::new();
    let scope = Scope {
        principal: PrincipalId::new("prn_a").unwrap(),
        project: ProjectId::new("prj_a").unwrap(),
        operations: BTreeSet::from([Operation::Run]),
    };
    let run = RunId::new("run_a").unwrap();
    let caller = SourceCaller::new(scope, None, run, Duration::from_secs(60));
    let limits = SourceLimits::default();
    let store = RunSources::open(Arc::new(clock.clone()), caller.clone(), limits);
    let context = index(&original);
    drive(&clock, cleaned.retain(&context, &*store, &caller)).unwrap();
    for change in cleaned.changes() {
        let read = |occurrence: &zipthink_context::Occurrence| {
            let request = Resolve {
                handle: occurrence.handle.clone().unwrap(),
                revision: REVISION,
                ranges: occurrence.mapping().ranges,
                destination: main(),
            };
            let found = drive(&clock, store.resolve(&caller, &request)).unwrap();
            String::from_utf8(found.bytes().to_vec()).unwrap()
        };
        let sample = read(&change.sample);
        for run in &change.references {
            assert_eq!(read(run), sample.repeat(run.copies));
        }
    }

    // A second pass reads no marker back and nests none.
    let again = cleanup(cleaned.body());
    assert!(!again.changed(), "{:?}", again.changes());
    assert_eq!(again.body(), cleaned.body());
}
