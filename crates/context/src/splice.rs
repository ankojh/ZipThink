//! What [`dedup`](crate::dedup) and [`extract`](crate::extract) share: which
//! text may change, putting notes into the raw bytes and taking them out again,
//! the check of a proposed body, and keeping originals in a [`SourceStore`].

use std::collections::HashMap;

use zipthink_core::{
    NativeEnvelope, NewSource, Protocol, PutError, SourceCaller, SourceHandle, SourceStore,
};

use crate::{Block, BlockId, Context, RawSpan, TextSpan, map_block};

/// The revision of a block's text in every mapping made here.
pub const REVISION: u32 = 1;

/// How the size of a whole serialized body is measured, before and after.
pub trait Counting: Send + Sync {
    fn method(&self) -> &'static str;

    /// `None` when the size cannot be told with certainty.
    fn count(&self, body: &[u8]) -> Option<u64>;
}

/// The bytes of the serialized body. It is not a provider's token count.
#[derive(Debug, Clone, Copy, Default)]
pub struct ByteCount;

impl Counting for ByteCount {
    fn method(&self) -> &'static str {
        "bytes"
    }

    fn count(&self, body: &[u8]) -> Option<u64> {
        u64::try_from(body.len()).ok()
    }
}

/// The text of each block that may change: eligible and outside a cached prefix.
pub(crate) struct Free(HashMap<BlockId, Vec<TextSpan>>);

impl Free {
    pub(crate) fn of(context: &Context) -> Self {
        let mut free: HashMap<BlockId, Vec<TextSpan>> = HashMap::new();
        for interval in context.eligible() {
            if let (Some(id), Some(span), false) =
                (interval.block, interval.text, interval.anchors.cached)
            {
                free.entry(id).or_default().push(span);
            }
        }
        Self(free)
    }

    pub(crate) fn block(&self, id: &BlockId) -> Option<&[TextSpan]> {
        self.0.get(id).map(Vec::as_slice)
    }
}

/// Whether `span` lies wholly in one of the ordered spans.
pub(crate) fn inside(free: &[TextSpan], span: TextSpan) -> bool {
    let next = free.partition_point(|f| f.start <= span.start);
    next.checked_sub(1).is_some_and(|i| span.end <= free[i].end)
}

/// A note that stands at a place of the original body.
pub(crate) trait Splice {
    fn at(&self) -> RawSpan;
    /// Escaped JSON string content.
    fn note(&self) -> &str;
}

/// `edits` are in order and do not overlap.
pub(crate) fn splice<E: Splice>(original: &[u8], edits: &[E]) -> Vec<u8> {
    let mut body = Vec::with_capacity(original.len());
    let mut at = 0;
    for edit in edits {
        body.extend_from_slice(&original[at..edit.at().start]);
        body.extend_from_slice(edit.note().as_bytes());
        at = edit.at().end;
    }
    body.extend_from_slice(&original[at..]);
    body
}

/// The inverse of [`splice`]. `give` appends what stood at an edit; its second
/// argument finds an offset of the original in `body`.
pub(crate) fn unsplice<E: Splice>(
    body: &[u8],
    edits: &[E],
    mut give: impl FnMut(&E, &dyn Fn(usize) -> Option<usize>, &mut Vec<u8>) -> Option<()>,
) -> Option<Vec<u8>> {
    // For each edit, where it ends in the original and how much shorter the
    // body is up to there.
    let mut shifts: Vec<(usize, isize)> = Vec::with_capacity(edits.len());
    let mut shorter = 0isize;
    for edit in edits {
        shorter += (edit.at().end - edit.at().start) as isize - edit.note().len() as isize;
        shifts.push((edit.at().end, shorter));
    }
    let moved = |offset: usize| {
        let before = shifts.partition_point(|&(end, _)| end <= offset);
        let shift = before.checked_sub(1).map_or(0, |i| shifts[i].1);
        offset.checked_add_signed(-shift)
    };
    let mut original = Vec::new();
    let (mut read, mut done) = (0, 0isize);
    for (edit, &(_, shorter)) in edits.iter().zip(&shifts) {
        let at = edit.at().start.checked_add_signed(-done)?;
        original.extend_from_slice(body.get(read..at)?);
        give(edit, &moved, &mut original)?;
        read = at + edit.note().len();
        done = shorter;
    }
    original.extend_from_slice(body.get(read..)?);
    Some(original)
}

/// Why a proposed body is not to be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rejected {
    NoGain,
    UncertainMeasurement,
    Invariant,
}

/// The size of `body`, if it is certainly smaller than `before`, still parses
/// and `expanded` is the original.
pub(crate) fn check(
    original: &[u8],
    body: &[u8],
    expanded: Option<Vec<u8>>,
    before: Option<u64>,
    counting: &dyn Counting,
) -> Result<u64, Rejected> {
    match (before, counting.count(body)) {
        (Some(before), Some(after)) if after >= before => Err(Rejected::NoGain),
        (Some(_), Some(after)) => {
            let parses = NativeEnvelope::parse(Protocol::AnthropicMessages, body).is_ok();
            let exact = expanded.is_some_and(|expanded| expanded == original);
            match parses && exact {
                true => Ok(after),
                false => Err(Rejected::Invariant),
            }
        }
        _ => Err(Rejected::UncertainMeasurement),
    }
}

/// Puts the whole text of each block named into `store`, once, and writes its
/// handle beside every mention.
pub(crate) async fn retain(
    context: &Context,
    store: &dyn SourceStore,
    caller: &SourceCaller,
    wanted: Vec<(&BlockId, &mut Option<SourceHandle>)>,
) -> Result<(), PutError> {
    let blocks: HashMap<&BlockId, &Block> = context.blocks().iter().map(|b| (&b.id, b)).collect();
    let mut handles: HashMap<&BlockId, SourceHandle> = HashMap::new();
    for (id, slot) in wanted {
        let handle = match handles.get(id) {
            Some(handle) => handle.clone(),
            None => {
                let block = blocks.get(id).ok_or(PutError::Invalid)?;
                let text = block.text.as_ref().ok_or(PutError::Invalid)?.content();
                let all = TextSpan {
                    start: 0,
                    end: text.len(),
                };
                let allowed = map_block(block, REVISION, &[all]).ok_or(PutError::Invalid)?;
                let source = NewSource {
                    allowed: &allowed,
                    text,
                    destinations: &block.destinations,
                };
                let handle = store.put(caller, source).await?;
                handles.insert(id, handle.clone());
                handle
            }
        };
        *slot = Some(handle);
    }
    Ok(())
}
