//! Takes left-out passages back into a request: the edits that remain are to be
//! verified again on the original. Nothing is spliced into a shortened body.

use std::collections::BTreeSet;

use crate::{
    BlockId, Changes, Context, EditKind, TextSpan,
    extract::{self, LinkedUnit},
    splice::Free,
};

/// What [`restore`] worked out. It holds no restored text.
#[derive(Debug)]
pub struct Restored {
    /// The edits that remain. Verify them before using them.
    pub changes: Changes,
    /// The paragraphs that come back, in source order. Each needs the same
    /// authorization as a paragraph that was asked for.
    pub paragraphs: Vec<(BlockId, TextSpan)>,
}

/// Restores the left-out paragraphs of `sent` that `wanted` touches, and those
/// linked to them. Other left-out paragraphs stay out, under new notes.
///
/// `None` if the links of the request cannot be worked out.
pub fn restore(
    context: &Context,
    sent: &Changes,
    wanted: &[(BlockId, TextSpan)],
) -> Option<Restored> {
    let units = extract::linked(context, &Free::of(context)).ok()?;
    let id = |unit: &LinkedUnit| &context.blocks()[unit.block].id;
    // The units each omission covers.
    let covered: Vec<Vec<&LinkedUnit>> =
        sent.edits
            .iter()
            .zip(&sent.source_map)
            .map(|(edit, mapping)| {
                if edit.kind != EditKind::Omission {
                    return Vec::new();
                }
                let inside = |unit: &&LinkedUnit| {
                    *id(unit) == edit.block
                        && mapping.ranges.iter().any(|r| {
                            r.start <= unit.text.start as u64 && unit.text.end as u64 <= r.end
                        })
                };
                units.iter().filter(inside).collect()
            })
            .collect();
    let touched = |unit: &&&LinkedUnit| {
        wanted.iter().any(|(block, span)| {
            block == id(unit) && unit.text.start < span.end && span.start < unit.text.end
        })
    };
    let groups: BTreeSet<usize> = covered
        .iter()
        .flatten()
        .filter(touched)
        .map(|unit| unit.group)
        .collect();

    let mut changes = Changes::default();
    let mut paragraphs = Vec::new();
    for ((edit, mapping), units) in sent.edits.iter().zip(&sent.source_map).zip(&covered) {
        // A rewrite comes back whole if any of its text is wanted.
        if matches!(edit.kind, EditKind::Brief { .. }) {
            let span = mapping.ranges.first().map(|r| TextSpan {
                start: r.start as usize,
                end: r.end as usize,
            });
            let asked = span.filter(|span| {
                wanted.iter().any(|(block, wanted)| {
                    *block == edit.block && span.start < wanted.end && wanted.start < span.end
                })
            });
            if let Some(span) = asked {
                paragraphs.push((edit.block.clone(), span));
                continue;
            }
        }
        if !units.iter().any(|unit| groups.contains(&unit.group)) {
            changes.edits.push(edit.clone());
            changes.source_map.push(mapping.clone());
            continue;
        }
        let block = &context.blocks()[units[0].block];
        let text = block.text.as_ref()?;
        for run in units.split(|unit| groups.contains(&unit.group)) {
            let (Some(first), Some(last)) = (run.first(), run.last()) else {
                continue;
            };
            let span = TextSpan {
                start: first.text.start,
                end: last.text.end,
            };
            let replaced = (&block.id, span, text.raw_span(span)?);
            let note = extract::note(first.lines.first, last.lines.last);
            let edit = (replaced, note, EditKind::Omission, Vec::new());
            changes.extend(Changes::collect(context, std::iter::once(edit)));
        }
        let back = units.iter().filter(|unit| groups.contains(&unit.group));
        paragraphs.extend(back.map(|unit| (block.id.clone(), unit.text)));
    }
    Some(Restored {
        changes,
        paragraphs,
    })
}
