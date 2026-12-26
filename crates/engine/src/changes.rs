//! The content-free record of one send.

use zipthink_core::{
    AttemptId, ChangeRecord, NativeEnvelope, SourceMapping,
    changes::{Answer, Change, Decision, SentContext, SourceRange},
};
use zipthink_runtime::InputRecord;

/// Most changes, and sources of one change, that a record keeps, so that it
/// always fits its column.
const MAX_CHANGES: usize = 250;
const MAX_KEPT: usize = 4;
/// The record of one send, from what the plan already produced. `sent` is the
/// reduced body, `None` if the request went as it came.
pub(crate) fn record(
    original: &NativeEnvelope,
    sent: Option<&NativeEnvelope>,
    input: Option<&InputRecord>,
    reason: &str,
    answer: Answer,
    attempt_id: Option<AttemptId>,
) -> ChangeRecord {
    // A plan whose body was not sent changed nothing.
    let input = input.filter(|_| sent.is_some());
    let found = input.map_or(&[][..], |input| &input.changes);
    let changes = found.iter().take(MAX_CHANGES).enumerate().map(|(at, c)| {
        let id = format!("c{}", at + 1);
        let replaced = SourceMapping {
            source: c.block.as_str().to_owned(),
            revision: 1,
            ranges: vec![c.bytes],
        };
        let kept = c.depends.iter().take(MAX_KEPT);
        let sources = std::iter::once((&replaced, "replaced"))
            .chain(kept.map(|map| (map, "kept")))
            .flat_map(|(map, role)| map.ranges.iter().map(move |range| (map, role, range)))
            .take(MAX_KEPT + 1)
            .enumerate()
            .map(|(number, (map, role, range))| SourceRange {
                id: format!("{id}.s{}", number + 1),
                role: role.into(),
                block: block_path(&map.source).into(),
                start: range.start,
                end: range.end,
            })
            .collect();
        Change {
            id,
            operation: c.transform.into(),
            restored: c.restored,
            sources,
        }
    });
    let mut notes: Vec<String> =
        input.map_or_else(Vec::new, |i| i.reasons.iter().map(|&r| r.into()).collect());
    if found.len() > MAX_CHANGES {
        notes.push("changes_truncated".into());
    }
    ChangeRecord {
        sent: match sent {
            Some(_) => SentContext::Reduced,
            None => SentContext::Original,
        },
        reason: reason.into(),
        notes,
        token_method: "bytes".into(),
        original_size: original.bytes().len() as u64,
        sent_size: sent.unwrap_or(original).bytes().len() as u64,
        changes: changes.collect(),
        decision: Decision::NotMade,
        answer,
        rejection: None,
        attempt_id,
    }
}

/// A block ID without its run.
pub fn block_path(id: &str) -> &str {
    id.split_once('/').map_or(id, |(_, path)| path)
}
