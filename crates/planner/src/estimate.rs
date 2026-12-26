//! One [`Estimate`] for each strategy the caller has authorized.
//!
//! Token counts are local. Unless the same bytes were counted before, they are
//! a ratio of bytes to tokens: from samples of that model and tokenizer, or a
//! deliberately wide default. None of it is a tokenizer and none of it bounds a
//! bill: bounds come only from the [`Limits`] the provider adapter enforces.

use std::{collections::BTreeMap, collections::BTreeSet, fmt};

use serde::Serialize;
use sha2::{Digest, Sha256};
use zipthink_accounting::{Counters, Limits, Measurement, Query, RateSheet};
use zipthink_core::{Measure, policy::Strategy, policy::Usd};

use crate::cache::{self, CacheState, Original, PrefixMatch};

/// Parts per million.
const ONE: u64 = 1_000_000;
/// Without samples: from one token in eight bytes to one token a byte.
const UNCALIBRATED: Range = Range {
    low: ONE / 8,
    high: ONE,
};

/// Request bytes. Its `Debug` shows the length only.
#[derive(Clone, Copy)]
pub struct Body<'a>(pub &'a [u8]);

impl fmt::Debug for Body<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Body({} bytes)", self.0.len())
    }
}

/// An inclusive range of an estimate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Range {
    pub low: u64,
    pub high: u64,
}

impl Range {
    pub fn new(a: u64, b: u64) -> Self {
        Self {
            low: a.min(b),
            high: a.max(b),
        }
    }

    pub fn exact(n: u64) -> Self {
        Self::new(n, n)
    }
}

/// A chance from never to certain, in parts per million.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Probability(u32);

impl Probability {
    pub const CERTAIN: Self = Self(ONE as u32);

    /// `None` above one million.
    pub fn ppm(value: u32) -> Option<Self> {
        (u64::from(value) <= ONE).then_some(Self(value))
    }
}

/// Where one call would go. `model` is a pinned snapshot.
#[derive(Debug, Clone, Copy)]
pub struct Target<'a> {
    /// The configured connection's alias, as policies name it.
    pub connection: &'a str,
    /// The connection's name in the rate sheet, such as `anthropic-api`. Only
    /// prices are looked up by it.
    pub billing: &'a str,
    pub model: &'a str,
    /// The revision of the model's tokenizer.
    pub tokenizer: &'a str,
    pub tier: &'a str,
    /// Every location the call may run in. The dearest is used.
    pub locations: &'a [&'a str],
}

/// Tokens for each million bytes, for one model and tokenizer revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Calibration {
    model: String,
    tokenizer: String,
    ratio: Range,
}

impl Calibration {
    /// From `(bytes, total input tokens)` pairs of earlier calls. `None`
    /// without a usable pair.
    pub fn from_samples(model: &str, tokenizer: &str, samples: &[(u64, u64)]) -> Option<Self> {
        let ratios = samples.iter().filter(|&&(bytes, _)| bytes > 0);
        let ratios = ratios.filter_map(|&(bytes, tokens)| {
            let scaled = u128::from(tokens) * u128::from(ONE);
            let low = u64::try_from(scaled / u128::from(bytes)).ok()?;
            let high = u64::try_from(scaled.div_ceil(u128::from(bytes))).ok()?;
            Some(Range { low, high })
        });
        let ratio = ratios.reduce(|a, b| Range {
            low: a.low.min(b.low),
            high: a.high.max(b.high),
        })?;
        Some(Self {
            model: model.into(),
            tokenizer: tokenizer.into(),
            ratio,
        })
    }
}

/// Identifies counted bytes without holding them.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CountKey {
    digest: [u8; 32],
    model: String,
    tokenizer: String,
}

impl CountKey {
    pub fn new(bytes: &[u8], model: &str, tokenizer: &str) -> Self {
        Self {
            digest: Sha256::digest(bytes).into(),
            model: model.into(),
            tokenizer: tokenizer.into(),
        }
    }
}

/// Total input tokens already known for exact bytes, such as from an earlier
/// provider report. Other bytes, another model or another tokenizer revision
/// miss.
#[derive(Debug, Clone, Default)]
pub struct CountCache(BTreeMap<CountKey, u64>);

impl CountCache {
    pub fn record(&mut self, key: CountKey, tokens: u64) {
        self.0.insert(key, tokens);
    }

    pub fn get(&self, key: &CountKey) -> Option<u64> {
        self.0.get(key).copied()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenMethod {
    RecordedCount,
    CalibratedBytes,
    UncalibratedBytes,
}

/// A local input count of one complete proposed request. Not a provider report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TokenCount {
    pub bytes: u64,
    pub tokens: Range,
    pub method: TokenMethod,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StageRole {
    Compressor,
    Main,
    Renderer,
    Recovery,
    Repair,
    Retry,
    Fallback,
}

/// What the workload has shown about one stage. `None` was not observed.
#[derive(Debug, Clone, Copy, Default)]
pub struct History {
    /// How often the stage runs.
    pub probability: Option<Probability>,
    pub output_tokens: Option<Range>,
    pub queue_ms: Option<Range>,
    pub call_ms: Option<Range>,
}

/// One call that may run. Stages run one after another.
#[derive(Debug, Clone, Copy)]
pub struct Stage<'a> {
    pub role: StageRole,
    /// The complete serialized request: instructions, schema, labels and all.
    pub body: Body<'a>,
    pub target: Target<'a>,
    /// Whether this request carries the original's cache marker.
    pub cached: bool,
    pub history: History,
    /// What the adapter enforces for this call. `None` is unbounded.
    pub limits: Option<Limits<'a>>,
}

/// One authorized strategy with every call it may make.
#[derive(Debug, Clone)]
pub struct Candidate<'a> {
    /// A stable name of this concrete route.
    pub id: &'a str,
    pub strategy: Strategy,
    /// Bytes of the original that the strategy may transform.
    pub eligible_bytes: u64,
    pub stages: Vec<Stage<'a>>,
}

#[derive(Debug, Clone, Copy)]
pub struct EstimateInput<'a> {
    /// The rate snapshot.
    pub prices: &'a RateSheet,
    /// The time whose rates apply.
    pub at_ms: u64,
    pub original: Original<'a>,
    pub calibrations: &'a [Calibration],
    pub counts: &'a CountCache,
}

/// A predicted cost in USD. It is not a bound and approves no spending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ExpectedCost {
    pub low: Usd,
    pub high: Usd,
}

/// The most a strategy can cost if every stage runs. Only this crate makes one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Exposure {
    amount: Option<Usd>,
}

impl Exposure {
    /// `None` is unknown, never zero.
    pub fn amount(&self) -> Option<Usd> {
        self.amount
    }

    /// Whether the worst case fits under `cap`. Unknown fits no cap. This is a
    /// preview: the ledger still reserves before every dispatch.
    pub fn approves(&self, cap: Usd) -> bool {
        self.amount.is_some_and(|amount| amount <= cap)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    NoStages,
    NoTokenHistory,
    /// Samples exist for another tokenizer revision of the model.
    StaleCalibration,
    ProbabilityUnknown,
    OutputHistoryMissing,
    LatencyHistoryMissing,
    CacheStateUnknown,
    PrefixChanged,
    /// The same prefix, sent to another model, connection or tokenizer.
    RouteChanged,
    LargerThanOriginal,
    PriceMissing,
    Unbounded,
    ToolCostUnobserved,
    Overflow,
}

impl Reason {
    /// Whether the cost estimate is weaker for it.
    fn weakens(self) -> bool {
        !matches!(
            self,
            Self::LatencyHistoryMissing
                | Self::PrefixChanged
                | Self::RouteChanged
                | Self::LargerThanOriginal
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// Something that decides the cost was not observed.
    Low,
    /// Every cost input came from history. Still an estimate.
    Calibrated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StageEstimate {
    pub role: StageRole,
    /// The configured connection's alias.
    pub connection: String,
    pub model: String,
    pub tokenizer: String,
    pub probability: Option<Probability>,
    pub input: TokenCount,
    pub output_tokens: Option<Range>,
    /// `None` when the stage does not cache.
    pub prefix: Option<PrefixMatch>,
    /// Cost if it runs and the original prefix is not cached.
    pub cold: Option<ExpectedCost>,
    /// Cost if it runs and the original prefix is cached.
    pub warm: Option<ExpectedCost>,
    /// The enforceable bound of this call.
    pub bound: Option<Usd>,
    pub queue_ms: Option<Range>,
    pub call_ms: Option<Range>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Estimate {
    pub id: String,
    #[serde(serialize_with = "strategy_name")]
    pub strategy: Strategy,
    pub eligible_bytes: u64,
    pub rate_version: String,
    pub predicted_cache: CacheState,
    /// Under the predicted cache state; unknown spans cold and warm.
    pub expected: Option<ExpectedCost>,
    pub cold: Option<ExpectedCost>,
    pub warm: Option<ExpectedCost>,
    pub exposure: Exposure,
    /// Queue and call time of every stage in sequence.
    pub latency_ms: Option<Range>,
    /// Main input tokens saved against the original. Zero unless the main
    /// request is smaller on the same tokenizer. Helper calls are not
    /// subtracted: compare costs for a benefit.
    pub saved_input_tokens: u64,
    pub confidence: Confidence,
    pub reasons: BTreeSet<Reason>,
    pub stages: Vec<StageEstimate>,
}

pub(crate) fn strategy_name<S: serde::Serializer>(
    strategy: &Strategy,
    to: S,
) -> Result<S::Ok, S::Error> {
    to.serialize_str(strategy.as_str())
}

/// One estimate for each candidate, in the order given.
pub fn estimate(input: &EstimateInput, candidates: &[Candidate]) -> Vec<Estimate> {
    candidates.iter().map(|c| one(input, c)).collect()
}

fn ratio_of(
    input: &EstimateInput,
    target: &Target,
    reasons: &mut BTreeSet<Reason>,
) -> (Range, TokenMethod) {
    let of_model = |c: &&Calibration| c.model == target.model;
    let mut samples = input.calibrations.iter().filter(of_model);
    if let Some(found) = samples.clone().find(|c| c.tokenizer == target.tokenizer) {
        return (found.ratio, TokenMethod::CalibratedBytes);
    }
    if samples.next().is_some() {
        reasons.insert(Reason::StaleCalibration);
    }
    (UNCALIBRATED, TokenMethod::UncalibratedBytes)
}

/// `bytes` at `ratio`, the low end down and the high end up.
fn scale(bytes: usize, ratio: Range) -> Range {
    let at = |per: u64| u128::from(bytes as u64) * u128::from(per);
    let fit = |n: u128| u64::try_from(n).unwrap_or(u64::MAX);
    Range {
        low: fit(at(ratio.low) / u128::from(ONE)),
        high: fit(at(ratio.high).div_ceil(u128::from(ONE))),
    }
}

fn count(input: &EstimateInput, stage: &Stage, reasons: &mut BTreeSet<Reason>) -> TokenCount {
    let body = stage.body.0;
    let key = CountKey::new(body, stage.target.model, stage.target.tokenizer);
    let (tokens, method) = match input.counts.get(&key) {
        Some(n) => (Range::exact(n), TokenMethod::RecordedCount),
        None => {
            let (ratio, method) = ratio_of(input, &stage.target, reasons);
            if method == TokenMethod::UncalibratedBytes {
                reasons.insert(Reason::NoTokenHistory);
            }
            (scale(body.len(), ratio), method)
        }
    };
    TokenCount {
        bytes: body.len() as u64,
        tokens,
        method,
    }
}

/// The price of predicted counters at the dearest location, if every location
/// has a price.
fn price(input: &EstimateInput, target: &Target, forms: [Counters; 2]) -> Option<Usd> {
    let mut dearest = None;
    for location in target.locations {
        let query = query(target, location);
        let amount = forms.iter().find_map(|&counters| {
            let measured = Measurement::estimate(counters);
            match input.prices.price(&query, &measured, input.at_ms).total {
                Measure::Estimated(amount) => Some(amount),
                _ => None,
            }
        })?;
        dearest = dearest.max(Some(amount));
    }
    dearest
}

fn query<'a>(target: &Target<'a>, location: &'a str) -> Query<'a> {
    Query {
        connection: target.billing,
        model: target.model,
        currency: "USD",
        tier: target.tier,
        location,
    }
}

fn bound(input: &EstimateInput, stage: &Stage) -> Option<Usd> {
    let limits = stage.limits?;
    let mut dearest = None;
    for location in stage.target.locations {
        let query = query(&stage.target, location);
        let reserved = input.prices.upper_bound(&query, &limits, input.at_ms);
        dearest = dearest.max(Some(reserved.ok()?.amount));
    }
    dearest
}

fn span(a: Option<ExpectedCost>, b: Option<ExpectedCost>) -> Option<ExpectedCost> {
    let (a, b) = (a?, b?);
    Some(ExpectedCost {
        low: a.low.min(b.low),
        high: a.high.max(b.high),
    })
}

/// The cost of one call that runs, with the prefix cached or not.
fn call_cost(
    input: &EstimateInput,
    stage: &Stage,
    tokens: [Range; 2],
    output: Range,
    read: bool,
) -> Option<ExpectedCost> {
    let [total, prefix] = tokens;
    let end = |total: u64, prefix: u64, output: u64| {
        let prefix = prefix.min(total);
        let base = Counters {
            input: Some(total - prefix),
            output: Some(output),
            ..Counters::default()
        };
        if prefix == 0 {
            price(input, &stage.target, [base, base])
        } else if read {
            let hit = Counters {
                cache_read: Some(prefix),
                ..base
            };
            price(input, &stage.target, [hit, hit])
        } else {
            let ttl = input.original.write;
            let mut dearest = None;
            for forms in cache::writes(base, prefix, ttl) {
                dearest = dearest.max(Some(price(input, &stage.target, forms)?));
            }
            dearest
        }
    };
    // A range of totals moves with its prefix. A recorded total does not, so
    // either end of the prefix may then be the dearer one.
    let recorded = total.low == total.high;
    let (mut low, mut high) = (
        end(total.low, prefix.low, output.low)?,
        end(total.high, prefix.high, output.high)?,
    );
    if recorded {
        low = low.min(end(total.low, prefix.high, output.low)?);
        high = high.max(end(total.high, prefix.low, output.high)?);
    }
    Some(ExpectedCost { low, high })
}

fn stage_estimate(
    input: &EstimateInput,
    stage: &Stage,
    reasons: &mut BTreeSet<Reason>,
) -> StageEstimate {
    let counted = count(input, stage, reasons);
    let history = stage.history;
    if history.probability.is_none() {
        reasons.insert(Reason::ProbabilityUnknown);
    }
    if history.queue_ms.is_none() || history.call_ms.is_none() {
        reasons.insert(Reason::LatencyHistoryMissing);
    }
    let ceiling = stage.limits.map(|limits| limits.max_output_tokens);
    let output = match history.output_tokens {
        Some(seen) => Some(Range::new(
            seen.low.min(ceiling.unwrap_or(u64::MAX)),
            seen.high.min(ceiling.unwrap_or(u64::MAX)),
        )),
        None => {
            reasons.insert(Reason::OutputHistoryMissing);
            ceiling.map(|top| Range::new(0, top))
        }
    };

    let original = &input.original;
    let prefix = (stage.cached && original.stable_prefix > 0)
        .then(|| cache::compare(original, stage.body.0, &stage.target));
    let prefix_tokens = prefix.map_or(Range::exact(0), |found| {
        let (ratio, method) = ratio_of(input, &stage.target, reasons);
        if method == TokenMethod::UncalibratedBytes {
            reasons.insert(Reason::NoTokenHistory);
        }
        scale(found.cacheable.min(stage.body.0.len()), ratio)
    });
    if let Some(found) = prefix {
        if found.common < found.cacheable {
            reasons.insert(Reason::PrefixChanged);
        } else if !found.reusable {
            reasons.insert(Reason::RouteChanged);
        } else if original.state == CacheState::Unknown {
            reasons.insert(Reason::CacheStateUnknown);
        }
    }

    let tooled = stage.limits.is_some_and(|limits| !limits.tools.is_empty());
    if tooled {
        reasons.insert(Reason::ToolCostUnobserved);
    }
    let cost = |read| {
        let tokens = [counted.tokens, prefix_tokens];
        output
            .filter(|_| !tooled)
            .and_then(|output| call_cost(input, stage, tokens, output, read))
    };
    let cold = cost(false);
    let warm = match prefix {
        Some(found) if found.reusable => cost(true),
        _ => cold,
    };
    if !tooled && output.is_some() && (cold.is_none() || warm.is_none()) {
        reasons.insert(Reason::PriceMissing);
    }

    let bound = bound(input, stage);
    if bound.is_none() {
        reasons.insert(Reason::Unbounded);
    }
    StageEstimate {
        role: stage.role,
        connection: stage.target.connection.into(),
        model: stage.target.model.into(),
        tokenizer: stage.target.tokenizer.into(),
        probability: history.probability,
        input: counted,
        output_tokens: output,
        prefix,
        cold,
        warm,
        bound,
        queue_ms: history.queue_ms,
        call_ms: history.call_ms,
    }
}

/// Probability times conditional cost, summed and rounded up once. An unknown
/// probability spans never to certain.
fn weigh(
    stages: &[StageEstimate],
    cost: impl Fn(&StageEstimate) -> Option<ExpectedCost>,
) -> Option<ExpectedCost> {
    let (mut low, mut high) = (0u128, 0u128);
    for stage in stages {
        let cost = cost(stage)?;
        let [least, most] = match stage.probability {
            Some(p) => [p.0, p.0],
            None => [0, Probability::CERTAIN.0],
        };
        low = low.checked_add(u128::from(cost.low.nanos()) * u128::from(least))?;
        high = high.checked_add(u128::from(cost.high.nanos()) * u128::from(most))?;
    }
    let usd = |sum: u128| Usd::from_nanos(u64::try_from(sum.div_ceil(u128::from(ONE))).ok()?);
    Some(ExpectedCost {
        low: usd(low)?,
        high: usd(high)?,
    })
}

/// A conditional stage is in the high end only, unless it is certain.
fn latency(stages: &[StageEstimate]) -> Option<Range> {
    stages.iter().try_fold(Range::exact(0), |sum, stage| {
        let (queue, call) = (stage.queue_ms?, stage.call_ms?);
        let certain = stage.probability == Some(Probability::CERTAIN);
        let never = stage.probability == Some(Probability(0));
        let low = queue.low.checked_add(call.low)?;
        let high = queue.high.checked_add(call.high)?;
        Some(Range {
            low: sum.low.checked_add(if certain { low } else { 0 })?,
            high: sum.high.checked_add(if never { 0 } else { high })?,
        })
    })
}

fn saved(input: &EstimateInput, stages: &[Stage], reasons: &mut BTreeSet<Reason>) -> u64 {
    let Some(main) = stages.iter().find(|s| s.role == StageRole::Main) else {
        return 0;
    };
    let original = &input.original;
    let Some(removed) = original.body.0.len().checked_sub(main.body.0.len()) else {
        reasons.insert(Reason::LargerThanOriginal);
        return 0;
    };
    let target = main.target;
    if removed == 0
        || target.model != original.target.model
        || target.tokenizer != original.target.tokenizer
    {
        return 0;
    }
    let recorded = |body: &[u8]| {
        let key = CountKey::new(body, target.model, target.tokenizer);
        input.counts.get(&key)
    };
    match (recorded(original.body.0), recorded(main.body.0)) {
        (Some(before), Some(after)) => before.saturating_sub(after),
        _ => scale(removed, ratio_of(input, &target, reasons).0).low,
    }
}

fn one(input: &EstimateInput, candidate: &Candidate) -> Estimate {
    let mut reasons = BTreeSet::new();
    if candidate.stages.is_empty() {
        reasons.insert(Reason::NoStages);
    }
    let stages: Vec<StageEstimate> = candidate
        .stages
        .iter()
        .map(|stage| stage_estimate(input, stage, &mut reasons))
        .collect();
    let some = !stages.is_empty();
    let cold = some.then(|| weigh(&stages, |s| s.cold)).flatten();
    let warm = some.then(|| weigh(&stages, |s| s.warm)).flatten();
    let expected = match input.original.state {
        CacheState::Cold => cold,
        CacheState::Warm => warm,
        CacheState::Unknown => span(cold, warm),
    };
    let amount = stages
        .iter()
        .try_fold(0u64, |sum, stage| sum.checked_add(stage.bound?.nanos()));
    let exposure = Exposure {
        amount: amount.filter(|_| some).and_then(Usd::from_nanos),
    };
    let latency_ms = some.then(|| latency(&stages)).flatten();
    let saved_input_tokens = saved(input, &candidate.stages, &mut reasons);
    // Every input was there but a sum did not fit.
    let lost = |present: bool, result: bool| present && !result;
    if lost(
        some && stages.iter().all(|s| s.bound.is_some()),
        exposure.amount.is_some(),
    ) || lost(
        some && stages.iter().all(|s| s.cold.is_some()),
        cold.is_some(),
    ) || lost(
        some && stages.iter().all(|s| s.warm.is_some()),
        warm.is_some(),
    ) || lost(
        some && stages.iter().all(|s| s.queue_ms.and(s.call_ms).is_some()),
        latency_ms.is_some(),
    ) {
        reasons.insert(Reason::Overflow);
    }
    let confidence = if reasons.iter().any(|r| r.weakens()) {
        Confidence::Low
    } else {
        Confidence::Calibrated
    };
    Estimate {
        id: candidate.id.into(),
        strategy: candidate.strategy,
        eligible_bytes: candidate.eligible_bytes,
        rate_version: input.prices.version().into(),
        predicted_cache: input.original.state,
        expected,
        cold,
        warm,
        exposure,
        latency_ms,
        saved_input_tokens,
        confidence,
        reasons,
        stages,
    }
}
