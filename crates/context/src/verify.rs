//! Whether proposed edits may replace parts of the original request.
//!
//! [`verify`] takes the immutable [`Context`], the edits that
//! [`dedup`](crate::dedup), [`extract`](crate::extract) and
//! [`brief`](crate::brief) propose in one common form and the source map that
//! says which original text each replaces. It believes nothing an edit says of
//! itself: place, role, trust, destinations, markers, notes and the facts of a
//! rewrite are all worked out again from the original. An edit that fails is
//! restored with the smallest group that depends on it, the rest are applied to
//! a fresh view of the original and the whole is validated once more. There is
//! no repair loop and no model is asked. Any doubt sends the original.
//!
//! Only this module makes a [`VerifiedEnvelope`]. Work is near linear in the
//! request.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    sync::Arc,
};

use zipthink_core::{ByteRange, NativeEnvelope, Protocol, SourceMapping, Trust, policy::Alias};

use crate::{
    Block, BlockId, Context, Counting, Profile, RawSpan, Reason, Source, TextSpan,
    brief::{FILLER, LABELS},
    dedup::{self, Operation},
    extract::{self, LinkedUnit},
    protect::{self, TRIGGERS},
    splice::{Free, REVISION, Rejected, Splice, check, inside, splice, unsplice},
};

/// What kind of replacement an edit is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditKind {
    /// A marker for exact copies. Edits of one label stand or fall together.
    Marker { operation: Operation, label: u32 },
    /// A note for passages left out.
    Omission,
    /// A helper's rewrite of one span.
    Brief { handle: String, profile: Profile },
}

/// One replacement of original bytes and what it claims about them. `Debug`
/// shows no content.
#[derive(Clone, PartialEq, Eq)]
pub struct ProposedEdit {
    pub block: BlockId,
    /// The bytes of the original body it replaces.
    pub raw: RawSpan,
    /// Escaped JSON string content.
    pub replacement: String,
    pub kind: EditKind,
    /// Original text that must stay for the replacement to be true.
    pub depends: Vec<SourceMapping>,
    pub role: Source,
    pub trust: Trust,
    pub destinations: Arc<BTreeSet<Alias>>,
}

impl fmt::Debug for ProposedEdit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProposedEdit")
            .field("block", &self.block)
            .field("raw", &self.raw)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl Splice for ProposedEdit {
    fn at(&self) -> RawSpan {
        self.raw
    }

    fn note(&self) -> &str {
        &self.replacement
    }
}

/// Edits and, one for each in the same order, the decoded text each replaces.
#[derive(Debug, Clone, Default)]
pub struct Changes {
    pub edits: Vec<ProposedEdit>,
    pub source_map: Vec<SourceMapping>,
}

/// The mapping of one span of a block's decoded text.
pub(crate) fn mapping(block: &BlockId, span: TextSpan) -> SourceMapping {
    SourceMapping {
        source: block.as_str().to_owned(),
        revision: REVISION,
        ranges: vec![ByteRange::new(span.start as u64, span.end as u64)],
    }
}

/// Where an edit goes: its block, decoded text and raw bytes.
type Replaced<'a> = (&'a BlockId, TextSpan, RawSpan);

impl Changes {
    /// Claims for each edit what its block is in `context`. An edit of an
    /// unknown block is left out: the bytes it would replace then stay.
    pub(crate) fn collect<'a>(
        context: &Context,
        edits: impl Iterator<Item = (Replaced<'a>, String, EditKind, Vec<SourceMapping>)>,
    ) -> Self {
        let blocks: HashMap<&BlockId, &Block> =
            context.blocks().iter().map(|b| (&b.id, b)).collect();
        let mut changes = Self::default();
        for ((id, text, raw), replacement, kind, depends) in edits {
            let Some(block) = blocks.get(id) else {
                continue;
            };
            changes.source_map.push(mapping(id, text));
            changes.edits.push(ProposedEdit {
                block: id.clone(),
                raw,
                replacement,
                kind,
                depends,
                role: block.source,
                trust: block.trust,
                destinations: block.destinations.clone(),
            });
        }
        changes
    }

    /// Adds the edits of another transform of the same request.
    pub fn extend(&mut self, more: Self) {
        self.edits.extend(more.edits);
        self.source_map.extend(more.source_map);
    }
}

/// Why an edit, or the whole body, is not sent. The order is the order of
/// precedence when one reason must stand for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Finding {
    /// An edit has no usable source mapping.
    MappingIncomplete,
    /// A mapping and the bytes of its edit disagree.
    MappingMismatch,
    /// The validation after restoring did not pass.
    FinalCheckFailed,
    RoleChanged,
    TrustChanged,
    DestinationChanged,
    CachedPrefix,
    NotEditable,
    SplitLineEnding,
    ReplacementInvalid,
    NegationChanged,
    ExceptionChanged,
    ConditionChanged,
    NumberChanged,
    QuantityChanged,
    IdentifierChanged,
    CorrectionChanged,
    ConflictSideChanged,
    AttributionChanged,
    PermissionChanged,
    FailureChanged,
    ProtectedText,
    BriefMalformed,
    MarkerMismatch,
    OmissionMismatch,
    MandatoryEvidence,
    LinkedEvidence,
    ReferenceUnresolved,
    SourceNotIntact,
    OverlappingEdits,
    /// Sound by itself; restored with an edit of its group.
    RestoredWithGroup,
    NoGain,
    UncertainMeasurement,
}

impl Finding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MappingIncomplete => "mapping_incomplete",
            Self::MappingMismatch => "mapping_mismatch",
            Self::FinalCheckFailed => "final_check_failed",
            Self::RoleChanged => "role_changed",
            Self::TrustChanged => "trust_changed",
            Self::DestinationChanged => "destination_changed",
            Self::CachedPrefix => "cached_prefix",
            Self::NotEditable => "not_editable",
            Self::SplitLineEnding => "split_line_ending",
            Self::ReplacementInvalid => "replacement_invalid",
            Self::NegationChanged => "negation_changed",
            Self::ExceptionChanged => "exception_changed",
            Self::ConditionChanged => "condition_changed",
            Self::NumberChanged => "number_changed",
            Self::QuantityChanged => "quantity_changed",
            Self::IdentifierChanged => "identifier_changed",
            Self::CorrectionChanged => "correction_changed",
            Self::ConflictSideChanged => "conflict_side_changed",
            Self::AttributionChanged => "attribution_changed",
            Self::PermissionChanged => "permission_changed",
            Self::FailureChanged => "failure_changed",
            Self::ProtectedText => "protected_text",
            Self::BriefMalformed => "brief_malformed",
            Self::MarkerMismatch => "marker_mismatch",
            Self::OmissionMismatch => "omission_mismatch",
            Self::MandatoryEvidence => "mandatory_evidence",
            Self::LinkedEvidence => "linked_evidence",
            Self::ReferenceUnresolved => "reference_unresolved",
            Self::SourceNotIntact => "source_not_intact",
            Self::OverlappingEdits => "overlapping_edits",
            Self::RestoredWithGroup => "restored_with_group",
            Self::NoGain => "no_gain",
            Self::UncertainMeasurement => "uncertain_measurement",
        }
    }
}

/// What was done about the findings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Every edit is in the body.
    Applied,
    /// Some groups were restored to their original bytes.
    Restored,
    /// The body is the original.
    Original,
}

/// One checked range of a source. It names bytes and holds none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeCheck {
    /// Index of the edit in the proposals.
    pub edit: usize,
    /// Of the block's decoded text.
    pub bytes: ByteRange,
    pub reasons: BTreeSet<Finding>,
    pub restored: bool,
}

/// The checks of one block that had an edit proposed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockCheck {
    pub block: BlockId,
    pub ranges: Vec<RangeCheck>,
}

/// The content-free record of one verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationReport {
    pub blocks: Vec<BlockCheck>,
    /// Every distinct reason.
    pub reasons: BTreeSet<Finding>,
    pub action: Action,
    /// Whether a changed body passed both validations and may be sent.
    pub eligible: bool,
}

/// The only body of a transformed request that may be sent: the original, or
/// edits that passed validation. `Debug` shows no content.
#[derive(Clone)]
pub struct VerifiedEnvelope {
    original: NativeEnvelope,
    changed: Option<Vec<u8>>,
}

impl VerifiedEnvelope {
    /// Never log it.
    pub fn body(&self) -> &[u8] {
        self.changed.as_deref().unwrap_or(self.original.bytes())
    }

    /// The request as it came, kept until the send.
    pub fn original(&self) -> &[u8] {
        self.original.bytes()
    }

    pub fn changed(&self) -> bool {
        self.changed.is_some()
    }
}

impl fmt::Debug for VerifiedEnvelope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerifiedEnvelope")
            .field("changed", &self.changed())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct Verification {
    /// Indices of the edits in the final body.
    pub accepted: Vec<usize>,
    /// Indices of the edits whose original bytes are sent instead.
    pub restored: Vec<usize>,
    pub reasons: BTreeSet<Finding>,
    pub final_envelope: VerifiedEnvelope,
    pub report: ValidationReport,
}

/// An edit whose mapping holds.
#[derive(Clone)]
struct Mapped {
    edit: ProposedEdit,
    block: usize,
    span: TextSpan,
}

/// Where the mapping of an edit points, if it is complete and names the bytes
/// the edit replaces.
fn locate(
    context: &Context,
    blocks: &HashMap<&str, usize>,
    edit: &ProposedEdit,
    map: Option<&SourceMapping>,
) -> Result<(usize, TextSpan), Finding> {
    let map = map.ok_or(Finding::MappingIncomplete)?;
    let &block = blocks
        .get(map.source.as_str())
        .ok_or(Finding::MappingIncomplete)?;
    let (true, [range], Some(text)) = (
        map.revision == REVISION && map.source == edit.block.as_str(),
        map.ranges.as_slice(),
        &context.blocks()[block].text,
    ) else {
        return Err(Finding::MappingIncomplete);
    };
    let span = TextSpan {
        start: usize::try_from(range.start).map_err(|_| Finding::MappingMismatch)?,
        end: usize::try_from(range.end).map_err(|_| Finding::MappingMismatch)?,
    };
    match span.end <= text.content().len() && text.raw_span(span) == Some(edit.raw) {
        true => Ok((block, span)),
        false => Err(Finding::MappingMismatch),
    }
}

fn block_ids(context: &Context) -> HashMap<&str, usize> {
    let ids = context.blocks().iter().enumerate();
    ids.map(|(number, block)| (block.id.as_str(), number))
        .collect()
}

/// What is worked out again from the original, once for each validation.
struct Facts<'a> {
    context: &'a Context,
    free: Free,
    blocks: HashMap<&'a str, usize>,
}

impl<'a> Facts<'a> {
    fn new(context: &'a Context) -> Self {
        Self {
            context,
            free: Free::of(context),
            blocks: block_ids(context),
        }
    }

    /// Role, trust, destinations and whether these bytes may change at all.
    fn invariants(&self, mapped: &Mapped, found: &mut BTreeSet<Finding>) {
        let block = &self.context.blocks()[mapped.block];
        let (edit, span) = (&mapped.edit, mapped.span);
        if edit.role != block.source {
            found.insert(Finding::RoleChanged);
        }
        if edit.trust != block.trust {
            found.insert(Finding::TrustChanged);
        }
        if edit.destinations != block.destinations {
            found.insert(Finding::DestinationChanged);
        }
        if let Some(kept) = block.touched(span) {
            let reasons = &kept.reasons;
            let named = [
                (Reason::Negation, Finding::NegationChanged),
                (Reason::Exception, Finding::ExceptionChanged),
                (Reason::Quantity, Finding::NumberChanged),
                (Reason::Identifier, Finding::IdentifierChanged),
            ];
            let first = named.iter().find(|(reason, _)| reasons.contains(reason));
            found.insert(first.map_or(Finding::ProtectedText, |&(_, finding)| finding));
        } else if block.anchors.cached {
            found.insert(Finding::CachedPrefix);
        } else if !(self.free.block(&block.id)).is_some_and(|free| inside(free, span)) {
            found.insert(Finding::NotEditable);
        }
        let content = block.text.as_ref().map_or("", |t| t.content()).as_bytes();
        let splits = |at: usize| {
            at > 0 && content.get(at - 1) == Some(&b'\r') && content.get(at) == Some(&b'\n')
        };
        if splits(span.start) || splits(span.end) {
            found.insert(Finding::SplitLineEnding);
        }
        if decoded(&edit.replacement).is_none() {
            found.insert(Finding::ReplacementInvalid);
        }
    }
}

fn decoded(replacement: &str) -> Option<String> {
    serde_json::from_str(&format!("\"{replacement}\"")).ok()
}

/// Checks one edit against the original: its mapping, ownership, role, trust,
/// destinations and the protected text and clauses it touches. It does not
/// check what the replacement says; only [`verify`] does, and only [`verify`]
/// makes a body that may be sent.
pub fn verify_change(
    original: &Context,
    change: &ProposedEdit,
    source: &SourceMapping,
) -> BTreeSet<Finding> {
    let facts = Facts::new(original);
    match locate(original, &facts.blocks, change, Some(source)) {
        Err(finding) => BTreeSet::from([finding]),
        Ok((block, span)) => {
            let mapped = Mapped {
                edit: change.clone(),
                block,
                span,
            };
            let mut found = BTreeSet::new();
            facts.invariants(&mapped, &mut found);
            found
        }
    }
}

/// Union-find over the edits.
struct Groups(Vec<usize>);

impl Groups {
    fn root(&mut self, mut at: usize) -> usize {
        while self.0[at] != at {
            self.0[at] = self.0[self.0[at]];
            at = self.0[at];
        }
        at
    }

    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.root(a), self.root(b));
        self.0[a.max(b)] = a.min(b);
    }
}

/// Indices of `edits` in the order of the body.
fn ordered(edits: &[Mapped]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..edits.len()).collect();
    order.sort_by_key(|&i| (edits[i].edit.raw.start, edits[i].edit.raw.end));
    order
}

fn overlaps(edits: &[Mapped], order: &[usize], found: &mut [BTreeSet<Finding>]) {
    // The edit that reaches furthest so far.
    let mut held: Option<usize> = None;
    for &at in order {
        let raw = edits[at].edit.raw;
        if let Some(before) = held {
            let other = edits[before].edit.raw;
            // Two insertions at one place have no order either.
            let same = raw == other && raw.start == raw.end;
            if raw.start < other.end || same {
                found[at].insert(Finding::OverlappingEdits);
                found[before].insert(Finding::OverlappingEdits);
            }
        }
        if held.is_none_or(|before| raw.end >= edits[before].edit.raw.end) {
            held = Some(at);
        }
    }
}

/// The exact operations behind the proposals. The labels and places of the
/// markers of one depend on whether the other ran, so both validations use what
/// was proposed and not what is left of it.
#[derive(Clone, Copy)]
struct Ran {
    lines: bool,
    paragraphs: bool,
}

impl Ran {
    fn of(changes: &[ProposedEdit]) -> Self {
        let any = |wanted: Operation| {
            changes.iter().any(
                |c| matches!(c.kind, EditKind::Marker { operation, .. } if operation == wanted),
            )
        };
        Self {
            lines: any(Operation::Lines),
            paragraphs: any(Operation::Paragraphs),
        }
    }
}

/// Every marker must be one the exact operations write for this original, and
/// all of its change.
fn markers(
    facts: &Facts<'_>,
    edits: &[Mapped],
    ran: Ran,
    groups: &mut Groups,
    found: &mut [BTreeSet<Finding>],
    samples: &mut [Option<RawSpan>],
) {
    if !ran.lines && !ran.paragraphs {
        return;
    }
    let (_, expected) = dedup::planned(facts.context, ran.lines, ran.paragraphs);
    let mut wanted: HashMap<u32, usize> = HashMap::new();
    let mut places = HashMap::new();
    for edit in &expected {
        *wanted.entry(edit.label).or_default() += 1;
        places.insert((edit.at, edit.marker.as_str()), edit);
    }
    // The first edit of each label, and how many of its edits are as expected.
    let mut held: HashMap<u32, (usize, usize)> = HashMap::new();
    for (at, mapped) in edits.iter().enumerate() {
        let EditKind::Marker { operation, label } = mapped.edit.kind else {
            continue;
        };
        let entry = held.entry(label).or_insert((at, 0));
        groups.join(at, entry.0);
        let same = places.get(&(mapped.edit.raw, mapped.edit.replacement.as_str()));
        let same = same.filter(|e| {
            e.operation == operation
                && e.label == label
                && mapped.edit.depends == [mapping(&e.kept.0, e.kept.1)]
        });
        match same {
            Some(expected) => {
                entry.1 += 1;
                samples[at] = Some(expected.sample);
            }
            None => {
                found[at].insert(Finding::MarkerMismatch);
            }
        }
    }
    for (label, (first, count)) in held {
        if wanted.get(&label) != Some(&count) {
            found[first].insert(Finding::MarkerMismatch);
        }
    }
}

/// The units of `block` that `span` touches.
fn touched_units(units: &[LinkedUnit], block: usize, span: TextSpan) -> &[LinkedUnit] {
    let from = units.partition_point(|u| (u.block, u.text.end) <= (block, span.start));
    let length = units[from..]
        .iter()
        .take_while(|u| u.block == block && u.text.start < span.end)
        .count();
    &units[from..from + length]
}

/// Omissions and rewrites, against how the original's passages hang together.
fn passages(
    facts: &Facts<'_>,
    edits: &[Mapped],
    order: &[usize],
    groups: &mut Groups,
    found: &mut [BTreeSet<Finding>],
) {
    let wants = |marker: &Mapped| !matches!(marker.edit.kind, EditKind::Marker { .. });
    if !edits.iter().any(wants) {
        return;
    }
    let linked = extract::linked(facts.context, &facts.free);
    let units = linked.as_deref().unwrap_or_default();
    // Passages of each group, and how many of them are left out.
    let mut size: HashMap<usize, usize> = HashMap::new();
    for unit in units {
        *size.entry(unit.group).or_default() += 1;
    }
    let mut left_out: HashMap<usize, (usize, usize)> = HashMap::new();
    // The first edit that touches each group of passages.
    let mut first: HashMap<usize, usize> = HashMap::new();
    let mut handles = BTreeSet::new();
    let mut last_handle = 0;
    let mut any_brief = None;
    for &at in order {
        let mapped = &edits[at];
        if !wants(mapped) || found[at].contains(&Finding::OverlappingEdits) {
            continue;
        }
        let touched = touched_units(units, mapped.block, mapped.span);
        for unit in touched {
            groups.join(at, *first.entry(unit.group).or_insert(at));
        }
        match &mapped.edit.kind {
            EditKind::Omission => {
                if linked.is_err() {
                    found[at].insert(Finding::ReferenceUnresolved);
                    continue;
                }
                // Whole paragraphs, from the first to the last.
                let whole = touched.first().zip(touched.last()).filter(|(head, tail)| {
                    head.text.start == mapped.span.start && tail.text.end == mapped.span.end
                });
                let Some((head, tail)) = whole else {
                    found[at].insert(Finding::OmissionMismatch);
                    continue;
                };
                let note = extract::note(head.lines.first, tail.lines.last);
                if mapped.edit.replacement != note || !mapped.edit.depends.is_empty() {
                    found[at].insert(Finding::OmissionMismatch);
                }
                if touched.iter().any(|u| u.mandatory) {
                    found[at].insert(Finding::MandatoryEvidence);
                }
                for unit in touched {
                    left_out.entry(unit.group).or_insert((at, 0)).1 += 1;
                }
            }
            EditKind::Brief { handle, profile } => {
                // Without the links, every rewrite stands or falls together.
                if linked.is_err() {
                    groups.join(at, *any_brief.get_or_insert(at));
                }
                let number = handle.strip_prefix('s').and_then(|n| n.parse::<u32>().ok());
                if !handles.insert(handle) || number.is_none_or(|n| n <= last_handle) {
                    found[at].insert(Finding::AttributionChanged);
                }
                last_handle = number.unwrap_or(last_handle);
                let sided = touched.iter().any(|u| u.sided);
                rewrite(facts, mapped, handle, *profile, sided, &mut found[at]);
            }
            EditKind::Marker { .. } => {}
        }
    }
    for (group, (at, count)) in left_out {
        if size.get(&group) != Some(&count) {
            found[at].insert(Finding::LinkedEvidence);
        }
    }
}

/// The clauses of a rewrite without their labels, or `None` if it is not in the
/// form a brief is written in.
fn clauses<'a>(
    text: &'a str,
    source: &str,
    handle: &str,
    profile: Profile,
) -> Option<Vec<&'a str>> {
    let lead = &source[..source.len() - source.trim_start().len()];
    let trail = &source[source.trim_end().len()..];
    let body = text.strip_prefix(lead)?.strip_suffix(trail)?;
    let labels = LABELS.map(|(long, short)| match profile {
        Profile::Labeled => format!("[{handle}] {long}: "),
        Profile::Keywords => format!("{handle} {short}: "),
    });
    body.split('\n')
        .map(|line| {
            let clause = labels.iter().find_map(|l| line.strip_prefix(l.as_str()))?;
            (!clause.trim().is_empty()).then_some(clause)
        })
        .collect()
}

const CONDITION: &str = "if unless when whenever while until till before after since provided \
     only otherwise but however although though except than";
const CORRECTION: &str = "now actually instead correction corrected updated revised previously \
     formerly longer originally superseded";
const ATTRIBUTION: &str = "said says say told tells reported reports claimed claims states stated \
     according asked wrote writes believes thinks suggested suggests";

fn listed(list: &str, word: &str) -> bool {
    list.split_whitespace().any(|w| w == word)
}

/// The words of clauses that carry a fact exactly, in order, each with what a
/// change to it is called.
fn critical(texts: &[&str]) -> Vec<(Finding, String)> {
    let tokens: Vec<&str> = texts
        .iter()
        .flat_map(|t| t.split_whitespace())
        .map(protect::bare)
        .filter(|t| !t.is_empty())
        .collect();
    let mut found = Vec::new();
    for (number, &token) in tokens.iter().enumerate() {
        let lower = token.to_ascii_lowercase().replace('’', "'");
        let unsigned = token.trim_start_matches(['-', '+', '$', '~', '<', '>', '=']);
        if unsigned.starts_with(|c: char| c.is_ascii_digit()) {
            // The number with its sign and unit, joined or the next word.
            let end = unsigned.find(|c: char| !(c.is_ascii_digit() || ".,:".contains(c)));
            let next = tokens.get(number + 1).copied().unwrap_or_default();
            let unit = match end {
                Some(_) => "",
                None if listed(FILLER, &next.to_ascii_lowercase()) => "",
                None => next,
            };
            found.push((Finding::NumberChanged, format!("{token} {unit}")));
        } else if protect::identifier(token) {
            found.push((Finding::IdentifierChanged, token.to_owned()));
        }
        if lower.ends_with("n't") {
            found.push((Finding::NegationChanged, lower.clone()));
        }
        for word in lower.split(['-', '\'', '/']) {
            let finding = match TRIGGERS.get(word) {
                Some(Reason::Negation) => Finding::NegationChanged,
                Some(Reason::Exception) => Finding::ExceptionChanged,
                Some(Reason::Quantity) => Finding::QuantityChanged,
                Some(Reason::Permission) => Finding::PermissionChanged,
                Some(Reason::Failure) => Finding::FailureChanged,
                Some(_) => Finding::ProtectedText,
                None => continue,
            };
            found.push((finding, word.to_owned()));
        }
        if listed(CONDITION, &lower) {
            found.push((Finding::ConditionChanged, lower.clone()));
        }
        if listed(CORRECTION, &lower) {
            found.push((Finding::CorrectionChanged, lower.clone()));
        }
        if listed(ATTRIBUTION, &lower) {
            let who = number.checked_sub(1).map_or("", |i| tokens[i]);
            let whom = tokens.get(number + 1).copied().unwrap_or_default();
            let near = match lower.as_str() {
                "according" => whom,
                _ => who,
            };
            let near = near.to_ascii_lowercase();
            found.push((Finding::AttributionChanged, format!("{near} {lower}")));
        }
    }
    found
}

fn plain_words(texts: &[&str]) -> Vec<String> {
    texts
        .iter()
        .flat_map(|t| t.split_whitespace())
        .map(|t| protect::bare(t).to_ascii_lowercase())
        .filter(|t| !t.is_empty() && !listed(FILLER, t))
        .collect()
}

/// What a rewrite says against what its one source says, word by word. Nothing
/// here judges meaning: what cannot be compared exactly fails.
fn rewrite(
    facts: &Facts<'_>,
    mapped: &Mapped,
    handle: &str,
    profile: Profile,
    sided: bool,
    found: &mut BTreeSet<Finding>,
) {
    let block = &facts.context.blocks()[mapped.block];
    // Exactly a span the helper is offered.
    let offered = facts
        .free
        .block(&block.id)
        .is_some_and(|free| free.binary_search(&mapped.span).is_ok());
    if !offered || mapped.edit.depends != [mapping(&block.id, mapped.span)] {
        found.insert(Finding::BriefMalformed);
    }
    let Some(text) = &block.text else { return };
    let source = &text.content()[mapped.span.range()];
    let Some(written) = decoded(&mapped.edit.replacement) else {
        return;
    };
    if source.is_ascii() && !written.is_ascii() {
        found.insert(Finding::ReplacementInvalid);
    }
    let Some(clauses) = clauses(&written, source, handle, profile) else {
        found.insert(Finding::BriefMalformed);
        // What it says is still compared, label words and all.
        let had: BTreeSet<String> = critical(&[source]).into_iter().map(|c| c.1).collect();
        for (finding, word) in critical(&[&written]) {
            if !had.contains(&word) {
                found.insert(finding);
            }
        }
        return;
    };
    let (before, after) = (critical(&[source]), critical(&clauses));
    if before != after {
        let of = |all: &[(Finding, String)], kind| -> Vec<String> {
            let same = all.iter().filter(|(k, _)| *k == kind);
            same.map(|(_, word)| word.clone()).collect()
        };
        let kinds: BTreeSet<Finding> = before.iter().chain(&after).map(|c| c.0).collect();
        let changed: Vec<Finding> = kinds
            .into_iter()
            .filter(|&kind| of(&before, kind) != of(&after, kind))
            .collect();
        match changed.is_empty() {
            // Each kind is whole, but their order is not.
            true => found.insert(Finding::CorrectionChanged),
            false => {
                found.extend(changed);
                true
            }
        };
    }
    // A name the source does not have, away from the start of a clause.
    let said: BTreeSet<String> = plain_words(&[source]).into_iter().collect();
    let new_name = clauses.iter().any(|clause| {
        clause.split_whitespace().skip(1).any(|token| {
            let token = protect::bare(token);
            token.starts_with(char::is_uppercase) && !said.contains(&token.to_ascii_lowercase())
        })
    });
    if new_name {
        found.insert(Finding::AttributionChanged);
    }
    // One side of a known conflict or correction keeps every telling word.
    let claims = source.split_whitespace().any(|w| {
        let word = protect::bare(w).to_ascii_lowercase();
        ["is", "are", "was", "were"].contains(&word.as_str()) || listed(CORRECTION, &word)
    });
    if sided && claims {
        let mut kept = plain_words(&clauses).into_iter();
        let all = plain_words(&[source])
            .into_iter()
            .all(|word| kept.any(|k| k == word));
        if !all {
            found.insert(Finding::ConflictSideChanged);
        }
    }
}

/// One validation of a set of edits against the original. For each, why it
/// must be restored; empty if it may stand.
fn validate(context: &Context, edits: &[Mapped], ran: Ran) -> Vec<BTreeSet<Finding>> {
    let facts = Facts::new(context);
    let mut found = vec![BTreeSet::new(); edits.len()];
    for (mapped, found) in edits.iter().zip(&mut found) {
        let block = &context.blocks()[mapped.block];
        let text = block.text.as_ref();
        if text.and_then(|t| t.raw_span(mapped.span)) != Some(mapped.edit.raw) {
            found.insert(Finding::MappingMismatch);
        }
        facts.invariants(mapped, found);
    }
    let order = ordered(edits);
    overlaps(edits, &order, &mut found);
    let mut groups = Groups((0..edits.len()).collect());
    let mut samples = vec![None; edits.len()];
    markers(&facts, edits, ran, &mut groups, &mut found, &mut samples);
    passages(&facts, edits, &order, &mut groups, &mut found);
    spread(&mut groups, &mut found);

    // A marker is true only while its sample stands. What would stay is in
    // order and apart, so each sample is looked up once.
    let staying: Vec<RawSpan> = order
        .iter()
        .filter(|&&i| found[i].is_empty())
        .map(|&i| edits[i].edit.raw)
        .collect();
    for (at, sample) in samples.iter().enumerate() {
        let Some(sample) = sample else { continue };
        let next = staying.partition_point(|raw| raw.end <= sample.start);
        if found[at].is_empty() && staying.get(next).is_some_and(|raw| raw.start < sample.end) {
            found[at].insert(Finding::SourceNotIntact);
        }
    }
    spread(&mut groups, &mut found);
    found
}

/// Restores the whole group of every edit that fails.
fn spread(groups: &mut Groups, found: &mut [BTreeSet<Finding>]) {
    let failed: BTreeSet<usize> = (0..found.len())
        .filter(|&i| !found[i].is_empty())
        .map(|i| groups.root(i))
        .collect();
    for (at, found) in found.iter_mut().enumerate() {
        if found.is_empty() && failed.contains(&groups.root(at)) {
            found.insert(Finding::RestoredWithGroup);
        }
    }
}

/// Verifies `changes` against `original`, restores what is unsafe and validates
/// the result once more. `source_map` has one entry for each change; if any is
/// incomplete or disagrees with its change, the original is sent.
pub fn verify(
    original: &Context,
    changes: &[ProposedEdit],
    source_map: &[SourceMapping],
    counting: &dyn Counting,
) -> Verification {
    verify_between(original, changes, source_map, counting, |_| {})
}

/// [`verify`], with a place between the two validations that only the tests of
/// this module can use.
fn verify_between(
    original: &Context,
    changes: &[ProposedEdit],
    source_map: &[SourceMapping],
    counting: &dyn Counting,
    between: impl FnOnce(&mut Vec<Mapped>),
) -> Verification {
    let blocks = block_ids(original);
    let ran = Ran::of(changes);
    let mut found = vec![BTreeSet::new(); changes.len()];
    let mut mapped = Vec::with_capacity(changes.len());
    // The change each of `mapped` came from.
    let mut origin = Vec::with_capacity(changes.len());
    let mut broken = BTreeSet::new();
    for (number, edit) in changes.iter().enumerate() {
        match locate(original, &blocks, edit, source_map.get(number)) {
            Ok((block, span)) => {
                origin.push(number);
                mapped.push(Mapped {
                    edit: edit.clone(),
                    block,
                    span,
                });
            }
            Err(finding) => {
                broken.insert(finding);
                found[number].insert(finding);
            }
        }
    }
    if source_map.len() != changes.len() {
        broken.insert(Finding::MappingIncomplete);
    }

    let mut body = None;
    let mut whole = broken;
    if whole.is_empty() {
        for (first, &number) in validate(original, &mapped, ran).into_iter().zip(&origin) {
            found[number] = first;
        }
        let mut staying: Vec<Mapped> = mapped
            .into_iter()
            .zip(&origin)
            .filter(|&(_, &number)| found[number].is_empty())
            .map(|(mapped, _)| mapped)
            .collect();
        between(&mut staying);
        if !staying.is_empty() {
            match finish(original, staying, ran, counting) {
                Ok(changed) => body = Some(changed),
                Err(finding) => {
                    whole.insert(finding);
                }
            }
        }
    }

    let accepted: Vec<usize> = match body {
        Some(_) => (0..changes.len())
            .filter(|&i| found[i].is_empty())
            .collect(),
        None => Vec::new(),
    };
    if body.is_none() {
        for found in &mut found {
            if found.is_empty() {
                found.extend(whole.iter().copied());
            }
        }
    }
    let restored: Vec<usize> = (0..changes.len())
        .filter(|&i| !found[i].is_empty())
        .collect();
    let mut reasons = whole;
    reasons.extend(found.iter().flatten().copied());
    let action = match (&body, restored.is_empty()) {
        (Some(_), true) => Action::Applied,
        (Some(_), false) => Action::Restored,
        (None, _) => Action::Original,
    };
    let report = ValidationReport {
        blocks: by_block(changes, source_map, found),
        reasons: reasons.clone(),
        action,
        eligible: body.is_some(),
    };
    Verification {
        accepted,
        restored,
        reasons,
        final_envelope: VerifiedEnvelope {
            original: original.envelope().clone(),
            changed: body,
        },
        report,
    }
}

/// The one validation of the whole: the accepted edits on a fresh view of the
/// original, and the body they make.
fn finish(
    original: &Context,
    staying: Vec<Mapped>,
    ran: Ran,
    counting: &dyn Counting,
) -> Result<Vec<u8>, Finding> {
    if validate(original, &staying, ran)
        .iter()
        .any(|f| !f.is_empty())
    {
        return Err(Finding::FinalCheckFailed);
    }
    let order = ordered(&staying);
    let edits: Vec<ProposedEdit> = order.iter().map(|&i| staying[i].edit.clone()).collect();
    let bytes = original.bytes();
    let body = splice(bytes, &edits);
    let expanded = unsplice(&body, &edits, |edit, _, out| {
        out.extend_from_slice(bytes.get(edit.raw.range())?);
        Some(())
    });
    check(bytes, &body, expanded, counting.count(bytes), counting).map_err(|rejected| {
        match rejected {
            Rejected::NoGain => Finding::NoGain,
            Rejected::UncertainMeasurement => Finding::UncertainMeasurement,
            Rejected::Invariant => Finding::FinalCheckFailed,
        }
    })?;
    NativeEnvelope::parse(Protocol::AnthropicMessages, body.as_slice())
        .map_err(|_| Finding::FinalCheckFailed)?;
    Ok(body)
}

fn by_block(
    changes: &[ProposedEdit],
    source_map: &[SourceMapping],
    found: Vec<BTreeSet<Finding>>,
) -> Vec<BlockCheck> {
    let mut blocks: BTreeMap<&BlockId, Vec<RangeCheck>> = BTreeMap::new();
    for (number, (edit, reasons)) in changes.iter().zip(found).enumerate() {
        let mapped = source_map.get(number).and_then(|m| m.ranges.first());
        blocks.entry(&edit.block).or_default().push(RangeCheck {
            edit: number,
            bytes: mapped.copied().unwrap_or(ByteRange::new(0, 0)),
            restored: !reasons.is_empty(),
            reasons,
        });
    }
    blocks
        .into_iter()
        .map(|(block, ranges)| BlockCheck {
            block: block.clone(),
            ranges,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zipthink_core::{RunId, TraceId};

    use super::*;
    use crate::{ByteCount, Grant, Options, SelectionOptions, clean, select};

    /// A small seeded generator, so that a failure repeats.
    struct Seeded(u64);

    impl Seeded {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    const PARTS: [&str; 10] = [
        "The cache came back ahead of the build and the lookup took a while to return",
        "Do not restart the worker during maintenance.",
        "Retry 3 times within 50 ms, except on release days.",
        "WARN retrying source map lookup from the map store for the build",
        "Le déploiement a été relancé — voilà 🚀 für die Prüfung",
        "Set retry_backoff in src/deploy.rs before the release.",
        "The lookup is a retry of the request while the map store is slow to answer it",
        "",
        "    indented = code()",
        "日本語のログ行はここにあります",
    ];

    fn context(random: &mut Seeded) -> Context {
        let mut documents = Vec::new();
        for _ in 0..1 + random.below(2) {
            let ending = ["\n", "\r\n", "\n\n", "\r\n\r\n"][random.below(4)];
            let repeated = PARTS[random.below(PARTS.len())];
            let mut text = String::new();
            for _ in 0..6 + random.below(20) {
                match random.below(3) {
                    0 => text.push_str(repeated),
                    _ => text.push_str(PARTS[random.below(PARTS.len())]),
                }
                text.push_str(ending);
            }
            text.push_str(&format!("{repeated}{ending}").repeat(random.below(8)));
            documents.push(json!({"type": "document",
                "source": {"type": "text", "media_type": "text/plain", "data": text}}));
        }
        documents.push(json!({"type": "text", "text": "Why did the lookup retry?"}));
        let body = json!({"model": "m", "max_tokens": 16,
            "messages": [{"role": "user", "content": documents}]})
        .to_string();
        let native = NativeEnvelope::parse(Protocol::AnthropicMessages, body.as_bytes()).unwrap();
        let grant = Grant {
            destinations: BTreeSet::from([Alias::new("main").unwrap()]),
            ..Grant::default()
        };
        let run = RunId::new("run_a").unwrap();
        let trace = TraceId::new("trc_00000000000000000000000000000000").unwrap();
        Context::index(&native, &run, &trace, &grant).unwrap()
    }

    fn check(context: &Context, changes: &Changes) -> Verification {
        verify(context, &changes.edits, &changes.source_map, &ByteCount)
    }

    /// Every protected string is still in the body as often as before.
    fn protected_intact(context: &Context, body: &[u8]) -> bool {
        let decoded: serde_json::Value = serde_json::from_slice(body).unwrap();
        let sent = decoded["messages"][0]["content"].as_array().unwrap();
        context.blocks().iter().zip(sent).all(|(block, sent)| {
            let Some(text) = &block.text else { return true };
            let now = sent["source"]["data"].as_str();
            let now = now.or(sent["text"].as_str()).unwrap_or_default();
            // In order, each after the last.
            let mut from = 0;
            block.protected.iter().all(|kept| {
                let part = &text.content()[kept.span.range()];
                now[from..]
                    .find(part)
                    .map(|at| from += at + part.len())
                    .is_some()
            })
        })
    }

    /// An edit over one protected character, claiming everything truthfully.
    fn over(block: &Block, span: TextSpan) -> (ProposedEdit, SourceMapping) {
        let edit = ProposedEdit {
            block: block.id.clone(),
            raw: block.text.as_ref().unwrap().raw_span(span).unwrap(),
            replacement: "~".to_owned(),
            kind: EditKind::Omission,
            depends: Vec::new(),
            role: block.source,
            trust: block.trust,
            destinations: block.destinations.clone(),
        };
        (edit, mapping(&block.id, span))
    }

    #[test]
    fn test_e06_3() {
        let mut random = Seeded(0x5eed_e063);
        // One offset of an accepted edit moves after the first validation.
        let log = loop {
            let context = context(&mut random);
            let changes = clean(&context, &Options::default()).proposals(&context);
            if !changes.edits.is_empty() {
                break (context, changes);
            }
        };
        let (context_, changes) = log;
        let mut passes = 0;
        let broken = verify_between(
            &context_,
            &changes.edits,
            &changes.source_map,
            &ByteCount,
            |staying| {
                passes += 1;
                staying[0].edit.raw.start += 1;
            },
        );
        assert_eq!(passes, 1);
        assert_eq!(broken.final_envelope.body(), context_.bytes());
        assert!(!broken.final_envelope.changed() && broken.accepted.is_empty());
        assert_eq!(broken.reasons, BTreeSet::from([Finding::FinalCheckFailed]));
        // So does a map that is short of one entry.
        let short = verify(
            &context_,
            &changes.edits,
            &changes.source_map[1..],
            &ByteCount,
        );
        assert_eq!(short.final_envelope.body(), context_.bytes());

        let (mut safe, mut mutations) = (0, 0);
        for _ in 0..60 {
            let context = context(&mut random);
            let cleaned = clean(&context, &Options::default()).proposals(&context);
            let chosen = select(
                &context,
                &SelectionOptions {
                    floor: 0,
                    ..SelectionOptions::default()
                },
            )
            .proposals(&context);
            for changes in [&cleaned, &chosen] {
                let found = check(&context, changes);
                assert!(found.restored.is_empty(), "{:?}", found.reasons);
                assert!(protected_intact(&context, found.final_envelope.body()));
                safe += found.accepted.len();
            }

            // Every protected span, one character of it at a time.
            for block in context.blocks() {
                let Some(text) = &block.text else { continue };
                for kept in &block.protected {
                    let part = &text.content()[kept.span.range()];
                    let Some(picked) = part.char_indices().nth(random.below(part.chars().count()))
                    else {
                        continue;
                    };
                    let start = kept.span.start + picked.0;
                    let span = TextSpan {
                        start,
                        end: start + picked.1.len_utf8(),
                    };
                    if text.raw_span(span).is_none() {
                        continue;
                    }
                    let (edit, source) = over(block, span);
                    assert!(!verify_change(&context, &edit, &source).is_empty());
                    let mut changes = cleaned.clone();
                    changes.edits.push(edit);
                    changes.source_map.push(source);
                    let found = check(&context, &changes);
                    assert!(found.restored.contains(&(changes.edits.len() - 1)));
                    assert!(protected_intact(&context, found.final_envelope.body()));
                    mutations += 1;
                }
            }

            // A safe edit, spoiled one way at a time.
            for changes in [&cleaned, &chosen] {
                if changes.edits.is_empty() {
                    continue;
                }
                let at = random.below(changes.edits.len());
                for way in 0..5 {
                    let mut spoiled = changes.clone();
                    let edit = &mut spoiled.edits[at];
                    match way {
                        0 => edit.raw.end += 1,
                        1 => edit.raw.start = edit.raw.start.saturating_sub(1),
                        2 => edit.replacement.push('!'),
                        3 => edit.trust = Trust::TrustedExecutor,
                        _ => {
                            // The same bytes a second time.
                            let again = edit.clone();
                            spoiled.edits.push(again);
                            spoiled.source_map.push(spoiled.source_map[at].clone());
                        }
                    }
                    if way == 3 && spoiled.edits[at].trust == changes.edits[at].trust {
                        continue;
                    }
                    let found = check(&context, &spoiled);
                    assert!(found.restored.contains(&at), "way {way}");
                    assert!(protected_intact(&context, found.final_envelope.body()));
                    mutations += 1;
                }
            }
        }
        // A verifier that rejected everything would fail here.
        assert!(safe > 100 && mutations > 300, "{safe} {mutations}");
    }
}
