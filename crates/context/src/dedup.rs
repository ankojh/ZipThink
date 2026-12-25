//! Exact repeated lines and paragraphs, replaced by numbered references.
//!
//! [`clean`] reads an indexed request and returns a proposed body with a typed
//! list of [`Change`]s. It never reads its own markers back: everything it
//! knows about a replacement is in that list, and a marker already in a request
//! is ordinary text. Only units that lie wholly inside an
//! [eligible](Context::eligible) interval of an uncached block are touched.
//!
//! Equal means equal raw JSON bytes, so the newline kind is part of a line, a
//! timestamp keeps lines apart and [`Cleaned::expand`] gives back the native
//! body byte for byte. No whitespace is normalized: JSON, the one format where
//! a parser could prove it insignificant, is kept exact as a whole.
//!
//! Work and memory are linear in the body. Nothing here does I/O, except that
//! [`Cleaned::retain`] writes to the store it is given.

use std::{collections::HashMap, fmt::Write as _};

use zipthink_core::{
    ByteRange, PutError, Role, SourceCaller, SourceHandle, SourceMapping, SourceStore, Trust,
};

pub use crate::splice::{ByteCount, Counting, REVISION};
use crate::{
    Block, BlockId, Context, LineRange, RawSpan, Source, TextSpan,
    splice::{Free, Rejected, Splice, check, inside, retain, splice, unsplice},
    verify::{Changes, EditKind},
};

/// Which operations run, and how their gain is measured.
#[derive(Clone, Copy)]
pub struct Options<'a> {
    pub lines: bool,
    pub paragraphs: bool,
    pub counting: &'a dyn Counting,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            lines: true,
            paragraphs: true,
            counting: &ByteCount,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    /// Identical lines.
    Lines,
    /// Identical runs of two or more non-blank lines.
    Paragraphs,
}

/// Why a change was or was not made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeReason {
    ExactRepeat,
    /// The proposal is not smaller than the original.
    NoGain,
    UncertainMeasurement,
    /// The proposal did not parse or did not expand back to the original.
    Invariant,
}

impl ChangeReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExactRepeat => "exact_repeat",
            Self::NoGain => "no_gain",
            Self::UncertainMeasurement => "uncertain_measurement",
            Self::Invariant => "invariant_failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restoration {
    /// The change is in the body and the whole body expanded back exactly.
    Reversible,
    /// The body holds the original bytes instead.
    Restored,
}

/// One or more consecutive copies of a unit. It names bytes and holds none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    pub block: BlockId,
    /// Of the block's decoded text.
    pub bytes: ByteRange,
    /// 1-based, inclusive lines of the block's decoded text.
    pub lines: LineRange,
    pub copies: usize,
    /// Set by [`Cleaned::retain`]: the handle of the whole block's text.
    pub handle: Option<SourceHandle>,
    /// Whether a marker stands in the body for these bytes. In the first run
    /// this is about the copies after the sample.
    pub replaced: bool,
}

impl Occurrence {
    pub fn mapping(&self) -> SourceMapping {
        SourceMapping {
            source: self.block.as_str().to_owned(),
            revision: REVISION,
            ranges: vec![self.bytes],
        }
    }
}

/// One group of equal units and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub operation: Operation,
    /// The number the markers use; 0 if the change was never written.
    pub label: u32,
    /// The first copy, which stays in the body as it is.
    pub sample: Occurrence,
    /// Every run of copies in order. The first one starts with the sample.
    pub references: Vec<Occurrence>,
    /// All copies, the sample included.
    pub count: usize,
    pub reason: ChangeReason,
    /// Raw bytes of what the change replaces.
    pub before: u64,
    /// Raw bytes of the markers that replace it.
    pub after: u64,
    pub restoration: Restoration,
}

pub(crate) struct Edit {
    pub(crate) at: RawSpan,
    pub(crate) marker: String,
    pub(crate) block: BlockId,
    /// What `at` is in the block's decoded text.
    pub(crate) text: TextSpan,
    pub(crate) operation: Operation,
    pub(crate) label: u32,
    /// The retained sample in the block's decoded text.
    pub(crate) kept: (BlockId, TextSpan),
    /// Where the retained sample lies in the original, and how often it stood
    /// at `at`.
    pub(crate) sample: RawSpan,
    copies: usize,
}

impl Splice for Edit {
    fn at(&self) -> RawSpan {
        self.at
    }

    fn note(&self) -> &str {
        &self.marker
    }
}

/// A proposed body and the typed record of it. `Debug` is not derived: the body
/// is private content.
pub struct Cleaned {
    body: Vec<u8>,
    changes: Vec<Change>,
    edits: Vec<Edit>,
    method: &'static str,
    before: Option<u64>,
    after: Option<u64>,
}

impl Cleaned {
    /// The body to send: the original unless a change was applied. Never log it.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn changes(&self) -> &[Change] {
        &self.changes
    }

    pub fn changed(&self) -> bool {
        !self.edits.is_empty()
    }

    /// The counting method, and the counts of the original and of the body to
    /// send. A count is `None` if it was uncertain.
    pub fn measured(&self) -> (&'static str, Option<u64>, Option<u64>) {
        (self.method, self.before, self.after)
    }

    /// Why the whole body is the original; `None` if it changed.
    pub fn suppressed(&self) -> Option<&'static str> {
        if self.changed() {
            return None;
        }
        let worst = [
            ChangeReason::Invariant,
            ChangeReason::UncertainMeasurement,
            ChangeReason::NoGain,
        ];
        let found = worst
            .into_iter()
            .find(|reason| self.changes.iter().any(|c| c.reason == *reason));
        Some(found.map_or("no_repeats", ChangeReason::as_str))
    }

    /// The expanded view: the original body, rebuilt from [`Cleaned::body`] and
    /// the typed edits alone.
    pub fn expand(&self) -> Option<Vec<u8>> {
        expand(&self.body, &self.edits)
    }

    /// The applied edits in the common form that
    /// [`verify`](crate::verify::verify) takes.
    pub fn proposals(&self, context: &Context) -> Changes {
        Changes::collect(
            context,
            self.edits.iter().map(|edit| {
                let kind = EditKind::Marker {
                    operation: edit.operation,
                    label: edit.label,
                };
                let depends = vec![crate::verify::mapping(&edit.kept.0, edit.kept.1)];
                let replaced = (&edit.block, edit.text, edit.at);
                (replaced, edit.marker.clone(), kind, depends)
            }),
        )
    }

    /// Puts the text of every block with a change into `store` and records the
    /// handles. A failure leaves the body usable.
    pub async fn retain(
        &mut self,
        context: &Context,
        store: &dyn SourceStore,
        caller: &SourceCaller,
    ) -> Result<(), PutError> {
        let mut wanted = Vec::new();
        for change in &mut self.changes {
            if change.restoration == Restoration::Restored {
                continue;
            }
            for occurrence in std::iter::once(&mut change.sample).chain(&mut change.references) {
                wanted.push((&occurrence.block, &mut occurrence.handle));
            }
        }
        retain(context, store, caller, wanted).await
    }
}

/// One line or paragraph that may take part in a group.
#[derive(Clone, Copy)]
struct Unit {
    block: usize,
    /// First and last line, from 0.
    first: usize,
    last: usize,
    text: TextSpan,
    raw: RawSpan,
}

/// The raw length of the newline after a unit, or of the one that ends it.
fn newline_after(block: &Block, end: usize) -> RawSpan {
    let text = block.text.as_ref().expect("units come from text");
    let content = text.content().as_bytes();
    let width = match &content[end.min(content.len())..] {
        [b'\r', b'\n', ..] => 2,
        [b'\n', ..] => 1,
        _ => 0,
    };
    let span = TextSpan {
        start: end,
        end: end + width,
    };
    text.raw_span(span).expect("newlines are characters")
}

/// The raw newline that ends a line unit, empty for a last line without one.
fn line_end(context: &Context, unit: Unit) -> &str {
    let block = &context.blocks()[unit.block];
    let text = block.text.as_ref().expect("units come from text");
    let whole = &text.content()[unit.text.range()];
    let width = match whole {
        _ if whole.ends_with("\r\n") => 2,
        _ if whole.ends_with('\n') => 1,
        _ => 0,
    };
    let raw = newline_after(block, unit.text.end - width);
    std::str::from_utf8(&context.bytes()[raw.range()]).expect("the body is JSON")
}

/// Lines and paragraphs of the blocks that may change, in order.
fn units(context: &Context) -> (Vec<Unit>, Vec<Unit>) {
    let free = Free::of(context);
    let (mut lines, mut paragraphs) = (Vec::new(), Vec::new());
    for (number, block) in context.blocks().iter().enumerate() {
        let (Some(text), Some(free)) = (&block.text, free.block(&block.id)) else {
            continue;
        };
        let content = text.content();
        let starts = text.line_starts();
        let unit = |first, last, span: TextSpan| {
            Some(Unit {
                block: number,
                first,
                last,
                text: span,
                raw: text.raw_span(span)?,
            })
        };
        // The paragraph being read: its first line, and whether all may change.
        let mut open: Option<(usize, bool)> = None;
        let mut end_of_last = 0;
        let close = |open: &mut Option<(usize, bool)>, next: usize, end, out: &mut Vec<Unit>| {
            let line = |at: usize| {
                let to = starts.get(at + 1).copied().unwrap_or(content.len());
                content[starts[at]..to].trim_end_matches(['\r', '\n'])
            };
            // One that repeats a line in a row is left to the line operation.
            if let Some((first, true)) = open.take()
                && next - first > 1
                && (first + 1..next).all(|at| line(at - 1) != line(at))
            {
                let span = TextSpan {
                    start: starts[first],
                    end,
                };
                out.extend(unit(first, next - 1, span));
            }
        };
        for (line, &start) in starts.iter().enumerate() {
            let end = starts.get(line + 1).copied().unwrap_or(content.len());
            let whole = &content[start..end];
            if whole.trim().is_empty() {
                close(&mut open, line, end_of_last, &mut paragraphs);
                continue;
            }
            let body = whole.strip_suffix('\n').unwrap_or(whole);
            let body = body.strip_suffix('\r').unwrap_or(body);
            end_of_last = start + body.len();
            // Indentation can be structure, as in code, so it is left alone.
            let span = TextSpan { start, end };
            let may = !whole.starts_with(char::is_whitespace) && inside(free, span);
            open.get_or_insert((line, true)).1 &= may;
            if may {
                lines.extend(unit(line, line, span));
            }
        }
        close(&mut open, starts.len(), end_of_last, &mut paragraphs);
    }
    (lines, paragraphs)
}

/// The things that must match, besides the bytes. Destinations are one set for
/// a whole request.
type Scope = (Source, Option<Role>, Trust, u32);

/// Units with equal scope and raw bytes, in the order of their first copy.
fn groups(context: &Context, units: &[Unit]) -> Vec<Vec<Unit>> {
    let body = context.bytes();
    let mut scopes: HashMap<Scope, usize> = HashMap::new();
    let scope_of: Vec<usize> = context
        .blocks()
        .iter()
        .map(|b| {
            let next = scopes.len();
            let scope = (b.source, b.role, b.trust, b.anchors.segment);
            *scopes.entry(scope).or_insert(next)
        })
        .collect();
    // The map compares the bytes themselves after a hash hit.
    let mut seen: HashMap<(usize, &[u8]), usize> = HashMap::new();
    let mut groups: Vec<Vec<Unit>> = Vec::new();
    for &unit in units {
        let key = (scope_of[unit.block], &body[unit.raw.range()]);
        let at = *seen.entry(key).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[at].push(unit);
    }
    groups.retain(|group| group.len() > 1);
    groups
}

fn lines_of(first: usize, last: usize) -> String {
    if first == last {
        format!("line {}", first + 1)
    } else {
        format!("lines {}-{}", first + 1, last + 1)
    }
}

/// Decides one group. The edits are returned only if it saves bytes.
fn decide(
    context: &Context,
    operation: Operation,
    units: &[Unit],
    label: u32,
) -> (Change, Vec<Edit>) {
    let blocks = context.blocks();
    let sample = units[0];
    // Runs of adjacent copies, as ranges of `units`.
    let mut runs: Vec<(usize, usize)> = vec![(0, 1)];
    for at in 1..units.len() {
        let (before, unit) = (units[at - 1], units[at]);
        if before.block == unit.block && before.last + 1 == unit.first {
            runs.last_mut().expect("never empty").1 = at + 1;
        } else {
            runs.push((at, at + 1));
        }
    }
    let lines = operation == Operation::Lines;

    let mut listed = String::new();
    for &(from, to) in runs.iter().filter(|r| units[r.0].block == sample.block) {
        let (first, last) = (units[from].first, units[to - 1].last);
        let comma = if listed.is_empty() { "" } else { ", " };
        let _ = match first == last {
            true => write!(listed, "{comma}{}", first + 1),
            false => write!(listed, "{comma}{}-{}", first + 1, last + 1),
        };
    }
    if units.last().is_some_and(|u| u.block != sample.block) {
        listed.push_str(" here and in later blocks");
    }
    let above = lines_of(sample.first, sample.last);
    let verb = if lines { "occurs" } else { "occur" };
    let mut summary = format!(
        "[repeat {label}: {above} above {verb} {} times in all, at lines {listed}",
        units.len()
    );

    let newline = |end| {
        let raw = newline_after(&blocks[sample.block], end);
        std::str::from_utf8(&context.bytes()[raw.range()]).expect("the body is JSON")
    };
    // A line's text ends with its newline; a paragraph's stops before it.
    let sample_end = if lines { line_end(context, sample) } else { "" };

    let (_, first_end) = runs[0];
    let mut edits = Vec::new();
    let mut references = Vec::new();
    let (mut before, mut after) = (0u64, 0u64);
    let mut saved = false;
    for (number, &(from, to)) in runs.iter().enumerate() {
        let (head, tail) = (units[from], units[to - 1]);
        let ending = if lines { line_end(context, tail) } else { "" };
        let (at, text, marker, copies) = if number == 0 {
            let at = RawSpan {
                start: sample.raw.end,
                end: tail.raw.end,
            };
            if first_end > 1 {
                let left = lines_of(units[1].first, tail.last);
                let _ = write!(summary, "; {left} left out here");
            }
            summary.push(']');
            // The marker goes on a line of its own, and the body ends as the
            // run did.
            let marker = match (first_end > 1, lines, sample_end) {
                (true, ..) => format!("{summary}{ending}"),
                (false, true, "") => format!("\\n{summary}"),
                (false, true, end) => format!("{summary}{end}"),
                (false, false, _) => {
                    let end = newline(sample.text.end);
                    let end = if end.is_empty() { "\\n" } else { end };
                    format!("{end}{summary}")
                }
            };
            let text = TextSpan {
                start: sample.text.end,
                end: tail.text.end,
            };
            (at, text, marker, to - 1)
        } else {
            let at = RawSpan {
                start: head.raw.start,
                end: tail.raw.end,
            };
            let what = if lines { "line" } else { "paragraph" };
            let were = if head.first == tail.last {
                "was"
            } else {
                "were"
            };
            let here = lines_of(head.first, tail.last);
            let marker = format!("[repeat {label}: {here} {were} that {what} again]{ending}");
            let text = TextSpan {
                start: head.text.start,
                end: tail.text.end,
            };
            (at, text, marker, to - from)
        };
        let width = at.end - at.start;
        // A later run that its marker would not shorten stays as it is.
        let replace = number == 0 || marker.len() < width;
        if replace {
            before += width as u64;
            after += marker.len() as u64;
            saved |= copies > 0;
            edits.push(Edit {
                at,
                marker,
                block: blocks[head.block].id.clone(),
                text,
                operation,
                label,
                kept: (blocks[sample.block].id.clone(), sample.text),
                sample: sample.raw,
                copies,
            });
        }
        references.push(occurrence(
            &blocks[head.block],
            (head.first, tail.last),
            (head.text.start, tail.text.end),
            to - from,
            replace && copies > 0,
        ));
    }
    let gain = saved && after < before;
    if !gain {
        edits.clear();
        for reference in &mut references {
            reference.replaced = false;
        }
    }
    let change = Change {
        operation,
        label: if gain { label } else { 0 },
        sample: occurrence(
            &blocks[sample.block],
            (sample.first, sample.last),
            (sample.text.start, sample.text.end),
            1,
            false,
        ),
        references,
        count: units.len(),
        reason: match gain {
            true => ChangeReason::ExactRepeat,
            false => ChangeReason::NoGain,
        },
        before,
        after,
        restoration: match gain {
            true => Restoration::Reversible,
            false => Restoration::Restored,
        },
    };
    (change, edits)
}

fn occurrence(
    block: &Block,
    (first, last): (usize, usize),
    (start, end): (usize, usize),
    copies: usize,
    replaced: bool,
) -> Occurrence {
    Occurrence {
        block: block.id.clone(),
        bytes: ByteRange::new(start as u64, end as u64),
        lines: LineRange {
            first: first + 1,
            last: last + 1,
        },
        copies,
        handle: None,
        replaced,
    }
}

/// The inverse of [`splice`], reading each sample from `body` itself.
fn expand(body: &[u8], edits: &[Edit]) -> Option<Vec<u8>> {
    unsplice(body, edits, |edit, moved, original| {
        let start = moved(edit.sample.start)?;
        let sample = body.get(start..start + (edit.sample.end - edit.sample.start))?;
        // A paragraph's copy is the sample once; a line run is it many times,
        // and the first paragraph run has nothing to give back.
        for _ in 0..edit.copies {
            original.extend_from_slice(sample);
        }
        Some(())
    })
}

/// What both operations would write, in the order of the body, before the
/// whole body is measured. It depends on the original and the two flags alone.
pub(crate) fn planned(
    context: &Context,
    with_lines: bool,
    with_paragraphs: bool,
) -> (Vec<Change>, Vec<Edit>) {
    let (mut lines, paragraphs) = units(context);
    let mut changes = Vec::new();
    let mut edits = Vec::new();
    let mut label = 1;
    // Lines of applied paragraphs, samples included, which stay as they are.
    let mut claimed: Vec<(usize, usize, usize)> = Vec::new();
    let mut run = |operation, units: &[Unit], claimed: &mut Vec<(usize, usize, usize)>| {
        for group in groups(context, units) {
            let (change, found) = decide(context, operation, &group, label);
            if !found.is_empty() {
                label += 1;
                if operation == Operation::Paragraphs {
                    claimed.extend(group.iter().map(|u| (u.block, u.first, u.last)));
                }
            }
            changes.push(change);
            edits.extend(found);
        }
    };
    if with_paragraphs {
        run(Operation::Paragraphs, &paragraphs, &mut claimed);
    }
    if with_lines {
        claimed.sort_unstable();
        lines.retain(|line| {
            let next =
                claimed.partition_point(|&(b, first, _)| (b, first) <= (line.block, line.first));
            !next
                .checked_sub(1)
                .is_some_and(|i| claimed[i].0 == line.block && line.first <= claimed[i].2)
        });
        run(Operation::Lines, &lines, &mut claimed);
    }
    edits.sort_by_key(|e| (e.at.start, e.at.end));

    (changes, edits)
}

/// Proposes the cleanup of one request. The result is the original whenever it
/// would not be smaller, could not be measured or did not check out.
pub fn clean(context: &Context, options: &Options<'_>) -> Cleaned {
    let (changes, edits) = planned(context, options.lines, options.paragraphs);
    let original = context.bytes();
    let counting = options.counting;
    let before = counting.count(original);
    let mut result = Cleaned {
        body: original.to_vec(),
        changes,
        edits: Vec::new(),
        method: counting.method(),
        before,
        after: before,
    };
    if edits.is_empty() {
        return result;
    }
    let body = splice(original, &edits);
    let expanded = expand(&body, &edits);
    let checked = check(original, &body, expanded, before, counting);
    let failure = checked.err().map(|rejected| match rejected {
        Rejected::NoGain => ChangeReason::NoGain,
        Rejected::UncertainMeasurement => ChangeReason::UncertainMeasurement,
        Rejected::Invariant => ChangeReason::Invariant,
    });
    match failure {
        Some(reason) => {
            for change in &mut result.changes {
                if change.restoration == Restoration::Reversible {
                    change.reason = reason;
                    change.restoration = Restoration::Restored;
                    change.label = 0;
                    for reference in &mut change.references {
                        reference.replaced = false;
                    }
                }
            }
        }
        None => {
            result.body = body;
            result.edits = edits;
            result.after = checked.ok();
        }
    }
    result
}
