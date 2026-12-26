//! The input-only strategy: what to send instead of a request, or why the
//! request is sent as it is. Nothing here does I/O or sends; a helper call is
//! the caller's to make, through the [`Coordinator`](crate::Coordinator).
//!
//! Every transform proposes edits of the original: exact cleanup first, then
//! either extraction or a helper's brief. Each stretch of text has one owner,
//! so a later transform's edit of claimed text is dropped. The edits are
//! verified together once, restoring what fails, and the whole serialized body
//! is counted again.

use zipthink_context::{
    Action, BlockId, ByteCount, Changes, Context, Counting, EditKind, Options, Profile, Route,
    Selection, SelectionOptions, ValidationReport, VerifiedEnvelope, brief, clean, plan, select,
    verify,
};
use zipthink_core::{ByteRange, SourceMapping};

/// What may follow the exact cleanup.
#[derive(Clone, Copy, Default)]
pub enum Second<'a> {
    #[default]
    None,
    /// Leave out the passages that do not bear on the current request.
    Extract(SelectionOptions<'a>),
    /// A helper's rewrite of what cleanup left untouched.
    Brief(Route<'a>, Profile),
}

#[derive(Clone, Copy)]
pub struct InputOptions<'a> {
    pub cleanup: bool,
    pub second: Second<'a>,
    pub counting: &'a dyn Counting,
}

impl Default for InputOptions<'_> {
    fn default() -> Self {
        Self {
            cleanup: true,
            second: Second::None,
            counting: &ByteCount,
        }
    }
}

impl InputOptions<'_> {
    /// Exact cleanup, then extraction, by the byte count: no helper.
    pub fn local() -> Self {
        Self {
            second: Second::Extract(SelectionOptions::default()),
            ..Self::default()
        }
    }
}

/// One proposed replacement and what became of it. It names bytes and holds
/// none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputChange {
    /// `repeat`, `omission` or `brief`.
    pub transform: &'static str,
    pub block: BlockId,
    /// Of the block's decoded text.
    pub bytes: ByteRange,
    /// The original bytes are sent after all.
    pub restored: bool,
    /// Original text that stays, which the replacement relies on.
    pub depends: Vec<SourceMapping>,
}

/// The content-free record of one plan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputRecord {
    pub changes: Vec<InputChange>,
    /// Why each transform that changed nothing did not, and what verification
    /// found.
    pub reasons: Vec<&'static str>,
    /// Why the body is not all that was asked for: what verification undid,
    /// or why no helper was asked. `None` otherwise.
    pub note: Option<&'static str>,
}

#[derive(Debug)]
// One of these is made per request and moved once, so its size costs nothing.
#[allow(clippy::large_enum_variant)]
pub enum Input {
    /// Send the request as it came.
    Original(&'static str),
    /// Send this verified body, which is smaller than the original.
    Verified(VerifiedEnvelope, InputRecord),
}

/// The one helper call a plan asks for.
pub struct HelperAsk {
    pub system: &'static str,
    /// Content of the request: never log or store it.
    pub user: String,
    /// The reply of the scripted helper of an offline run.
    pub scripted: String,
}

/// The local edits and, for a brief, what to ask.
pub struct InputDraft<'a> {
    context: &'a Context,
    counting: &'a dyn Counting,
    local: Changes,
    reasons: Vec<&'static str>,
    /// Why there would be no change at all.
    idle: &'static str,
    /// Why no brief is to be asked for, if one was wanted.
    refused: Option<&'static str>,
    brief: Option<(zipthink_context::Plan<'a>, Profile)>,
}

/// The plan of a request with no helper reply.
pub fn plan_input(context: &Context, options: &InputOptions<'_>) -> Input {
    draft(context, options).finish(None)
}

/// Makes the local edits and decides what a helper is to be asked.
pub fn draft<'a>(context: &'a Context, options: &InputOptions<'a>) -> InputDraft<'a> {
    let mut local = Changes::default();
    let mut reasons = Vec::new();
    let mut idle = None;
    if options.cleanup {
        let cleaned = clean(
            context,
            &Options {
                counting: options.counting,
                ..Options::default()
            },
        );
        match cleaned.suppressed() {
            None => local = cleaned.proposals(context),
            Some(reason) => {
                reasons.push(reason);
                idle = Some(reason).filter(|r| *r != "no_repeats");
            }
        }
    }
    // Text a later transform may neither replace nor take away.
    let claimed: Vec<SourceMapping> = local
        .source_map
        .iter()
        .chain(local.edits.iter().flat_map(|e| &e.depends))
        .cloned()
        .collect();
    let (mut asked, mut refused) = (None, None);
    match options.second {
        Second::None => {}
        Second::Extract(mut selection) => {
            selection.counting = options.counting;
            let selection = select(context, &selection);
            match selection.suppressed() {
                None => local.extend(unclaimed(context, &selection, &claimed)),
                Some(reason) => {
                    reasons.push(reason);
                    idle = idle.or(Some(reason));
                }
            }
        }
        Second::Brief(route, profile) => {
            match plan(context, &route).and_then(|plan| plan.without(&claimed)) {
                Ok(plan) => asked = Some((plan, profile)),
                Err(reason) => {
                    reasons.push(reason);
                    (idle, refused) = (Some(reason), Some(reason));
                }
            }
        }
    }
    InputDraft {
        context,
        counting: options.counting,
        local,
        idle: idle
            .or_else(|| reasons.first().copied())
            .unwrap_or("no_gain"),
        reasons,
        refused,
        brief: asked,
    }
}

impl InputDraft<'_> {
    /// `None` if no helper is to be called.
    pub fn ask(&self) -> Option<HelperAsk> {
        self.brief.as_ref().map(|(plan, _)| HelperAsk {
            system: brief::INSTRUCTION,
            user: plan.payload(),
            scripted: plan.scripted_reply(),
        })
    }

    /// Verifies the edits. `reply` is the helper's, or why its call failed, and
    /// is `None` if no call was made. A failed or unusable reply sends the
    /// original.
    pub fn finish(self, reply: Option<Result<&str, &'static str>>) -> Input {
        self.finish_keeping(reply).0
    }

    /// As [`InputDraft::finish`], with the edits that are in the body, for a
    /// recovery of what they took out. They hold content: never log them.
    pub(crate) fn finish_keeping(
        mut self,
        reply: Option<Result<&str, &'static str>>,
    ) -> (Input, Changes) {
        let original = |reason| (Input::Original(reason), Changes::default());
        if let (Some((plan, profile)), Some(reply)) = (&self.brief, reply) {
            let accepted = reply.and_then(|reply| plan.accept(reply, *profile, self.counting));
            match accepted {
                Ok(candidate) => self.local.extend(candidate.proposals()),
                Err(reason) => return original(reason),
            }
        }
        if self.local.edits.is_empty() {
            return original(self.idle);
        }
        let found = verify(
            self.context,
            &self.local.edits,
            &self.local.source_map,
            self.counting,
        );
        let envelope = found.final_envelope;
        let note = note(&found.report);
        if !envelope.changed() {
            return original(note.unwrap_or("invariant_failed"));
        }
        let before = self.counting.count(envelope.original());
        match (before, self.counting.count(envelope.body())) {
            (Some(before), Some(after)) if after < before => {}
            (Some(_), Some(_)) => return original("no_gain"),
            _ => return original("uncertain_measurement"),
        }
        let changes = self
            .local
            .edits
            .iter()
            .zip(&self.local.source_map)
            .enumerate()
            .filter_map(|(at, (edit, map))| {
                Some(InputChange {
                    transform: match edit.kind {
                        EditKind::Marker { .. } => "repeat",
                        EditKind::Omission => "omission",
                        EditKind::Brief { .. } => "brief",
                    },
                    block: edit.block.clone(),
                    bytes: *map.ranges.first()?,
                    restored: found.restored.contains(&at),
                    depends: edit.depends.clone(),
                })
            })
            .collect();
        let mut reasons = self.reasons;
        reasons.extend(note);
        reasons.extend(found.reasons.iter().map(|r| r.as_str()));
        let record = InputRecord {
            changes,
            reasons,
            note: note.or(self.refused),
        };
        let restored = &found.restored;
        let edits = self.local.edits.into_iter().zip(self.local.source_map);
        let mut applied = Changes::default();
        for (at, (edit, map)) in edits.enumerate() {
            if !restored.contains(&at) {
                applied.edits.push(edit);
                applied.source_map.push(map);
            }
        }
        (Input::Verified(envelope, record), applied)
    }
}

/// The reason verification gives, `None` if every edit was applied.
fn note(report: &ValidationReport) -> Option<&'static str> {
    match report.action {
        Action::Applied => None,
        Action::Restored => Some("partly_restored"),
        // The findings are in order of precedence.
        Action::Original => report.reasons.first().map(|r| r.as_str()),
    }
}

fn touches(a: &ByteRange, b: &ByteRange) -> bool {
    let empty = a.start == a.end || b.start == b.end;
    match empty {
        true => a.start <= b.end && b.start <= a.end,
        false => a.start < b.end && b.start < a.end,
    }
}

/// The omissions that neither touch claimed text nor belong to a linked group
/// of one that does: linked passages are left out together or not at all.
fn unclaimed(context: &Context, selection: &Selection, claimed: &[SourceMapping]) -> Changes {
    let mut proposed = selection.proposals(context);
    let hits = |map: &SourceMapping, source: &str, bytes: &ByteRange| {
        map.source == source && map.ranges.iter().any(|r| touches(r, bytes))
    };
    let mut dropped: Vec<bool> = proposed
        .source_map
        .iter()
        .map(|map| {
            claimed
                .iter()
                .any(|c| c.ranges.iter().any(|r| hits(map, &c.source, r)))
        })
        .collect();
    loop {
        let mut more = Vec::new();
        for group in selection.groups().iter().filter(|g| g.omitted.is_some()) {
            let edits: Vec<usize> = (0..proposed.edits.len())
                .filter(|&at| {
                    let map = &proposed.source_map[at];
                    let mut passages = group.passages.iter();
                    passages.any(|p| hits(map, p.block.as_str(), &p.bytes))
                })
                .collect();
            if edits.iter().any(|&at| dropped[at]) {
                more.extend(edits.into_iter().filter(|&at| !dropped[at]));
            }
        }
        if more.is_empty() {
            break;
        }
        for at in more {
            dropped[at] = true;
        }
    }
    let mut keep = dropped.iter().map(|d| !d);
    proposed.edits.retain(|_| keep.next() == Some(true));
    let mut keep = dropped.iter().map(|d| !d);
    proposed.source_map.retain(|_| keep.next() == Some(true));
    proposed
}
