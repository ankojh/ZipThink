//! One bounded second main call that restores text a request was sent without.
//!
//! [`Recovery`] belongs to one run whose request was shortened. It takes the
//! model's [`ContextRequest`], reads the named sources through the
//! [`SourceStore`] in the run's own scope, verifies the request again with less
//! left out and sends it through the [`Coordinator`] as [`Kind::Recovery`], on
//! the run's own budget. It restores everything asked for or nothing, and it
//! logs nothing.

use std::collections::{BTreeMap, HashMap, HashSet};

use zipthink_accounting::{Reservation, Unbounded};
use zipthink_context::{BlockId, Changes, Context, Counting, Omission, TextSpan, restore, verify};
use zipthink_core::{
    ActionReport, ActionState, BoxFuture, ByteRange, CONTEXT_REQUEST_FORMAT, ContextRequest,
    ErrorCode, Fingerprint, NativeEnvelope, Resolve, RunError, SourceCaller, SourceHandle,
    SourceStore, policy::Alias,
};
use zipthink_providers::{Transport, header::HeaderMap};

use crate::{
    attempt::{Admit, Attempt, Call, Coordinator, Kind, Permit},
    cancel::RunBudget,
};

/// Bounds of one context request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryLimits {
    /// Its serialized size.
    pub request_bytes: usize,
    /// Entries of `needs_context`, repeats included.
    pub refs: usize,
    /// Text its ranges name, overlaps counted once, and text restored.
    pub bytes: u64,
}

impl Default for RecoveryLimits {
    fn default() -> Self {
        Self {
            request_bytes: 16 << 10,
            refs: 16,
            bytes: 64 << 10,
        }
    }
}

/// Waits in a queue for a permit, as [`Admit`](crate::Admit) does, but borrows
/// nothing in its future.
pub type Queue = dyn Fn() -> BoxFuture<'static, Result<Permit, RunError>> + Send + Sync;

/// What the second call is made with.
#[derive(Clone, Copy)]
pub struct Step<'a> {
    pub coordinator: &'a Coordinator,
    /// The budget the first main call was sent on.
    pub budget: &'a RunBudget,
    pub store: &'a dyn SourceStore,
    /// The scope the sources were put in.
    pub caller: &'a SourceCaller,
    /// Its connection is the destination every source is read for.
    pub transport: &'a Transport,
    pub headers: &'a HeaderMap,
    pub data_class: &'a str,
    pub origin: Option<&'a str>,
    /// The tool calls of the first answer and any still pending.
    pub actions: &'a ActionReport,
    /// The price bound of the rebuilt request, as `RateSheet::upper_bound`.
    pub price: &'a (dyn Fn(&NativeEnvelope) -> Result<Reservation, Unbounded> + Send + Sync),
    pub counting: &'a (dyn Counting + Sync),
    /// The queue of the main call, as [`Call::admit`].
    pub admit: Option<&'a Queue>,
}

/// The second call, sent. Read and finish its attempt like any other.
pub struct SecondCall {
    /// The new revision of [`Recovery::source_map`].
    pub revision: u32,
    /// The serialized size of the body that was sent.
    pub bytes: u64,
    /// The request that was sent, for a later repair. Never log its body.
    pub request: NativeEnvelope,
    pub attempt: Attempt,
}

/// What came of a context request. Only [`Outcome::Recovered`] sent anything.
/// None of the others says which source exists.
pub enum Outcome {
    Recovered(Box<SecondCall>),
    /// The run is in no state to send again, or the rebuilt request did not
    /// verify. The answer stays uncertain.
    Unavailable,
    /// A round, an extra call, the time or the money is used up.
    Exhausted,
    /// The text cannot be had by asking: ask the user, or say what is unknown.
    ClarificationRequired,
}

impl Outcome {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Recovered(_) => "recovered",
            Self::Unavailable => "unavailable",
            Self::Exhausted => "exhausted",
            Self::ClarificationRequired => "clarification_required",
        }
    }
}

impl std::fmt::Debug for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug)]
pub enum RecoveryError {
    /// `invalid_context_request`: decided before any source was read.
    InvalidContextRequest,
    /// The second call failed as a call.
    Call(RunError),
}

impl std::fmt::Display for RecoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidContextRequest => f.write_str("invalid_context_request"),
            Self::Call(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for RecoveryError {}

/// One source of a checked request.
struct Wanted {
    handle: SourceHandle,
    revision: u32,
    /// Merged and in order; `None` for the whole source.
    ranges: Option<Vec<ByteRange>>,
}

/// The recovery state of one run. It holds no source text.
pub struct Recovery<'a> {
    context: &'a Context,
    limits: RecoveryLimits,
    /// The blocks behind the handles this run gave out, and their revisions.
    sources: HashMap<SourceHandle, (BlockId, u32)>,
    sent: Changes,
    revision: u32,
    /// Sets already asked for, as fingerprints.
    asked: HashSet<[u8; 32]>,
}

impl<'a> Recovery<'a> {
    /// `None` unless the client named [`CONTEXT_REQUEST_FORMAT`]. `sent` holds
    /// the edits of the request the first call carried, and `omissions` what
    /// was left out with the handles it was retained under.
    pub fn negotiate(
        format: Option<&str>,
        context: &'a Context,
        sent: Changes,
        omissions: &[Omission],
        limits: RecoveryLimits,
    ) -> Option<Self> {
        if format != Some(CONTEXT_REQUEST_FORMAT) {
            return None;
        }
        let sources = omissions.iter().filter_map(|o| {
            let handle = o.handle.clone()?;
            Some((handle, (o.block.clone(), o.mapping().revision)))
        });
        Some(Self {
            context,
            limits,
            sources: sources.collect(),
            sent,
            revision: 1,
            asked: HashSet::new(),
        })
    }

    /// The edits of the body that was sent last, and their revision.
    pub fn source_map(&self) -> (u32, &Changes) {
        (self.revision, &self.sent)
    }

    /// Answers the context request the model made, at most by one more call.
    /// `request` is the model's own text and is trusted in nothing.
    pub async fn recover(
        &mut self,
        request: &[u8],
        step: Step<'_>,
    ) -> Result<Outcome, RecoveryError> {
        let (wanted, fingerprint) = self.check(request)?;
        if !self.asked.insert(fingerprint) {
            return Ok(Outcome::ClarificationRequired);
        }
        if let Some(stopped) = stopped(&step) {
            return Ok(stopped);
        }
        let rebuilt = match self.rebuild(&wanted, &step).await {
            Ok(rebuilt) => rebuilt,
            Err(outcome) => return Ok(outcome),
        };
        let Some((native, changes)) = rebuilt else {
            return Ok(Outcome::Unavailable);
        };
        // The clock and the client went on while the sources were read.
        if let Some(stopped) = stopped(&step) {
            return Ok(stopped);
        }
        let bound = (step.price)(&native);
        let queued = step
            .admit
            .map(|queue| move || -> BoxFuture<'_, _> { queue() });
        let call = Call {
            kind: Kind::Recovery,
            transport: step.transport,
            native: &native,
            headers: step.headers,
            data_class: step.data_class,
            origin: step.origin,
            bound: &bound,
            admit: queued.as_ref().map(|queued| queued as Admit<'_>),
        };
        match step.coordinator.dispatch(step.budget, call).await {
            Ok(attempt) => {
                self.sent = changes;
                self.revision += 1;
                Ok(Outcome::Recovered(Box::new(SecondCall {
                    revision: self.revision,
                    bytes: native.bytes().len() as u64,
                    request: native,
                    attempt,
                })))
            }
            Err(error) => match error.safe().code {
                ErrorCode::BudgetExceeded | ErrorCode::Deadline => Ok(Outcome::Exhausted),
                ErrorCode::Cancelled | ErrorCode::Conflict => Ok(Outcome::Unavailable),
                _ => Err(RecoveryError::Call(error)),
            },
        }
    }

    /// The exact format, within the limits, as unique sources and the
    /// fingerprint of that set. Reads nothing.
    fn check(&self, request: &[u8]) -> Result<(Vec<Wanted>, [u8; 32]), RecoveryError> {
        let invalid = || RecoveryError::InvalidContextRequest;
        if request.len() > self.limits.request_bytes {
            return Err(invalid());
        }
        let request: ContextRequest = serde_json::from_slice(request).map_err(|_| invalid())?;
        if request.needs_context.is_empty() || request.needs_context.len() > self.limits.refs {
            return Err(invalid());
        }
        let mut sets: BTreeMap<(String, u32), Option<Vec<ByteRange>>> = BTreeMap::new();
        for entry in request.needs_context {
            let range = match (entry.start, entry.end) {
                (None, None) => None,
                (Some(start), Some(end)) if start < end => Some(ByteRange::new(start, end)),
                _ => return Err(invalid()),
            };
            if !SourceHandle::new(&entry.handle).is_issued_form() {
                return Err(invalid());
            }
            let ranges = sets
                .entry((entry.handle, entry.revision))
                .or_insert_with(|| Some(Vec::new()));
            match (range, ranges.as_mut()) {
                (Some(range), Some(ranges)) => ranges.push(range),
                _ => *ranges = None,
            }
        }
        let mut total = 0u64;
        let mut canonical = Vec::new();
        let wanted = sets.into_iter().map(|((handle, revision), ranges)| {
            let ranges = ranges.map(merged);
            canonical.extend_from_slice(handle.as_bytes());
            canonical.extend_from_slice(&revision.to_be_bytes());
            // No range count is `u64::MAX`, so it can stand for the whole.
            let count = ranges.as_ref().map_or(u64::MAX, |r| r.len() as u64);
            canonical.extend_from_slice(&count.to_be_bytes());
            for range in ranges.iter().flatten() {
                total = total.saturating_add(range.end - range.start);
                canonical.extend_from_slice(&range.start.to_be_bytes());
                canonical.extend_from_slice(&range.end.to_be_bytes());
            }
            Wanted {
                handle: SourceHandle::new(&handle),
                revision,
                ranges,
            }
        });
        let wanted: Vec<Wanted> = wanted.collect();
        if total > self.limits.bytes {
            return Err(invalid());
        }
        let fingerprint = *Fingerprint::of(&[&canonical]).as_bytes();
        Ok((wanted, fingerprint))
    }

    /// The request with the wanted paragraphs back, after every source it takes
    /// them from was read. `Ok(None)` if it does not verify.
    async fn rebuild(
        &self,
        wanted: &[Wanted],
        step: &Step<'_>,
    ) -> Result<Option<(NativeEnvelope, Changes)>, Outcome> {
        let unknown = || Outcome::ClarificationRequired;
        let caller = step.caller;
        if *caller.project() != step.budget.0.spec.project || caller.run != step.budget.0.spec.run {
            return Err(unknown());
        }
        let text = |id: &BlockId| {
            let block = self.context.blocks().iter().find(|b| &b.id == id)?;
            Some(block.text.as_ref()?.content())
        };

        // What is asked for, by block. Nothing is authorized yet.
        let mut reads: BTreeMap<&BlockId, (SourceHandle, u32, Vec<ByteRange>)> = BTreeMap::new();
        let mut spans = Vec::new();
        for entry in wanted {
            let (block, _) = self.sources.get(&entry.handle).ok_or_else(unknown)?;
            let length = text(block).ok_or_else(unknown)?.len() as u64;
            let ranges = entry.ranges.clone();
            let ranges = ranges.unwrap_or_else(|| vec![ByteRange::new(0, length)]);
            for range in &ranges {
                spans.push((
                    block.clone(),
                    TextSpan {
                        start: usize::try_from(range.start).map_err(|_| unknown())?,
                        end: usize::try_from(range.end).map_err(|_| unknown())?,
                    },
                ));
            }
            // Two revisions of one source cannot both be current.
            let read = (entry.handle.clone(), entry.revision, ranges);
            if reads.insert(block, read).is_some() {
                return Err(unknown());
            }
        }

        let restored = restore(self.context, &self.sent, &spans).ok_or(Outcome::Unavailable)?;
        if restored.paragraphs.is_empty() {
            // Nothing asked for was left out.
            return Err(unknown());
        }
        let mut total = 0u64;
        for (block, span) in &restored.paragraphs {
            let range = ByteRange::new(span.start as u64, span.end as u64);
            total = total.saturating_add(range.end - range.start);
            match reads.get_mut(block) {
                Some((_, _, ranges)) => ranges.push(range),
                None => {
                    // A linked paragraph of another block.
                    let (handle, (_, revision)) = self
                        .sources
                        .iter()
                        .find(|(_, (id, _))| id == block)
                        .ok_or_else(unknown)?;
                    reads.insert(block, (handle.clone(), *revision, vec![range]));
                }
            }
        }
        if total > self.limits.bytes {
            return Err(Outcome::Exhausted);
        }

        let destination = step.transport.destination().id().as_str();
        let destination = Alias::new(destination).ok_or(Outcome::Unavailable)?;
        for (block, (handle, revision, ranges)) in reads {
            let read = Resolve {
                handle,
                revision,
                ranges: merged(ranges),
                destination: destination.clone(),
            };
            // A cancelled or late run stops waiting for its sources.
            let found = step.budget.wait(step.store.resolve(caller, &read)).await;
            let found = found.map_err(|_| stopped(step).unwrap_or(Outcome::Unavailable))?;
            let found = found.map_err(|_| unknown())?;
            // What the store holds must be what this request holds.
            let original = text(block).ok_or_else(unknown)?;
            let mut rest = found.bytes();
            for range in &read.ranges {
                let part = usize::try_from(range.start)
                    .ok()
                    .zip(usize::try_from(range.end).ok())
                    .and_then(|(start, end)| original.as_bytes().get(start..end))
                    .ok_or_else(unknown)?;
                rest = rest.strip_prefix(part).ok_or_else(unknown)?;
            }
        }

        let changes = restored.changes;
        let verified = verify(
            self.context,
            &changes.edits,
            &changes.source_map,
            step.counting,
        );
        // A rejected edit would bring back text nobody asked for. With no edit
        // left, everything left out was asked for and the original goes.
        if !verified.restored.is_empty() {
            return Ok(None);
        }
        let protocol = self.context.protocol();
        let body = verified.final_envelope.body().to_vec();
        Ok(NativeEnvelope::parse(protocol, body)
            .ok()
            .map(|native| (native, changes)))
    }
}

/// Whether another call may still replace the answer: the run is not cancelled
/// or committed, every cost so far is known, and no tool call is open or
/// unaccounted for.
pub(crate) fn may_replace(budget: &RunBudget, report: &ActionReport) -> bool {
    let open = report.actions.iter().any(|action| {
        matches!(
            action.state,
            ActionState::Requested | ActionState::Unresolved
        )
    });
    !budget.is_cancelled()
        && !budget.is_committed()
        && budget.is_settled()
        && !open
        && report.unindexed == 0
        && report.unmatched_results == 0
}

/// Why no second call may start now, or `None`.
fn stopped(step: &Step<'_>) -> Option<Outcome> {
    let budget = step.budget;
    if !may_replace(budget, step.actions) {
        Some(Outcome::Unavailable)
    } else if budget.recoveries_left() == 0
        || budget.extras_left() == 0
        || budget.remaining().is_zero()
    {
        Some(Outcome::Exhausted)
    } else {
        None
    }
}

/// In order, with overlapping and adjacent ranges joined.
fn merged(mut ranges: Vec<ByteRange>) -> Vec<ByteRange> {
    ranges.sort_by_key(|range| (range.start, range.end));
    let mut joined: Vec<ByteRange> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match joined.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => joined.push(range),
        }
    }
    joined
}
