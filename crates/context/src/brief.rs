//! A compact input brief: a helper model rewrites eligible spans, and ZipThink
//! puts each rewrite back where its span stood, under a source handle.
//!
//! [`plan`] decides before anything is sent and gives the helper's payload. The
//! reply is untrusted: [`Plan::accept`] bounds it, resolves every handle and
//! measures the whole body. A [`Candidate`] is provisional. Nothing here says
//! that a rewrite means what its source meant; that is verification's job.

use std::{collections::BTreeSet, fmt, sync::Arc};

use serde_json::{Value, json};
use zipthink_core::{
    BriefClause, BriefDraft, BriefSource, BriefV1, ByteRange, SourceMapping, Trust, policy::Alias,
};

use crate::{
    BlockId, Context, Counting, RawSpan, Source, TextSpan, map_block,
    splice::{Free, REVISION, Rejected, Splice, check, splice, unsplice},
    verify::{Changes, EditKind},
};

/// Changes whenever the instruction, the payload, a serializer or a check does.
pub const VERSION: &str = "brief.2";
/// The helper's instruction, the system prompt of its one call.
pub const INSTRUCTION: &str = include_str!("../../../prompts/brief/brief.2.md");
/// A shorter span cannot pay for its own label.
const MIN_SPAN: usize = 64;
/// Under this much eligible text no helper call can be worth its price.
const MIN_ELIGIBLE: usize = 1024;
const MAX_SOURCES: usize = 64;
const MAX_REPLY_BYTES: usize = 16 * 1024;
/// The draft, a list, a clause and its references.
const MAX_DEPTH: usize = 4;
/// Quotation marks of the reply, two to a string, keys included.
const MAX_QUOTES: usize = 1024;
const MAX_CLAUSES: usize = 64;
const MAX_TEXT: usize = 4096;
/// Words the `keywords` serializer drops. No negation, condition or number.
pub(crate) const FILLER: &str = "a an the of is are was were be been being that this these those \
                                 it its and then there here which has have had";

/// How a brief is written into the body.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Profile {
    #[default]
    Labeled,
    Keywords,
}

impl Profile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Labeled => "labeled",
            Self::Keywords => "keywords",
        }
    }
}

/// Where the helper call would go.
#[derive(Debug, Clone, Copy)]
pub struct Route<'a> {
    /// Every source sent must list it as a destination.
    pub connection: &'a Alias,
    /// It leaves this machine.
    pub external: bool,
    /// The policy lets nothing leave this machine.
    pub local_only: bool,
}

struct Offered {
    id: String,
    block: usize,
    span: TextSpan,
    raw: RawSpan,
}

/// The spans a helper may be shown, each under a handle.
pub struct Plan<'a> {
    context: &'a Context,
    offered: Vec<Offered>,
}

impl fmt::Debug for Plan<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Plan")
            .field("sources", &self.offered.len())
            .finish_non_exhaustive()
    }
}

const TOO_SHORT: &str = "request_too_short";

/// Chooses what a helper would see, or says why it is not to be called.
pub fn plan<'a>(context: &'a Context, route: &Route<'_>) -> Result<Plan<'a>, &'static str> {
    if route.local_only && route.external {
        return Err("local_only");
    }
    let free = Free::of(context);
    let mut offered = Vec::new();
    let mut eligible = 0;
    for (number, block) in context.blocks().iter().enumerate() {
        let Some(text) = &block.text else { continue };
        for &span in free.block(&block.id).unwrap_or_default() {
            let part = &text.content()[span.range()];
            if part.trim().len() < MIN_SPAN {
                continue;
            }
            if !block.destinations.contains(route.connection) {
                return Err("destination_denied");
            }
            let raw = context
                .check_edit(&block.id, span)
                .map_err(|_| "invariant_failed")?;
            eligible += part.len();
            offered.push(Offered {
                id: format!("s{}", offered.len() + 1),
                block: number,
                span,
                raw,
            });
        }
    }
    if eligible < MIN_ELIGIBLE {
        return Err(TOO_SHORT);
    }
    if offered.len() > MAX_SOURCES {
        return Err("too_many_sources");
    }
    Ok(Plan { context, offered })
}

/// One span a brief rewrites, with what ZipThink knows of it. A helper can
/// write none of this.
pub struct BriefChange {
    pub handle: String,
    pub block: BlockId,
    /// The bytes of the block's decoded text that were replaced.
    pub mapping: SourceMapping,
    pub role: Source,
    pub trust: Trust,
    pub destinations: Arc<BTreeSet<Alias>>,
    /// Where it stood in the original body.
    pub raw: RawSpan,
    profile: Profile,
    /// The span of the block's decoded text.
    text: TextSpan,
    /// What stands there now, as escaped JSON string content.
    note: String,
}

impl BriefChange {
    pub fn replacement(&self) -> &str {
        &self.note
    }
}

impl Splice for BriefChange {
    fn at(&self) -> RawSpan {
        self.raw
    }

    fn note(&self) -> &str {
        &self.note
    }
}

impl fmt::Debug for BriefChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BriefChange")
            .field("handle", &self.handle)
            .field("block", &self.block)
            .field("raw", &self.raw)
            .finish_non_exhaustive()
    }
}

/// A proposed body. It is unverified and no policy may send it as verified.
pub struct Candidate {
    pub body: Vec<u8>,
    pub brief: BriefV1,
    /// In the order of the body.
    pub changes: Vec<BriefChange>,
    /// Whole serialized bodies, by the counting method given.
    pub before: u64,
    pub after: u64,
}

impl fmt::Debug for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Candidate")
            .field("changes", &self.changes)
            .field("before", &self.before)
            .field("after", &self.after)
            .finish_non_exhaustive()
    }
}

impl Candidate {
    /// The rewrites in the common form that
    /// [`verify`](crate::verify::verify) takes, with what each claims.
    pub fn proposals(&self) -> Changes {
        let mut changes = Changes::default();
        for change in &self.changes {
            let kind = EditKind::Brief {
                handle: change.handle.clone(),
                profile: change.profile,
            };
            let own = crate::verify::mapping(&change.block, change.text);
            changes.source_map.push(own.clone());
            changes.edits.push(crate::verify::ProposedEdit {
                block: change.block.clone(),
                raw: change.raw,
                replacement: change.note.clone(),
                kind,
                depends: vec![own],
                role: change.role,
                trust: change.trust,
                destinations: change.destinations.clone(),
            });
        }
        changes
    }
}

/// The labels a clause is written with, in the order of the lists.
pub(crate) const LABELS: [(&str, &str); 5] = [
    ("Goal", "goal"),
    ("Constraint", "rule"),
    ("Evidence", "fact"),
    ("Assumption", "guess"),
    ("Open question", "open"),
];

/// The five lists of a draft, under the names both serializers use.
fn lists(draft: &BriefDraft) -> [(&'static str, &'static str, &[BriefClause]); 5] {
    let [goal, rule, fact, guess, open] = LABELS;
    [
        (goal.0, goal.1, draft.goal.as_slice()),
        (rule.0, rule.1, &draft.constraints),
        (fact.0, fact.1, &draft.evidence),
        (guess.0, guess.1, &draft.assumptions),
        (open.0, open.1, &draft.open_questions),
    ]
}

/// Bounds the reply before it is parsed: its size, nesting and strings.
fn bounded(reply: &str) -> bool {
    if reply.len() > MAX_REPLY_BYTES {
        return false;
    }
    let (mut depth, mut quotes) = (0usize, 0usize);
    let (mut string, mut escaped) = (false, false);
    for byte in reply.bytes() {
        if escaped {
            escaped = false;
            continue;
        }
        match byte {
            b'\\' if string => escaped = true,
            b'"' => {
                string = !string;
                quotes += 1;
            }
            b'{' | b'[' if !string => depth += 1,
            b'}' | b']' if !string => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth > MAX_DEPTH || quotes > MAX_QUOTES {
            return false;
        }
    }
    true
}

fn words(text: &str, profile: Profile) -> String {
    let all = text.split_whitespace();
    let kept: Vec<&str> = match profile {
        Profile::Labeled => all.collect(),
        Profile::Keywords => all
            .filter(|w| !FILLER.split_whitespace().any(|f| w.eq_ignore_ascii_case(f)))
            .collect(),
    };
    kept.join(" ")
}

/// JSON string content, without its quotes.
fn escape(text: &str) -> String {
    let quoted = Value::String(text.into()).to_string();
    quoted[1..quoted.len() - 1].into()
}

impl Plan<'_> {
    fn text(&self, source: &Offered) -> &str {
        let text = self.context.blocks()[source.block].text.as_ref();
        &text.expect("offered from text").content()[source.span.range()]
    }

    /// Leaves out every span that holds text another transform of the same
    /// request replaces or depends on, so that each stretch has one owner.
    pub fn without(mut self, claimed: &[SourceMapping]) -> Result<Self, &'static str> {
        let blocks = self.context.blocks();
        self.offered.retain(|offered| {
            let (id, span) = (blocks[offered.block].id.as_str(), offered.span);
            !claimed.iter().filter(|c| c.source == id).any(|c| {
                c.ranges
                    .iter()
                    .any(|r| r.start <= span.end as u64 && span.start as u64 <= r.end)
            })
        });
        for (number, offered) in self.offered.iter_mut().enumerate() {
            offered.id = format!("s{}", number + 1);
        }
        let eligible: usize = self.offered.iter().map(|s| self.text(s).len()).sum();
        match eligible < MIN_ELIGIBLE {
            true => Err(TOO_SHORT),
            false => Ok(self),
        }
    }

    /// The user message of the helper call: the sources as delimited data, and
    /// nothing else of the request.
    pub fn payload(&self) -> String {
        let sources: Vec<Value> = self
            .offered
            .iter()
            .map(|s| json!({"id": s.id, "text": self.text(s)}))
            .collect();
        json!({ "sources": sources }).to_string()
    }

    /// The reply of the scripted helper of an offline run: the start of each
    /// source. It exercises the checks and measures nothing about a model.
    pub fn scripted_reply(&self) -> String {
        let evidence: Vec<Value> = self
            .offered
            .iter()
            .map(|s| {
                let start: Vec<&str> = self.text(s).split_whitespace().take(8).collect();
                json!({"text": start.join(" "), "refs": [s.id]})
            })
            .collect();
        json!({ "evidence": evidence }).to_string()
    }

    /// Makes a body of the helper's reply, or says why the original stays.
    pub fn accept(
        &self,
        reply: &str,
        profile: Profile,
        counting: &dyn Counting,
    ) -> Result<Candidate, &'static str> {
        if !bounded(reply) {
            return Err("reply_too_large");
        }
        let draft: BriefDraft = serde_json::from_str(reply).map_err(|_| "reply_malformed")?;
        let notes = self.place(&draft, profile)?;

        let mut changes = Vec::with_capacity(self.offered.len());
        for (source, note) in self.offered.iter().zip(notes) {
            let block = &self.context.blocks()[source.block];
            let part = self.text(source);
            // The space around the span stays, so that words do not run on.
            let lead = &part[..part.len() - part.trim_start().len()];
            let trail = &part[part.trim_end().len()..];
            changes.push(BriefChange {
                handle: source.id.clone(),
                block: block.id.clone(),
                mapping: map_block(block, REVISION, &[source.span]).ok_or("invariant_failed")?,
                role: block.source,
                trust: block.trust,
                destinations: block.destinations.clone(),
                raw: source.raw,
                profile,
                text: source.span,
                note: escape(&format!("{lead}{note}{trail}")),
            });
        }
        let original = self.context.bytes();
        let body = splice(original, &changes);
        let expanded = unsplice(&body, &changes, |change, _, out| {
            out.extend_from_slice(original.get(change.raw.start..change.raw.end)?);
            Some(())
        });
        let before = counting.count(original);
        let after =
            check(original, &body, expanded, before, counting).map_err(
                |rejected| match rejected {
                    Rejected::NoGain => "no_gain",
                    Rejected::UncertainMeasurement => "uncertain_measurement",
                    Rejected::Invariant => "invariant_failed",
                },
            )?;
        let brief = BriefV1 {
            version: "1".into(),
            goal: draft.goal,
            constraints: draft.constraints,
            evidence: draft.evidence,
            assumptions: draft.assumptions,
            open_questions: draft.open_questions,
            source_refs: self
                .offered
                .iter()
                .zip(&changes)
                .map(|(s, change)| BriefSource {
                    id: s.id.clone(),
                    block: change.block.to_string(),
                    range: ByteRange::new(s.span.start as u64, s.span.end as u64),
                })
                .collect(),
        };
        Ok(Candidate {
            body,
            brief,
            changes,
            before: before.ok_or("uncertain_measurement")?,
            after,
        })
    }

    /// The lines that go to each offered span, in the order offered.
    ///
    /// A clause cites one span: two spans of one block have protected text
    /// between them, which a merged clause would move across. Every span needs
    /// a clause, so nothing beside a kept exception is silently dropped.
    fn place(&self, draft: &BriefDraft, profile: Profile) -> Result<Vec<String>, &'static str> {
        let mut lines: Vec<Vec<String>> = vec![Vec::new(); self.offered.len()];
        let mut seen = BTreeSet::new();
        let mut count = 0;
        for (label, short, clauses) in lists(draft) {
            let mut last = 0;
            for clause in clauses {
                count += 1;
                if count > MAX_CLAUSES || clause.text.len() > MAX_TEXT {
                    return Err("reply_too_large");
                }
                let text = words(&clause.text, profile);
                if text.is_empty() {
                    return Err("reply_malformed");
                }
                let [handle] = clause.refs.as_slice() else {
                    return Err(match clause.refs.len() {
                        0 => "reply_malformed",
                        _ => "several_sources",
                    });
                };
                let at = self.offered.iter().position(|s| s.id == *handle);
                let at = at.ok_or("unknown_source")?;
                if at < last {
                    return Err("out_of_order");
                }
                last = at;
                if !seen.insert((at, text.clone())) {
                    return Err("duplicate_clause");
                }
                lines[at].push(match profile {
                    Profile::Labeled => format!("[{handle}] {label}: {text}"),
                    Profile::Keywords => format!("{handle} {short}: {text}"),
                });
            }
        }
        if lines.iter().any(Vec::is_empty) {
            return Err("missing_source");
        }
        Ok(lines.into_iter().map(|lines| lines.join("\n")).collect())
    }
}
