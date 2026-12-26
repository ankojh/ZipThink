//! The passages that bear on the current request, chosen whole and left in
//! their places.
//!
//! [`select`] cuts the readable text of an indexed request into paragraphs,
//! joins the ones that must stay together and ranks the groups by the distinct
//! query terms and exact identifiers they hold. It only ever leaves text out:
//! what remains is the original bytes, in their blocks and order, and each run
//! left out has a note, a [`SourceMapping`] and a reason. Notes are never read
//! back.
//!
//! Only paragraphs that lie wholly inside an [eligible](Context::eligible)
//! interval of an uncached block, and are not part of the current request, can
//! be left out. Everything else is mandatory, and so is every group that holds
//! a mandatory passage. Every doubt keeps text: a missing, repeated or
//! unclear reference sends the whole original.
//!
//! Words are compared in a lowercased copy. The rules are English. Nothing is
//! read as an instruction, nothing leaves the process and, but for
//! [`Selection::retain`], nothing is stored. Work is at most n log n.

use std::{
    cmp::Reverse,
    collections::{BTreeSet, HashMap, HashSet},
};

use zipthink_core::{ByteRange, PutError, SourceCaller, SourceHandle, SourceMapping, SourceStore};

use crate::{
    Block, BlockId, ByteCount, Context, Counting, LineRange, RawSpan, Reason, Source, TextSpan,
    splice::{Free, REVISION, Rejected, Splice, check, inside, retain, splice, unsplice},
    verify::{Changes, EditKind},
};

/// Distinct query terms that are compared; the rest are ignored.
const QUERY_TERMS: usize = 256;
/// The most labels one bracketed range may stand for.
const RANGE: u32 = 20;

/// The retained-context floor and the maximum, in bytes of decoded text of the
/// passages that are ranked. Mandatory passages count toward neither.
#[derive(Clone, Copy)]
pub struct SelectionOptions<'a> {
    pub floor: u64,
    pub limit: u64,
    pub counting: &'a dyn Counting,
}

impl Default for SelectionOptions<'_> {
    fn default() -> Self {
        Self {
            floor: 2 * 1024,
            limit: 32 * 1024,
            counting: &ByteCount,
        }
    }
}

/// Why two passages are one group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Link {
    /// A footnote, reference, section or anchor and its target.
    Citation,
    /// A defined term and where it is used.
    Definition,
    Correction,
    /// The same subject with different values.
    Conflict,
    /// An exception, a lead-in or a passage that refers to its neighbor.
    Qualifier,
}

/// Matches of distinct query terms. Identifiers are compared first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Score {
    pub identifiers: u32,
    /// All matched terms, identifiers included.
    pub terms: u32,
}

/// One paragraph of one source. It names bytes and holds none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passage {
    pub block: BlockId,
    pub revision: u32,
    /// Its number among the paragraphs of its block, from 0.
    pub ordinal: usize,
    /// Of the block's decoded text.
    pub bytes: ByteRange,
    pub lines: LineRange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OmissionReason {
    /// No query term, and the floor was already held.
    NotRelevant,
    /// It matched but did not fit under the maximum.
    OverBudget,
}

impl OmissionReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRelevant => "not_relevant",
            Self::OverBudget => "over_budget",
        }
    }
}

/// Passages that are kept or left out together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// In source order.
    pub passages: Vec<Passage>,
    pub links: BTreeSet<Link>,
    pub score: Score,
    /// Kept whatever its score: protected, a heading, a correction, outside
    /// what may change, or linked to such a passage.
    pub mandatory: bool,
    /// `None` if the group is in the body to send.
    pub omitted: Option<OmissionReason>,
}

/// A reference and its target, always in the same source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Citation {
    pub block: BlockId,
    /// Lines of the passage that refers.
    pub from: LineRange,
    /// Lines of the passage referred to.
    pub target: LineRange,
}

/// One run of text that is not in the body to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Omission {
    pub block: BlockId,
    pub bytes: ByteRange,
    pub lines: LineRange,
    pub reason: OmissionReason,
    /// Set by [`Selection::retain`]: the handle of the whole block's text.
    pub handle: Option<SourceHandle>,
}

impl Omission {
    pub fn mapping(&self) -> SourceMapping {
        SourceMapping {
            source: self.block.as_str().to_owned(),
            revision: REVISION,
            ranges: vec![self.bytes],
        }
    }
}

/// The numbers of one selection, with no content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub groups: usize,
    pub selected: usize,
    pub mandatory: usize,
    pub not_relevant: usize,
    pub over_budget: usize,
    pub omissions: usize,
    pub omitted_lines: usize,
    /// How the serialized body was measured. Bytes are not provider tokens.
    pub method: &'static str,
    pub before: Option<u64>,
    pub after: Option<u64>,
    /// Why the original is sent; `None` if text was left out.
    pub reason: Option<&'static str>,
}

struct Edit {
    at: RawSpan,
    block: BlockId,
    /// What `at` is in the block's decoded text.
    text: TextSpan,
    note: String,
    original: Box<[u8]>,
}

impl Splice for Edit {
    fn at(&self) -> RawSpan {
        self.at
    }

    fn note(&self) -> &str {
        &self.note
    }
}

/// A proposed body and the typed record of it. `Debug` is not derived: the body
/// is private content.
pub struct Selection {
    body: Vec<u8>,
    groups: Vec<Group>,
    citations: Vec<Citation>,
    omissions: Vec<Omission>,
    edits: Vec<Edit>,
    reason: Option<&'static str>,
    method: &'static str,
    before: Option<u64>,
    after: Option<u64>,
}

impl Selection {
    /// The body to send: the original unless text was left out. Never log it.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// Ranked: best score first, then source order. Empty if the request was
    /// given up before ranking.
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    pub fn citations(&self) -> &[Citation] {
        &self.citations
    }

    /// In source order. Empty when the original is sent.
    pub fn omissions(&self) -> &[Omission] {
        &self.omissions
    }

    pub fn changed(&self) -> bool {
        !self.edits.is_empty()
    }

    /// Why the whole body is the original; `None` if it changed.
    pub fn suppressed(&self) -> Option<&'static str> {
        self.reason
    }

    pub fn report(&self) -> Report {
        let count = |wanted: Option<OmissionReason>| {
            self.groups.iter().filter(|g| g.omitted == wanted).count()
        };
        let lines = |o: &Omission| o.lines.last - o.lines.first + 1;
        Report {
            groups: self.groups.len(),
            selected: count(None),
            mandatory: self.groups.iter().filter(|g| g.mandatory).count(),
            not_relevant: count(Some(OmissionReason::NotRelevant)),
            over_budget: count(Some(OmissionReason::OverBudget)),
            omissions: self.omissions.len(),
            omitted_lines: self.omissions.iter().map(lines).sum(),
            method: self.method,
            before: self.before,
            after: self.after,
            reason: self.reason,
        }
    }

    /// The expanded view: the original body, rebuilt from [`Selection::body`]
    /// and the omitted bytes.
    pub fn expand(&self) -> Option<Vec<u8>> {
        expand(&self.body, &self.edits)
    }

    /// The omissions in the common form that
    /// [`verify`](crate::verify::verify) takes.
    pub fn proposals(&self, context: &Context) -> Changes {
        Changes::collect(
            context,
            self.edits.iter().map(|edit| {
                let replaced = (&edit.block, edit.text, edit.at);
                (replaced, edit.note.clone(), EditKind::Omission, Vec::new())
            }),
        )
    }

    /// Puts the text of every block with an omission into `store` and records
    /// the handles. A failure leaves the body usable.
    pub async fn retain(
        &mut self,
        context: &Context,
        store: &dyn SourceStore,
        caller: &SourceCaller,
    ) -> Result<(), PutError> {
        let omissions = self.omissions.iter_mut();
        let wanted = omissions.map(|o| (&o.block, &mut o.handle)).collect();
        retain(context, store, caller, wanted).await
    }
}

fn expand(body: &[u8], edits: &[Edit]) -> Option<Vec<u8>> {
    unsplice(body, edits, |edit, _, original| {
        original.extend_from_slice(&edit.original);
        Some(())
    })
}

/// One paragraph while the request is read.
struct Unit {
    /// Index in the context's blocks.
    block: usize,
    ordinal: usize,
    /// First and last line, from 0.
    first: usize,
    last: usize,
    text: TextSpan,
    /// 1 to 6 for `#` headings, 7 for a bare title line.
    heading: Option<usize>,
    fenced: bool,
    /// Its block is one that selection reads for evidence.
    source: bool,
    mandatory: bool,
    /// Which query terms it or its headings hold.
    terms: Terms,
}

#[derive(Debug, Clone, Copy, Default)]
struct Terms([u64; QUERY_TERMS / 64]);

impl Terms {
    fn set(&mut self, at: usize) {
        self.0[at / 64] |= 1 << (at % 64);
    }

    fn has(&self, at: usize) -> bool {
        self.0[at / 64] & (1 << (at % 64)) != 0
    }

    fn add(&mut self, other: &Self) {
        for (word, more) in self.0.iter_mut().zip(other.0) {
            *word |= more;
        }
    }

    fn count(&self, mask: &Self) -> u32 {
        let pairs = self.0.iter().zip(mask.0);
        pairs.map(|(word, mask)| (word & mask).count_ones()).sum()
    }
}

/// Union-find over the units, with the kinds of link at each root.
struct Joined {
    parent: Vec<usize>,
    links: Vec<BTreeSet<Link>>,
}

impl Joined {
    fn new(length: usize) -> Self {
        Self {
            parent: (0..length).collect(),
            links: vec![BTreeSet::new(); length],
        }
    }

    fn root(&mut self, mut at: usize) -> usize {
        while self.parent[at] != at {
            self.parent[at] = self.parent[self.parent[at]];
            at = self.parent[at];
        }
        at
    }

    fn join(&mut self, a: usize, b: usize, link: Link) {
        let (a, b) = (self.root(a), self.root(b));
        let (keep, gone) = (a.min(b), a.max(b));
        if keep != gone {
            self.parent[gone] = keep;
            let mut links = std::mem::take(&mut self.links[gone]);
            self.links[keep].append(&mut links);
        }
        self.links[keep].insert(link);
    }
}

const STOPWORDS: &str = "a about after again all also am an and any are as at be because been \
     before being below between both but by can could did do does done down during each few for \
     from further had has have having he her here hers him his how i if in into is it its just \
     may me might more most must my no nor not now of off on once one only or other our out over \
     own please same shall she should so some such tell than that the their them then there \
     these they this those through to too under until up very was we were what when where which \
     while who whom why will with would you your";

fn stopword(word: &str) -> bool {
    STOPWORDS.split_whitespace().any(|w| w == word)
}

fn listed(list: &str, word: &str) -> bool {
    list.split_whitespace().any(|w| w == word)
}

/// The words of a text, as written. A compound such as `retry_limit`, `a.b` or
/// `ERR-42` is one word; a hyphenated word without digits is its parts.
fn words(text: &str) -> impl Iterator<Item = &str> {
    const INNER: &str = "_.-:/#@";
    text.split(|c: char| !(c.is_alphanumeric() || INNER.contains(c)))
        .map(|word| word.trim_matches(|c| INNER.contains(c)))
        .flat_map(|word| {
            let plain = word.chars().all(|c| c.is_alphabetic() || c == '-');
            word.split(move |c| plain && c == '-')
        })
        .filter(|word| !word.is_empty())
}

fn identifier(word: &str) -> bool {
    let has = |test: fn(char) -> bool| word.chars().any(test);
    let camel = word
        .chars()
        .zip(word.chars().skip(1))
        .any(|(a, b)| a.is_lowercase() && b.is_uppercase());
    let capitals = word.len() > 1
        && word.chars().filter(|c| c.is_uppercase()).count() > 1
        && !has(char::is_lowercase);
    camel
        || capitals
        || word.contains(['_', '.', ':', '/', '#', '@'])
        || (has(char::is_alphabetic) && has(|c| c.is_ascii_digit()))
}

/// The distinct terms of the current request, identifiers first.
struct Query {
    places: HashMap<String, usize>,
    identifiers: Terms,
}

impl Query {
    fn of(blocks: &[Block]) -> Self {
        let texts = blocks
            .iter()
            .filter(|b| b.source == Source::CurrentRequest)
            .filter_map(|b| b.text.as_ref());
        let (mut names, mut plain) = (Vec::new(), Vec::new());
        for word in texts.flat_map(|t| words(t.content())) {
            let lower = word.to_lowercase();
            if identifier(word) {
                names.push(lower);
            } else if lower.len() > 1 && !stopword(&lower) {
                plain.push(lower);
            }
        }
        let count = names.len();
        let mut places = HashMap::new();
        let mut identifiers = Terms::default();
        for (number, term) in names.into_iter().chain(plain).enumerate() {
            let next = places.len();
            if next < QUERY_TERMS && !places.contains_key(&term) {
                if number < count {
                    identifiers.set(next);
                }
                places.insert(term, next);
            }
        }
        Self {
            places,
            identifiers,
        }
    }

    fn matched(&self, text: &str) -> Terms {
        let mut found = Terms::default();
        for word in words(text) {
            if let Some(&at) = self.places.get(&word.to_lowercase()) {
                found.set(at);
            }
        }
        found
    }
}

fn hashes(line: &str) -> Option<usize> {
    let level = line.bytes().take_while(|&b| b == b'#').count();
    ((1..=6).contains(&level) && line[level..].starts_with([' ', '\t'])).then_some(level)
}

/// The level of a paragraph that is only a title.
fn title(text: &str) -> Option<usize> {
    let lines: Vec<&str> = text.lines().take(3).collect();
    match lines[..] {
        [line] => hashes(line).or_else(|| {
            let bare = !line.ends_with(['.', '!', '?', ',', ';', ':', ')', ']'])
                && !line.starts_with(['-', '*', '[', '>', '|', ' ', '\t'])
                && line.split_whitespace().count() <= 8;
            bare.then_some(7)
        }),
        [_, under] => {
            let under = under.trim_end();
            let of = |c| under.len() > 2 && under.bytes().all(|b| b == c);
            of(b'=').then_some(1).or_else(|| of(b'-').then_some(2))
        }
        _ => None,
    }
}

/// The paragraphs of every block that may matter, in source order.
fn units(context: &Context, free: &Free, query: &Query) -> Vec<Unit> {
    let mut units = Vec::new();
    for (number, block) in context.blocks().iter().enumerate() {
        // Instructions are not evidence, and the request is the query.
        let (Some(text), false) = (
            &block.text,
            matches!(
                block.source,
                Source::Instructions | Source::CurrentRequest | Source::ToolCall | Source::Signed
            ),
        ) else {
            continue;
        };
        let content = text.content();
        let starts = text.line_starts();
        let may = free.block(&block.id);
        let source = block.exact.is_none()
            && matches!(
                block.source,
                Source::ToolOutput | Source::Attachment | Source::UserHistory | Source::Assistant
            );
        // The first line of the open paragraph and where its last line ends.
        let mut open: Option<(usize, usize)> = None;
        let (mut fence, mut fenced, mut ordinal) = (false, false, 0);
        let mut headings: Vec<(usize, Terms)> = Vec::new();
        let mut close = |open: &mut Option<(usize, usize)>, last: usize, fenced: bool| {
            let Some((first, end)) = open.take() else {
                return;
            };
            let span = TextSpan {
                start: starts[first],
                end,
            };
            let part = &content[span.range()];
            let heading = if fenced { None } else { title(part) };
            let mut terms = query.matched(part);
            if let Some(level) = heading {
                headings.retain(|&(held, _)| held < level);
                if let Some((_, above)) = headings.last() {
                    terms.add(above);
                }
                headings.push((level, terms));
            } else if let Some((_, above)) = headings.last() {
                terms.add(above);
            }
            let omissible = may.is_some_and(|free| inside(free, span));
            units.push(Unit {
                block: number,
                ordinal,
                first,
                last,
                text: span,
                heading,
                fenced,
                source,
                mandatory: !omissible || heading.is_some() || !source,
                terms,
            });
            ordinal += 1;
        };
        for (line, &start) in starts.iter().enumerate() {
            let end = starts.get(line + 1).copied().unwrap_or(content.len());
            let whole = content[start..end].trim_end_matches(['\r', '\n']);
            if whole.trim().is_empty() {
                close(&mut open, line.saturating_sub(1), fenced);
                fenced = fence;
                continue;
            }
            let mark = whole.trim_start();
            let mark = mark.starts_with("```") || mark.starts_with("~~~");
            // A `#` heading is a paragraph of its own.
            let heading = !fence && hashes(whole).is_some();
            if heading {
                close(&mut open, line.saturating_sub(1), fenced);
                fenced = false;
            }
            open.get_or_insert((line, 0)).1 = start + whole.len();
            fence ^= mark;
            fenced |= mark || fence;
            if heading {
                close(&mut open, line, false);
            }
        }
        close(&mut open, starts.len().saturating_sub(1), fenced);
    }
    units
}

/// A reference found in a passage.
#[derive(Default)]
struct References {
    /// Labels defined by a line of this passage.
    defines: Vec<String>,
    /// Labels this passage refers to.
    uses: Vec<String>,
    unclear: bool,
}

/// A label such as `3`, `4.2` or `B` without trailing punctuation.
fn label(word: &str) -> &str {
    word.trim_matches(|c: char| !c.is_alphanumeric())
}

fn numbered(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_digit())
        && word.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// The label of `Section 4`, `Table 2` or `Appendix B`, from two words.
fn named(kind: &str, word: &str) -> Option<String> {
    let (kind, word) = (label(kind).to_ascii_lowercase(), label(word));
    let letter = word.len() == 1 && word.starts_with(|c: char| c.is_ascii_uppercase());
    let fits = match kind.as_str() {
        "section" | "table" | "figure" | "clause" => numbered(word),
        "appendix" | "annex" => numbered(word) || letter,
        _ => false,
    };
    // `§4` and `section 4` are one thing.
    let kind = if kind == "clause" { "section" } else { &kind };
    fits.then(|| format!("{kind} {}", word.to_ascii_lowercase()))
}

fn slug(title: &str) -> String {
    let title = title.trim().to_lowercase();
    let kept = title
        .chars()
        .filter(|&c| c.is_alphanumeric() || c == ' ' || c == '-' || c == '_');
    kept.map(|c| if c == ' ' { '-' } else { c }).collect()
}

/// The labels a passage can be referred to by, besides bracketed ones.
fn anchors(text: &str, heading: bool) -> Vec<String> {
    let line = text.lines().next().unwrap_or_default();
    let line = line.trim_start_matches('#').trim();
    let mut words = line.split_whitespace();
    let (first, second) = (words.next().unwrap_or_default(), words.next());
    let mut found = Vec::new();
    found.extend(second.and_then(|second| named(first, second)));
    if heading {
        found.push(format!("#{}", slug(line)));
        if numbered(label(first)) {
            found.push(format!("section {}", label(first)));
        }
    }
    found
}

/// The labels inside one pair of brackets: `^a`, `3`, `1, 2` or `4-6`.
fn bracket(inner: &str) -> Option<Result<Vec<String>, ()>> {
    if let Some(name) = inner.strip_prefix('^') {
        let fits = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        let fits = !name.is_empty() && name.chars().all(fits);
        return Some(if fits {
            Ok(vec![inner.to_owned()])
        } else {
            Err(())
        });
    }
    let digits = |s: &str| !s.is_empty() && s.len() <= 4 && s.bytes().all(|b| b.is_ascii_digit());
    let mut found = Vec::new();
    for piece in inner.split(',').map(str::trim) {
        let (from, to) = piece.split_once('-').unwrap_or((piece, piece));
        if !digits(from) || !digits(to) {
            return None;
        }
        let (from, to): (u32, u32) = (from.parse().ok()?, to.parse().ok()?);
        if to < from || to - from >= RANGE {
            return Some(Err(()));
        }
        found.extend((from..=to).map(|n| n.to_string()));
    }
    Some(Ok(found))
}

fn references(text: &str) -> References {
    let mut found = References::default();
    for line in text.lines() {
        let indent = line.len() - line.trim_start().len();
        let mut at = 0;
        while let Some(open) = line[at..].find('[').map(|i| at + i) {
            let Some(close) = line[open + 1..].find([']', '[']).map(|i| open + 1 + i) else {
                break;
            };
            at = close;
            if line.as_bytes()[close] == b'[' {
                continue;
            }
            let inner = &line[open + 1..close];
            let after = &line[close + 1..];
            if let Some(target) = after.strip_prefix("(#") {
                // Bounded, so that unclosed links stay linear.
                let target = target.chars().take_while(|&c| c != ')' && c != '[');
                let target: String = target.take(100).collect();
                found.uses.push(format!("#{}", target.to_lowercase()));
                continue;
            }
            match bracket(inner) {
                _ if after.starts_with('(') => {}
                None => {}
                Some(Err(())) => found.unclear = true,
                Some(Ok(labels)) => {
                    let defines = open == indent
                        && (after.starts_with(':')
                            || (!inner.starts_with('^') && after.starts_with([' ', '\t'])));
                    match defines {
                        true => found.defines.extend(labels),
                        false => found.uses.extend(labels),
                    }
                }
            }
        }
        for mark in ['†', '‡'] {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix(mark) {
                found.defines.push(mark.to_string());
                if rest.contains(mark) {
                    found.uses.push(mark.to_string());
                }
            } else if trimmed.contains(mark) {
                found.uses.push(mark.to_string());
            }
        }
    }
    // Footnote signs this version cannot follow.
    found.unclear |= text.contains(['¹', '²', '³', '⁴', '⁵', '⁶', '⁷', '⁸', '⁹']);
    let spaced: Vec<&str> = text.split_whitespace().collect();
    for (number, word) in spaced.iter().enumerate() {
        let next = spaced.get(number + 1).copied().unwrap_or_default();
        found.uses.extend(named(word, next));
        if let Some(rest) = word.trim_start_matches('(').strip_prefix('§') {
            let rest = if rest.is_empty() { next } else { rest };
            found.uses.extend(named("section", rest));
        }
        // `see below` and the like point somewhere that cannot be told.
        let lower = word.to_ascii_lowercase();
        let pointer = listed("above below foregoing aforementioned", label(&lower));
        let previous = number.checked_sub(1).map(|i| spaced[i]).unwrap_or_default();
        let previous = previous.to_ascii_lowercase();
        let by = "see as the noted described mentioned listed shown given stated defined";
        if pointer && (listed(by, label(&previous)) || word.ends_with(['.', ',', ';', ':', ')'])) {
            found.unclear = true;
        }
    }
    found
}

/// Joins each reference to its target in the same block. An error is why no
/// reference of the request can be trusted.
fn cite(
    context: &Context,
    units: &[Unit],
    joined: &mut Joined,
) -> Result<Vec<(usize, usize)>, &'static str> {
    let part = |unit: &Unit| {
        let text = context.blocks()[unit.block].text.as_ref();
        &text.expect("units come from text").content()[unit.text.range()]
    };
    // Code, diffs and schemas are kept whole and their brackets are not
    // citations.
    let code = |unit: &Unit| {
        let block = &context.blocks()[unit.block];
        let kinds = [Reason::Code, Reason::Diff, Reason::Schema];
        unit.fenced
            || block.protected.first().is_some_and(|kept| {
                let length = block.text.as_ref().map_or(0, |t| t.content().len());
                kept.span.end - kept.span.start == length
                    && kinds.iter().any(|k| kept.reasons.contains(k))
            })
    };
    // The passages a label stands for, or `None` once it stands for two.
    let mut targets: HashMap<(usize, String), Option<usize>> = HashMap::new();
    let mut define = |key, unit| {
        targets
            .entry(key)
            .and_modify(|held| {
                if *held != Some(unit) {
                    *held = None;
                }
            })
            .or_insert(Some(unit));
    };
    let mut uses = Vec::new();
    let mut footnotes = Vec::new();
    for (number, unit) in units.iter().enumerate() {
        if !unit.source || code(unit) {
            continue;
        }
        let text = part(unit);
        let found = references(text);
        if found.unclear {
            return Err("uncertain_reference");
        }
        for anchor in anchors(text, unit.heading.is_some()) {
            define((unit.block, anchor), number);
        }
        if !found.defines.is_empty() {
            footnotes.push(number);
        }
        for label in found.defines {
            define((unit.block, label), number);
        }
        uses.extend(found.uses.into_iter().map(|label| (number, label)));
    }
    // A section runs to the next heading of its level.
    let mut ends = vec![0; units.len()];
    let mut open: Vec<(usize, usize, usize)> = Vec::new();
    for (number, unit) in units.iter().enumerate() {
        let level = unit.heading.unwrap_or(usize::MAX);
        while let Some(&(at, held, block)) = open.last() {
            if block == unit.block && held < level {
                break;
            }
            ends[at] = number;
            open.pop();
        }
        if unit.heading.is_some() {
            open.push((number, level, unit.block));
        }
    }
    for (at, ..) in open {
        ends[at] = units.len();
    }

    let mut cited = Vec::new();
    let mut used: HashSet<usize> = HashSet::new();
    let mut sections: HashSet<usize> = HashSet::new();
    let mut seen: HashSet<(usize, usize)> = HashSet::new();
    for (from, label) in uses {
        let target = match targets.get(&(units[from].block, label)) {
            None => return Err("missing_reference"),
            Some(None) => return Err("ambiguous_reference"),
            Some(&Some(target)) => target,
        };
        used.insert(target);
        if target == from || !seen.insert((from, target)) {
            continue;
        }
        joined.join(from, target, Link::Citation);
        cited.push((from, target));
        // A heading is kept anyway; what it names is its section.
        if units[target].heading.is_some() && sections.insert(target) {
            for inner in target + 1..ends[target] {
                joined.join(from, inner, Link::Citation);
            }
        } else if units[target].heading.is_some() && ends[target] > target + 1 {
            joined.join(from, target + 1, Link::Citation);
        }
    }
    // A footnote nobody points at still qualifies what is before it.
    for number in footnotes {
        if !used.contains(&number)
            && let Some(before) = previous(units, number)
        {
            joined.join(number, before, Link::Citation);
        }
    }
    Ok(cited)
}

/// The paragraph before in the same block that is not a marked heading.
fn previous(units: &[Unit], number: usize) -> Option<usize> {
    let block = units[number].block;
    let before = units[..number].iter().enumerate().rev();
    before
        .take_while(|(_, u)| u.block == block)
        .take(8)
        .find(|(_, u)| u.heading.is_none_or(|level| level > 6))
        .map(|(at, _)| at)
}

/// The term a sentence defines, lowercased.
fn defined(sentence: &str) -> Option<String> {
    let verbs = [
        " means ",
        " refers to ",
        " is defined as ",
        " stands for ",
        " denotes ",
    ];
    let at = verbs.iter().filter_map(|v| sentence.find(v)).min()?;
    let term: Vec<&str> = words(&sentence[..at])
        .skip_while(|w| listed("a an the term definition", &w.to_lowercase()))
        .take(5)
        .collect();
    let fits = (1..=4).contains(&term.len()) && !term.iter().all(|w| stopword(&w.to_lowercase()));
    fits.then(|| term.join(" ").to_lowercase())
}

/// Sentences, roughly: enough to read a subject and its value.
fn sentences(text: &str) -> impl Iterator<Item = &str> {
    text.split(['\n', ';', '!', '?'])
        .flat_map(|line| line.split(". "))
}

/// Definitions, corrections, conflicting values and neighbors that qualify.
/// Fails if a correction has nothing it could correct.
fn relate(context: &Context, units: &[Unit], joined: &mut Joined) -> Result<Vec<usize>, ()> {
    let part = |unit: &Unit| {
        let text = context.blocks()[unit.block].text.as_ref();
        &text.expect("units come from text").content()[unit.text.range()]
    };
    let lower: Vec<String> = units.iter().map(|u| part(u).to_lowercase()).collect();
    let tokens: Vec<Vec<&str>> = lower.iter().map(|text| words(text).collect()).collect();

    // Terms defined, by block.
    let mut terms: HashMap<(usize, String), usize> = HashMap::new();
    for (number, unit) in units.iter().enumerate() {
        for term in sentences(&lower[number]).filter_map(defined) {
            let first = *terms.entry((unit.block, term)).or_insert(number);
            if first != number {
                joined.join(number, first, Link::Definition);
            }
        }
    }
    let defining: HashSet<usize> = terms.keys().map(|(block, _)| *block).collect();
    for (number, unit) in units.iter().enumerate() {
        if !defining.contains(&unit.block) {
            continue;
        }
        for length in 1..=4 {
            for run in tokens[number].windows(length) {
                let mut key = (unit.block, run.join(" "));
                let mut found = terms.get(&key);
                if found.is_none() && key.1.ends_with('s') {
                    key.1.pop();
                    found = terms.get(&key);
                }
                if let Some(&definition) = found
                    && definition != number
                {
                    joined.join(number, definition, Link::Definition);
                }
            }
        }
    }

    // Exceptions, lead-ins and back references, within a block.
    for (number, unit) in units.iter().enumerate() {
        let Some(before) = previous(units, number) else {
            continue;
        };
        let first = tokens[number].first().copied().unwrap_or_default();
        let back = "however but except unless this that these those it they also otherwise such \
                    instead nor yet although though only then";
        let exception = tokens[number]
            .iter()
            .any(|w| listed("except unless exception exceptions", w));
        let lead = lower[before].trim_end().ends_with(':');
        if unit.heading.is_none() && (listed(back, first) || exception || lead) {
            joined.join(number, before, Link::Qualifier);
        }
    }

    // The same subject with two values.
    let mut claims: HashMap<(String, String), (usize, String)> = HashMap::new();
    let mut differ: HashSet<(String, String)> = HashSet::new();
    let mut again: Vec<((String, String), usize)> = Vec::new();
    for (number, text) in lower.iter().enumerate() {
        let mut claim = |key: (String, String), value: String| {
            let (_, held) = claims
                .entry(key.clone())
                .or_insert_with(|| (number, value.clone()));
            if *held != value {
                differ.insert(key.clone());
            }
            again.push((key, number));
        };
        for sentence in sentences(text) {
            let said: Vec<&str> = words(sentence).collect();
            for (at, word) in said.iter().enumerate() {
                if !word.starts_with(|c: char| c.is_ascii_digit()) {
                    continue;
                }
                let split = word.find(|c: char| !c.is_ascii_digit() && c != '.');
                let (value, mut unit) = word.split_at(split.unwrap_or(word.len()));
                if unit.is_empty() {
                    let next = said.get(at + 1).copied().unwrap_or_default();
                    if next.len() <= 8 && !stopword(next) {
                        unit = next;
                    }
                }
                let subjects = said[..at].iter().rev().take(5);
                for subject in subjects.filter(|w| !stopword(w)).take(3) {
                    let key = (format!("#{subject}"), unit.to_owned());
                    claim(key, value.to_owned());
                }
            }
            let copula = said.iter().position(|w| listed("is are was were", w));
            if let Some(at @ 1..=5) = copula {
                let subject: Vec<&str> = said[..at]
                    .iter()
                    .copied()
                    .filter(|w| !stopword(w))
                    .collect();
                let value: Vec<&str> = said[at + 1..].iter().copied().take(4).collect();
                if !subject.is_empty() && !value.is_empty() {
                    claim((subject.join(" "), String::new()), value.join(" "));
                }
            }
        }
    }
    for (key, number) in again {
        if differ.contains(&key) {
            let first = claims[&key].0;
            if first != number {
                joined.join(number, first, Link::Conflict);
            }
        }
    }

    // Corrections reach every passage that shares a telling word.
    let marks = "correction corrections corrected erratum errata supersede supersedes superseded \
                 amended amendment retracted revised";
    let corrections: Vec<usize> = (0..units.len())
        .filter(|&n| {
            tokens[n].iter().any(|w| listed(marks, w))
                || lower[n].starts_with("update:")
                || lower[n].contains("no longer")
        })
        .collect();
    let mut spread: HashMap<&str, usize> = HashMap::new();
    for said in &tokens {
        for word in said.iter().collect::<HashSet<_>>() {
            *spread.entry(word).or_default() += 1;
        }
    }
    let telling = |word: &str| {
        !stopword(word)
            && !listed(marks, word)
            && !listed("update longer", word)
            && (units.len() < 4 || spread[word] * 2 <= units.len())
            && spread[word] > 1
    };
    let mut wanted: HashMap<&str, usize> = HashMap::new();
    for &number in &corrections {
        let mut found = false;
        for &word in tokens[number].iter().filter(|w| telling(w)) {
            let first = *wanted.entry(word).or_insert(number);
            joined.join(number, first, Link::Correction);
            found = true;
        }
        if !found {
            let before = previous(units, number).ok_or(())?;
            joined.join(number, before, Link::Correction);
        }
    }
    for (number, said) in tokens.iter().enumerate() {
        for word in said {
            if let Some(&correction) = wanted.get(word)
                && correction != number
            {
                joined.join(number, correction, Link::Correction);
            }
        }
    }
    Ok(corrections)
}

struct Ranked {
    /// Indices of units, in order.
    units: Vec<usize>,
    score: Score,
    mandatory: bool,
    omitted: Option<OmissionReason>,
    links: BTreeSet<Link>,
}

/// Keeps matched groups by rank, then others in source order up to the floor.
/// `groups` are in rank order.
fn choose(
    groups: &mut [Ranked],
    units: &[Unit],
    floor: u64,
    limit: u64,
) -> Result<(), &'static str> {
    if floor > limit {
        return Err("floor_unreachable");
    }
    let size = |g: &Ranked| {
        let bytes = g.units.iter().map(|&u| units[u].text.range().len() as u64);
        bytes.sum::<u64>()
    };
    let mut used = 0u64;
    let mut best = true;
    // Unmatched groups all have the lowest score, so rank order is source
    // order for them.
    for group in groups.iter_mut().filter(|g| !g.mandatory) {
        let matched = group.score.terms > 0;
        if !matched && used >= floor {
            group.omitted = Some(OmissionReason::NotRelevant);
            continue;
        }
        let size = size(group);
        if size <= limit - used {
            used += size;
        } else if matched && best {
            // Never answer without the best evidence.
            return Err("over_limit");
        } else {
            group.omitted = Some(match matched {
                true => OmissionReason::OverBudget,
                false => OmissionReason::NotRelevant,
            });
        }
        best &= !matched;
    }
    if used < floor && groups.iter().any(|g| g.omitted.is_some()) {
        return Err("floor_unreachable");
    }
    Ok(())
}

/// What stands for lines `first` to `last`, counted from 1.
pub(crate) fn note(first: usize, last: usize) -> String {
    match first == last {
        true => format!("[left out here: 1 line, line {first}]"),
        false => format!(
            "[left out here: {} lines, lines {first}-{last}]",
            last - first + 1
        ),
    }
}

/// One paragraph and the group it must stay with, whatever the request asks.
pub(crate) struct LinkedUnit {
    /// Index in the context's blocks.
    pub(crate) block: usize,
    pub(crate) text: TextSpan,
    /// First and last line, from 1.
    pub(crate) lines: LineRange,
    pub(crate) mandatory: bool,
    pub(crate) group: usize,
    /// Its group holds a correction or two values of one subject.
    pub(crate) sided: bool,
}

/// The paragraphs of a request in source order, linked as [`select`] links
/// them. An error is why no reference of the request can be trusted.
pub(crate) fn linked(context: &Context, free: &Free) -> Result<Vec<LinkedUnit>, &'static str> {
    let mut units = units(context, free, &Query::of(context.blocks()));
    let (mut joined, _) = relations(context, &mut units)?;
    let found = units.iter().enumerate().map(|(number, unit)| {
        let group = joined.root(number);
        let links = &joined.links[group];
        LinkedUnit {
            block: unit.block,
            text: unit.text,
            lines: LineRange {
                first: unit.first + 1,
                last: unit.last + 1,
            },
            mandatory: unit.mandatory,
            group,
            sided: links.contains(&Link::Correction) || links.contains(&Link::Conflict),
        }
    });
    Ok(found.collect())
}

/// Passages that refer, and what they refer to.
type Cited = Vec<(usize, usize)>;

/// Links the units and marks corrections as mandatory.
fn relations(context: &Context, units: &mut [Unit]) -> Result<(Joined, Cited), &'static str> {
    let mut joined = Joined::new(units.len());
    let cited = cite(context, units, &mut joined)?;
    let corrections = relate(context, units, &mut joined).map_err(|()| "uncertain_reference")?;
    for number in corrections {
        units[number].mandatory = true;
    }
    Ok((joined, cited))
}

/// The note and typed record for every run of omitted paragraphs.
fn leave_out(
    context: &Context,
    free: &Free,
    units: &[Unit],
    omitted: &[Option<OmissionReason>],
) -> Option<(Vec<Omission>, Vec<Edit>)> {
    let (mut omissions, mut edits) = (Vec::new(), Vec::new());
    let mut at = 0;
    while at < units.len() {
        let Some(reason) = omitted[at] else {
            at += 1;
            continue;
        };
        let head = &units[at];
        let block = &context.blocks()[head.block];
        let may = free.block(&block.id)?;
        let mut tail = head;
        at += 1;
        while at < units.len()
            && units[at].block == head.block
            && omitted[at] == Some(reason)
            && inside(
                may,
                TextSpan {
                    start: head.text.start,
                    end: units[at].text.end,
                },
            )
        {
            tail = &units[at];
            at += 1;
        }
        let span = TextSpan {
            start: head.text.start,
            end: tail.text.end,
        };
        let raw = block.text.as_ref()?.raw_span(span)?;
        let (first, last) = (head.first + 1, tail.last + 1);
        let note = note(first, last);
        omissions.push(Omission {
            block: block.id.clone(),
            bytes: ByteRange::new(span.start as u64, span.end as u64),
            lines: LineRange { first, last },
            reason,
            handle: None,
        });
        edits.push(Edit {
            at: raw,
            block: block.id.clone(),
            text: span,
            note,
            original: context.bytes()[raw.range()].into(),
        });
    }
    Some((omissions, edits))
}

/// Proposes which passages of one request to send. The result is the original
/// whenever the selection is in doubt or would not be smaller.
pub fn select(context: &Context, options: &SelectionOptions<'_>) -> Selection {
    let original = context.bytes();
    let before = options.counting.count(original);
    let mut result = Selection {
        body: original.to_vec(),
        groups: Vec::new(),
        citations: Vec::new(),
        omissions: Vec::new(),
        edits: Vec::new(),
        reason: None,
        method: options.counting.method(),
        before,
        after: before,
    };
    result.reason = apply(context, options, &mut result).err();
    if result.reason.is_some() {
        // Nothing was left out, whatever was chosen.
        for group in &mut result.groups {
            group.omitted = None;
        }
    }
    result
}

fn apply(
    context: &Context,
    options: &SelectionOptions<'_>,
    result: &mut Selection,
) -> Result<(), &'static str> {
    let query = Query::of(context.blocks());
    if query.places.is_empty() {
        return Err("no_query");
    }
    let free = Free::of(context);
    let mut units = units(context, &free, &query);
    if units.iter().all(|u| u.mandatory) {
        return Err("nothing_to_select");
    }
    let (mut joined, cited) = relations(context, &mut units)?;
    let lines = |u: &Unit| LineRange {
        first: u.first + 1,
        last: u.last + 1,
    };
    result.citations = cited
        .iter()
        .map(|&(from, target)| Citation {
            block: context.blocks()[units[from].block].id.clone(),
            from: lines(&units[from]),
            target: lines(&units[target]),
        })
        .collect();

    // A term in more than half of the passages decides nothing.
    let mut telling = Terms::default();
    let evidence = units.iter().filter(|u| u.source && u.heading.is_none());
    let mut spread = vec![0usize; query.places.len()];
    let mut total = 0;
    for unit in evidence {
        total += 1;
        for (at, count) in spread.iter_mut().enumerate() {
            *count += usize::from(unit.terms.has(at));
        }
    }
    for (at, count) in spread.into_iter().enumerate() {
        if total < 4 || count * 2 <= total {
            telling.set(at);
        }
    }

    let mut held: HashMap<usize, usize> = HashMap::new();
    let mut members: Vec<(usize, Vec<usize>)> = Vec::new();
    for number in 0..units.len() {
        let root = joined.root(number);
        let at = *held.entry(root).or_insert_with(|| {
            members.push((root, Vec::new()));
            members.len() - 1
        });
        members[at].1.push(number);
    }
    let mut groups: Vec<Ranked> = members
        .into_iter()
        .filter(|(_, found)| found.iter().any(|&u| units[u].source))
        .map(|(root, found)| {
            let mut terms = Terms::default();
            for &unit in &found {
                terms.add(&units[unit].terms);
            }
            let mut mask = telling;
            let mandatory = found.iter().any(|&u| units[u].mandatory);
            let matched = terms.count(&mask);
            for (word, names) in mask.0.iter_mut().zip(query.identifiers.0) {
                *word &= names;
            }
            Ranked {
                score: Score {
                    identifiers: terms.count(&mask),
                    terms: matched,
                },
                mandatory,
                omitted: None,
                links: std::mem::take(&mut joined.links[root]),
                units: found,
            }
        })
        .collect();
    groups.sort_by_key(|g| (Reverse(g.score), g.units[0]));

    let chosen = match groups.iter().any(|g| g.score.terms > 0) {
        true => choose(&mut groups, &units, options.floor, options.limit),
        false => Err("no_match"),
    };
    let mut omitted = vec![None; units.len()];
    for group in &groups {
        for &unit in &group.units {
            omitted[unit] = group.omitted;
        }
    }
    result.groups = groups
        .into_iter()
        .map(|group| Group {
            passages: group
                .units
                .iter()
                .map(|&u| Passage {
                    block: context.blocks()[units[u].block].id.clone(),
                    revision: REVISION,
                    ordinal: units[u].ordinal,
                    bytes: ByteRange::new(units[u].text.start as u64, units[u].text.end as u64),
                    lines: lines(&units[u]),
                })
                .collect(),
            links: group.links,
            score: group.score,
            mandatory: group.mandatory,
            omitted: group.omitted,
        })
        .collect();
    chosen?;

    let (omissions, edits) =
        leave_out(context, &free, &units, &omitted).ok_or("invariant_failed")?;
    if edits.is_empty() {
        return Err("nothing_omitted");
    }
    let original = context.bytes();
    let body = splice(original, &edits);
    let expanded = expand(&body, &edits);
    let after =
        check(original, &body, expanded, result.before, options.counting).map_err(|rejected| {
            match rejected {
                Rejected::NoGain => "no_gain",
                Rejected::UncertainMeasurement => "uncertain_measurement",
                Rejected::Invariant => "invariant_failed",
            }
        })?;
    result.after = Some(after);
    result.body = body;
    result.edits = edits;
    result.omissions = omissions;
    Ok(())
}
