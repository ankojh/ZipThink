//! Task economics, latency and uncertainty of one comparison job.
//!
//! [`report`] is pure: it takes frozen plain inputs and returns a [`ReportV1`].
//! It reads no database, clock or network, so the same inputs always give the
//! same report. Money is whole nanodollars and every ratio is an exact
//! fraction: totals are summed first and divided once. Nothing here is a float.
//! Unknown is never zero, and a ratio without a value says why.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use zipthink_accounting::AccountBasis;
use zipthink_core::{Fingerprint, policy::Usd};

use crate::{
    cases::TaskProfile,
    jobs::{CellState, JobMode, JobState, Stratum},
    variants::{BASELINE, CacheSeen, Group, Verdict},
};

pub const REPORT_VERSION: &str = "1";
/// Paired resampling of whole task families, drawn with SHA-256.
pub const BOOTSTRAP_METHOD: &str = "zipthink.paired_family_bootstrap.1";
pub const BOOTSTRAP_SEED: u64 = 20_261_224;
pub const BOOTSTRAP_DRAWS: u32 = 2_000;
/// The two-sided level of the percentile interval.
pub const CONFIDENCE_PERCENT: u32 = 95;
/// Fewer independent families than this give no interval.
pub const MIN_FAMILIES: usize = 10;
/// The proposed gates of `tickets/RELEASES.md`.
const MIN_SUCCESS_CHANGE_POINTS: i64 = -2;
const MIN_SAVINGS_PERCENT: i64 = 20;
/// The largest p95 end-to-end ratio to direct, in tenths.
const MAX_P95_RATIO_TENTHS: i64 = 12;
/// Resampled values are kept to this fraction of their unit, rounded down.
const SCALE: i128 = 1_000_000;

/// What is known of one attempt's charge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Amount {
    /// `confirmed`: from a provider's receipt, not computed from usage.
    Settled { paid: Usd, confirmed: bool },
    /// Never sent, so nothing is owed.
    Released,
    /// Not settled. It cost at most `bound`.
    Held { bound: Usd },
    /// No record, another currency or conflicting records.
    Unknown,
}

/// The billed tokens of one attempt. Reasoning is part of `output` and is not
/// recorded apart.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Tokens {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

/// One attempt of a trial, helpers and fallbacks included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Settlement {
    pub attempt: String,
    pub ordinal: u32,
    pub amount: Amount,
    /// Priced by a made-up sheet, so it measures nothing.
    pub synthetic: bool,
    pub tokens: Option<Tokens>,
}

/// One cell of the job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrialInput {
    pub ordinal: u32,
    pub case_id: String,
    pub family_id: String,
    pub workload: TaskProfile,
    pub policy: String,
    pub comparison: Group,
    /// The requested model.
    pub model: String,
    pub repeat: u32,
    /// The stratum the cell was meant to run under.
    pub cache_stratum: Stratum,
    pub state: CellState,
    pub billing_basis: AccountBasis,
    /// From [`crate::variants::pairings`]. `None` for the baseline.
    pub verdict: Option<Verdict>,
    /// The pair's observed cache state.
    pub observed_cache: CacheSeen,
}

/// The final-output score of one trial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Outcome {
    pub ordinal: u32,
    pub success: Option<bool>,
    pub critical_failure: bool,
}

/// What was observed of one trial's response time, from its arrival.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Times {
    pub ordinal: u32,
    pub first_useful_ms: Option<u64>,
    pub end_to_end_ms: Option<u64>,
}

/// Everything a report is computed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportInput {
    pub job_id: String,
    pub job_state: JobState,
    pub mode: JobMode,
    pub suite_digest: String,
    pub seed: u64,
    pub repeats: u32,
    pub price_revision: Option<String>,
    pub trials: Vec<TrialInput>,
    pub outcomes: Vec<Outcome>,
    pub settlements: Vec<Settlement>,
    pub times: Vec<Times>,
    /// The judge's calls. Not part of any arm.
    pub job_overhead: Spend,
}

/// Money of a set of attempts, in nanodollars.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Spend {
    /// `confirmed` plus `estimated`.
    pub known: Usd,
    pub confirmed: Usd,
    pub estimated: Usd,
    /// The most that the unknown charges with a reservation can add.
    pub unresolved_bound: Usd,
    /// Attempts whose cost is not known. Above zero, `known` is a lower bound.
    pub unknown_charges: u64,
}

impl Spend {
    fn add(&mut self, other: Spend) {
        let mut lost = false;
        let mut sum = |a: Usd, b: Usd| {
            let total = a.nanos().checked_add(b.nanos()).and_then(Usd::from_nanos);
            lost |= total.is_none();
            total.unwrap_or(a)
        };
        *self = Spend {
            known: sum(self.known, other.known),
            confirmed: sum(self.confirmed, other.confirmed),
            estimated: sum(self.estimated, other.estimated),
            unresolved_bound: sum(self.unresolved_bound, other.unresolved_bound),
            unknown_charges: self.unknown_charges + other.unknown_charges,
        };
        // A total too large to hold is unknown too.
        self.unknown_charges += u64::from(lost);
    }

    fn of(amount: Amount) -> Self {
        let mut spend = Spend::default();
        match amount {
            Amount::Settled { paid, confirmed } => {
                spend.known = paid;
                if confirmed {
                    spend.confirmed = paid;
                } else {
                    spend.estimated = paid;
                }
            }
            Amount::Released => {}
            Amount::Held { bound } => {
                spend.unresolved_bound = bound;
                spend.unknown_charges = 1;
            }
            Amount::Unknown => spend.unknown_charges = 1,
        }
        spend
    }
}

/// A fraction in lowest terms, and the same rounded half away from zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Exact {
    pub numerator: i64,
    pub denominator: u64,
    pub decimal: String,
}

/// A ratio, or the reason it has none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Quotient {
    pub value: Option<Exact>,
    pub reason: Option<&'static str>,
}

impl Quotient {
    fn none(reason: &'static str) -> Self {
        Self {
            value: None,
            reason: Some(reason),
        }
    }

    /// `numerator / denominator` with `places` decimals. The denominator is
    /// positive.
    fn of(numerator: i128, denominator: i128, places: u32) -> Self {
        let (mut a, mut b) = (numerator.unsigned_abs(), denominator.unsigned_abs());
        while b != 0 {
            (a, b) = (b, a % b);
        }
        let by = i128::try_from(a.max(1)).unwrap_or(1);
        let (n, d) = (numerator / by, denominator / by);
        let parts = (i64::try_from(n), u64::try_from(d));
        let unit = 10i128.pow(places);
        let rounded = n
            .checked_mul(unit * 2)
            .and_then(|x| x.checked_add(d * n.signum()))
            .map(|x| x / (d * 2));
        match (parts, rounded) {
            ((Ok(numerator), Ok(denominator)), Some(rounded)) => Self {
                value: Some(Exact {
                    numerator,
                    denominator,
                    decimal: decimal(rounded, places),
                }),
                reason: None,
            },
            _ => Self::none("too_large"),
        }
    }
}

/// `value` in units of `10^-places`, as decimal text.
fn decimal(value: i128, places: u32) -> String {
    let unit = 10u128.pow(places);
    let (sign, value) = (if value < 0 { "-" } else { "" }, value.unsigned_abs());
    if places == 0 {
        return format!("{sign}{value}");
    }
    let (whole, part) = (value / unit, value % unit);
    format!("{sign}{whole}.{part:0width$}", width = places as usize)
}

/// Median and nearest-rank p95 of the known times.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Latency {
    pub known: u64,
    /// Not observed. Never counted as zero.
    pub unknown: u64,
    pub median_ms: Option<Exact>,
    pub p95_ms: Option<u64>,
}

impl Latency {
    fn of(times: impl Iterator<Item = Option<u64>>) -> Self {
        let (mut known, mut unknown) = (Vec::new(), 0);
        for time in times {
            match time {
                Some(ms) => known.push(ms),
                None => unknown += 1,
            }
        }
        known.sort_unstable();
        let count = known.len();
        let median = (count > 0).then(|| {
            let (low, high) = (known[(count - 1) / 2], known[count / 2]);
            Quotient::of(i128::from(low) + i128::from(high), 2, 1).value
        });
        Self {
            known: count as u64,
            unknown,
            median_ms: median.flatten(),
            p95_ms: (count > 0).then(|| known[rank(count, 950) - 1]),
        }
    }
}

/// The nearest rank, from 1, of a quantile given in thousandths.
fn rank(count: usize, permille: usize) -> usize {
    (count * permille).div_ceil(1000).max(1)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TokenTotals {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// All billed output, reasoning included.
    pub output: u64,
    /// Attempts that reported no usage, so the counts are lower bounds.
    pub attempts_without_usage: u64,
}

/// One arm over a set of task trials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArmTotals {
    pub policy: String,
    pub comparison: Group,
    pub billing_basis: AccountBasis,
    /// Task trials, the denominator of the success rate.
    pub tasks: u64,
    pub successes: u64,
    pub failures: u64,
    pub missing_outcomes: u64,
    pub critical_failures: u64,
    /// `None` on a subscription or local connection, which has no price.
    pub spend: Option<Spend>,
    /// Dollars of all attempts over successful task trials.
    pub cost_per_success_usd: Quotient,
    pub tokens: TokenTotals,
    pub first_useful: Latency,
    pub end_to_end: Latency,
}

/// A percentile interval over resampled families.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Interval {
    pub lower: Option<String>,
    pub upper: Option<String>,
    pub valid_draws: u32,
    /// Draws where the ratio was undefined.
    pub invalid_draws: u32,
    /// Why there is no interval.
    pub reason: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Uncertainty {
    pub savings_percent: Interval,
    pub success_change_points: Interval,
    pub p95_end_to_end_ratio: Interval,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Exclusion {
    pub reason: &'static str,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Promotion {
    pub eligible: bool,
    pub reasons: Vec<&'static str>,
}

/// One policy against `direct`, for one workload, model pair and cache stratum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportGroup {
    pub workload: TaskProfile,
    pub comparison: Group,
    pub policy: String,
    pub baseline_model: Option<String>,
    pub model: String,
    /// Observed. `unknown` without cache evidence from both sides.
    pub cache_stratum: CacheSeen,
    pub matched_pairs: u64,
    pub unmatched_pairs: u64,
    pub independent_families: u64,
    pub exclusions: Vec<Exclusion>,
    /// The baseline trials of these pairs.
    pub direct: Option<ArmTotals>,
    pub candidate: ArmTotals,
    pub savings_percent: Quotient,
    pub success_change_points: Quotient,
    pub p95_end_to_end_ratio: Quotient,
    pub uncertainty: Uncertainty,
    pub promotion: Promotion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrialRow {
    pub ordinal: u32,
    pub case_id: String,
    pub family_id: String,
    pub workload: TaskProfile,
    pub policy: String,
    pub repeat: u32,
    pub cache_stratum: Stratum,
    pub observed_cache: CacheSeen,
    pub state: CellState,
    pub verdict: Option<Verdict>,
    pub billing_basis: AccountBasis,
    pub spend: Option<Spend>,
    pub success: Option<bool>,
    pub first_useful_ms: Option<u64>,
    pub end_to_end_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Completeness {
    /// Every cell ran to an end, with a known charge and outcome.
    pub complete: bool,
    pub cells: u64,
    pub completed: u64,
    pub failed: u64,
    pub unresolved: u64,
    pub cancelled: u64,
    pub pending: u64,
    pub unknown_charges: u64,
    pub missing_outcomes: u64,
    pub unknown_first_useful: u64,
    pub unknown_end_to_end: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Method {
    pub bootstrap: &'static str,
    pub seed: u64,
    pub draws: u32,
    pub confidence_percent: u32,
    pub min_families: u64,
}

/// SHA-256 of each frozen input, after duplicates are removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InputDigests {
    pub trials: String,
    pub outcomes: String,
    pub settlements: String,
    pub times: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    Offline,
    Mock,
    Metered,
}

/// The CLI's JSON and the HTTP body are this object. It holds no generation
/// time and no content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportV1 {
    pub version: &'static str,
    /// The job's ID.
    pub report_id: String,
    pub job_state: JobState,
    pub mode: JobMode,
    pub evidence: Evidence,
    pub label: &'static str,
    pub currency: &'static str,
    pub suite_digest: String,
    pub seed: u64,
    pub repeats: u32,
    pub price_revision: Option<String>,
    pub method: Method,
    pub inputs: InputDigests,
    pub completeness: Completeness,
    /// The attempts of every arm.
    pub policy_spend: Spend,
    /// Evaluation only: the judge.
    pub job_overhead: Spend,
    /// `policy_spend` plus `job_overhead`.
    pub job_bill: Spend,
    /// Every metered trial of each arm, matched or not.
    pub arms: Vec<ArmTotals>,
    /// Arms on a subscription. No price is given to them.
    pub subscription: Vec<ArmTotals>,
    /// Arms on a local model. No price is given to them.
    pub local: Vec<ArmTotals>,
    pub groups: Vec<ReportGroup>,
    pub trials: Vec<TrialRow>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub transfers: Vec<crate::variants::handoff::Summary>,
}

fn digest<T: Serialize>(items: &[T]) -> String {
    let bytes = serde_json::to_vec(items).expect("plain data serializes");
    let digest = Fingerprint::of(&[b"zipthink.report.input.1", &bytes]);
    digest
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// One entry per key, in key order. Entries that differ under one key become
/// what `conflict` makes of them.
fn dedup<K: Ord, T: Clone + PartialEq>(
    items: &[T],
    key: impl Fn(&T) -> K,
    conflict: impl Fn(&T, &T) -> T,
) -> BTreeMap<K, T> {
    let mut by_key: BTreeMap<K, T> = BTreeMap::new();
    for item in items {
        by_key
            .entry(key(item))
            .and_modify(|kept| {
                if kept != item {
                    *kept = conflict(kept, item);
                }
            })
            .or_insert_with(|| item.clone());
    }
    by_key
}

/// A trial with all that was recorded about it.
struct Row {
    input: TrialInput,
    spend: Spend,
    tokens: TokenTotals,
    success: Option<bool>,
    critical: bool,
    first_useful: Option<u64>,
    end_to_end: Option<u64>,
}

fn totals(rows: &[&Row], offline: bool) -> ArmTotals {
    let first = &rows[0].input;
    let mut spend = Spend::default();
    let mut tokens = TokenTotals::default();
    let (mut successes, mut failures, mut missing, mut critical) = (0u64, 0, 0, 0);
    for row in rows {
        spend.add(row.spend);
        tokens.input = tokens.input.saturating_add(row.tokens.input);
        tokens.cache_read = tokens.cache_read.saturating_add(row.tokens.cache_read);
        tokens.cache_write = tokens.cache_write.saturating_add(row.tokens.cache_write);
        tokens.output = tokens.output.saturating_add(row.tokens.output);
        tokens.attempts_without_usage += row.tokens.attempts_without_usage;
        match row.success {
            Some(true) => successes += 1,
            Some(false) => failures += 1,
            None => missing += 1,
        }
        critical += u64::from(row.critical);
    }
    let metered = first.billing_basis == AccountBasis::Metered;
    let cost_per_success_usd = if offline {
        Quotient::none("measures_no_savings")
    } else if !metered {
        Quotient::none("not_metered")
    } else if spend.unknown_charges > 0 {
        Quotient::none("unknown_charges")
    } else if missing > 0 {
        Quotient::none("missing_outcomes")
    } else if successes == 0 {
        Quotient::none("no_successes")
    } else {
        let dollars = i128::from(successes) * 1_000_000_000;
        Quotient::of(i128::from(spend.known.nanos()), dollars, 9)
    };
    ArmTotals {
        policy: first.policy.clone(),
        comparison: first.comparison,
        billing_basis: first.billing_basis,
        tasks: rows.len() as u64,
        successes,
        failures,
        missing_outcomes: missing,
        critical_failures: critical,
        spend: metered.then_some(spend),
        cost_per_success_usd,
        tokens,
        first_useful: Latency::of(rows.iter().map(|r| r.first_useful)),
        end_to_end: Latency::of(rows.iter().map(|r| r.end_to_end)),
    }
}

/// The report of `input`. A repeated delivery of one attempt, outcome or time
/// changes nothing.
pub fn report(input: &ReportInput) -> ReportV1 {
    let trials = dedup(&input.trials, |t| t.ordinal, |kept, _| kept.clone());
    let outcomes = dedup(
        &input.outcomes,
        |o| o.ordinal,
        |a, b| Outcome {
            ordinal: a.ordinal,
            success: None,
            critical_failure: a.critical_failure || b.critical_failure,
        },
    );
    let settlements = dedup(
        &input.settlements,
        |s| s.attempt.clone(),
        |a, b| Settlement {
            amount: Amount::Unknown,
            synthetic: a.synthetic || b.synthetic,
            tokens: None,
            ..a.clone()
        },
    );
    let times = dedup(
        &input.times,
        |t| t.ordinal,
        |a, _| Times {
            ordinal: a.ordinal,
            first_useful_ms: None,
            end_to_end_ms: None,
        },
    );
    let inputs = InputDigests {
        trials: digest(&trials.values().collect::<Vec<_>>()),
        outcomes: digest(&outcomes.values().collect::<Vec<_>>()),
        settlements: digest(&settlements.values().collect::<Vec<_>>()),
        times: digest(&times.values().collect::<Vec<_>>()),
    };
    let evidence = match input.mode {
        JobMode::Offline => Evidence::Offline,
        // Repeated transfers are mock-only, including failed runs with
        // no usage from which to identify a synthetic price sheet.
        JobMode::Paid
            if settlements.values().any(|s| s.synthetic)
                || trials
                    .values()
                    .any(|t| crate::variants::handoff::transfer(&t.policy).is_some()) =>
        {
            Evidence::Mock
        }
        JobMode::Paid => Evidence::Metered,
    };

    let rows: Vec<Row> = trials
        .values()
        .map(|trial| {
            let mut spend = Spend::default();
            let mut tokens = TokenTotals::default();
            for s in settlements.values().filter(|s| s.ordinal == trial.ordinal) {
                spend.add(Spend::of(s.amount));
                match s.tokens {
                    Some(t) => {
                        tokens.input = tokens.input.saturating_add(t.input);
                        tokens.cache_read = tokens.cache_read.saturating_add(t.cache_read);
                        tokens.cache_write = tokens.cache_write.saturating_add(t.cache_write);
                        tokens.output = tokens.output.saturating_add(t.output);
                    }
                    None if s.amount != Amount::Released => tokens.attempts_without_usage += 1,
                    None => {}
                }
            }
            // A paid cell that was sent has a charge. Without its record the cost
            // is unknown, not free.
            let sent = [CellState::Completed, CellState::Unresolved, CellState::Sent];
            if input.mode == JobMode::Paid
                && sent.contains(&trial.state)
                && !settlements.values().any(|s| s.ordinal == trial.ordinal)
            {
                spend.add(Spend::of(Amount::Unknown));
            }
            let outcome = outcomes.get(&trial.ordinal);
            let time = times.get(&trial.ordinal);
            Row {
                input: trial.clone(),
                spend,
                tokens,
                success: outcome.and_then(|o| o.success),
                critical: outcome.is_some_and(|o| o.critical_failure),
                first_useful: time.and_then(|t| t.first_useful_ms),
                end_to_end: time.and_then(|t| t.end_to_end_ms),
            }
        })
        .collect();

    let mut arms: BTreeMap<(&str, u8), Vec<&Row>> = BTreeMap::new();
    for row in &rows {
        let key = (row.input.policy.as_str(), row.input.billing_basis as u8);
        arms.entry(key).or_default().push(row);
    }
    let offline = evidence != Evidence::Metered;
    let arms: Vec<ArmTotals> = arms.values().map(|r| totals(r, offline)).collect();
    let section = |basis| -> Vec<ArmTotals> {
        let arms = arms.iter().filter(|a| a.billing_basis == basis);
        arms.cloned().collect()
    };

    let mut policy_spend = Spend::default();
    rows.iter().for_each(|row| policy_spend.add(row.spend));
    let mut job_bill = policy_spend;
    job_bill.add(input.job_overhead);

    let count = |state: &[CellState]| {
        let rows = rows.iter().filter(|r| state.contains(&r.input.state));
        rows.count() as u64
    };
    let missing = rows.iter().filter(|r| r.success.is_none()).count() as u64;
    let ran = [CellState::Completed, CellState::Failed];
    let completeness = Completeness {
        complete: input.job_state == JobState::Completed
            && count(&ran) == rows.len() as u64
            && job_bill.unknown_charges == 0
            && missing == 0,
        cells: rows.len() as u64,
        completed: count(&[CellState::Completed]),
        failed: count(&[CellState::Failed]),
        unresolved: count(&[CellState::Unresolved]),
        cancelled: count(&[CellState::Cancelled]),
        pending: count(&[CellState::Queued, CellState::Leased, CellState::Sent]),
        unknown_charges: job_bill.unknown_charges,
        missing_outcomes: missing,
        unknown_first_useful: rows.iter().filter(|r| r.first_useful.is_none()).count() as u64,
        unknown_end_to_end: rows.iter().filter(|r| r.end_to_end.is_none()).count() as u64,
    };

    let trial_rows = rows
        .iter()
        .map(|r| TrialRow {
            ordinal: r.input.ordinal,
            case_id: r.input.case_id.clone(),
            family_id: r.input.family_id.clone(),
            workload: r.input.workload,
            policy: r.input.policy.clone(),
            repeat: r.input.repeat,
            cache_stratum: r.input.cache_stratum,
            observed_cache: r.input.observed_cache,
            state: r.input.state,
            verdict: r.input.verdict,
            billing_basis: r.input.billing_basis,
            spend: (r.input.billing_basis == AccountBasis::Metered).then_some(r.spend),
            success: r.success,
            first_useful_ms: r.first_useful,
            end_to_end_ms: r.end_to_end,
        })
        .collect();

    ReportV1 {
        version: REPORT_VERSION,
        report_id: input.job_id.clone(),
        job_state: input.job_state,
        mode: input.mode,
        evidence,
        label: match evidence {
            Evidence::Metered => "metered",
            _ => "measures no savings",
        },
        currency: "USD",
        suite_digest: input.suite_digest.clone(),
        seed: input.seed,
        repeats: input.repeats,
        price_revision: input.price_revision.clone(),
        method: Method {
            bootstrap: BOOTSTRAP_METHOD,
            seed: BOOTSTRAP_SEED,
            draws: BOOTSTRAP_DRAWS,
            confidence_percent: CONFIDENCE_PERCENT,
            min_families: MIN_FAMILIES as u64,
        },
        inputs,
        completeness,
        policy_spend,
        job_overhead: input.job_overhead,
        job_bill,
        arms: section(AccountBasis::Metered),
        subscription: section(AccountBasis::Subscription),
        local: section(AccountBasis::Local),
        groups: groups(input.job_state, evidence, &rows),
        trials: trial_rows,
        transfers: vec![],
    }
}

fn matched(verdict: Option<Verdict>) -> bool {
    matches!(verdict, Some(Verdict::Comparable | Verdict::ModelChange))
}

fn groups(job_state: JobState, evidence: Evidence, rows: &[Row]) -> Vec<ReportGroup> {
    let slot = |r: &Row| {
        (
            r.input.case_id.clone(),
            r.input.repeat,
            r.input.cache_stratum,
        )
    };
    let direct: BTreeMap<_, &Row> = rows
        .iter()
        .filter(|r| r.input.policy == BASELINE)
        .map(|r| (slot(r), r))
        .collect();
    let mut groups: BTreeMap<_, Vec<(&Row, Option<&Row>)>> = BTreeMap::new();
    // A pair left out of one stratum leaves the whole policy and workload
    // incomplete: its stratum is often unknown only because it failed.
    let mut broken: BTreeSet<(&str, TaskProfile)> = BTreeSet::new();
    for row in rows.iter().filter(|r| {
        r.input.policy != BASELINE && crate::variants::handoff::transfer(&r.input.policy).is_none()
    }) {
        let base = direct.get(&slot(row)).copied();
        if !matched(row.input.verdict) || base.is_none() {
            broken.insert((&row.input.policy, row.input.workload));
        }
        let stratum = row.input.observed_cache.as_str();
        let key = (
            row.input.workload,
            row.input.policy.as_str(),
            base.map(|b| b.input.model.as_str()),
            row.input.model.as_str(),
            stratum,
        );
        groups.entry(key).or_default().push((row, base));
    }
    groups
        .into_iter()
        .map(|((workload, policy, baseline, model, _), pairs)| {
            let incomplete = broken.contains(&(policy, workload));
            let mut group = compare(job_state, evidence, incomplete, &pairs);
            group.workload = workload;
            group.baseline_model = baseline.map(str::to_owned);
            group.model = model.to_owned();
            group
        })
        .collect()
}

/// What one family adds to a resample.
#[derive(Default, Clone, Copy)]
struct Sums {
    pairs: i128,
    direct_spend: i128,
    candidate_spend: i128,
    direct_successes: i128,
    candidate_successes: i128,
}

/// Savings in percent as a fraction, or why there is none.
fn savings(s: Sums) -> Result<(i128, i128), &'static str> {
    if s.direct_successes == 0 || s.candidate_successes == 0 {
        return Err("no_successes");
    }
    if s.direct_spend == 0 {
        return Err("zero_baseline");
    }
    // 1 - (Sc / nc) / (Sd / nd)
    let base = s.direct_spend.checked_mul(s.candidate_successes);
    let arm = s.candidate_spend.checked_mul(s.direct_successes);
    let (base, arm) = base.zip(arm).ok_or("too_large")?;
    let numerator = (base - arm).checked_mul(100).ok_or("too_large")?;
    Ok((numerator, base))
}

/// The change of the success rate in percentage points, as a fraction.
fn change(s: Sums) -> (i128, i128) {
    (
        100 * (s.candidate_successes - s.direct_successes),
        s.pairs.max(1),
    )
}

fn compare(
    job_state: JobState,
    evidence: Evidence,
    incomplete: bool,
    pairs: &[(&Row, Option<&Row>)],
) -> ReportGroup {
    let offline = evidence != Evidence::Metered;
    let candidates: Vec<&Row> = pairs.iter().map(|p| p.0).collect();
    let baselines: Vec<&Row> = pairs.iter().filter_map(|p| p.1).collect();
    let candidate = totals(&candidates, offline);
    let direct = (!baselines.is_empty()).then(|| totals(&baselines, offline));

    let mut excluded: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut families: BTreeMap<&str, Sums> = BTreeMap::new();
    for (row, base) in pairs {
        let Some(base) = base.filter(|_| matched(row.input.verdict)) else {
            let reason = row.input.verdict.map_or("no_baseline", Verdict::as_str);
            *excluded.entry(reason).or_default() += 1;
            continue;
        };
        let sums = families.entry(&row.input.family_id).or_default();
        sums.pairs += 1;
        sums.direct_spend += i128::from(base.spend.known.nanos());
        sums.candidate_spend += i128::from(row.spend.known.nanos());
        sums.direct_successes += i128::from(base.success == Some(true));
        sums.candidate_successes += i128::from(row.success == Some(true));
    }
    let unmatched: u64 = excluded.values().sum();
    let matched_pairs = pairs.len() as u64 - unmatched;
    let total = families.values().fold(Sums::default(), |a, b| Sums {
        pairs: a.pairs + b.pairs,
        direct_spend: a.direct_spend + b.direct_spend,
        candidate_spend: a.candidate_spend + b.candidate_spend,
        direct_successes: a.direct_successes + b.direct_successes,
        candidate_successes: a.candidate_successes + b.candidate_successes,
    });

    let both = || std::iter::once(&candidate).chain(direct.as_ref());
    let structural = if job_state != JobState::Completed {
        Some("job_incomplete")
    } else if direct.is_none() {
        Some("no_baseline")
    } else if incomplete || unmatched > 0 {
        Some("unmatched_trials")
    } else {
        None
    };
    let unmetered = both().any(|a| a.spend.is_none());
    let unknown = both().any(|a| a.spend.is_some_and(|s| s.unknown_charges > 0));
    let unscored = both().any(|a| a.missing_outcomes > 0);
    let untimed = both().any(|a| a.end_to_end.unknown > 0);

    let savings_blocked = if offline {
        Some("measures_no_savings")
    } else if unmetered {
        Some("not_metered")
    } else {
        structural
            .or(unknown.then_some("unknown_charges"))
            .or(unscored.then_some("missing_outcomes"))
    };
    let savings_percent = match savings_blocked.map_or_else(|| savings(total), Err) {
        Ok((n, d)) => Quotient::of(n, d, 2),
        Err(reason) => Quotient::none(reason),
    };
    let quality_blocked = structural.or(unscored.then_some("missing_outcomes"));
    let success_change_points = match quality_blocked {
        None => {
            let (n, d) = change(total);
            Quotient::of(n, d, 2)
        }
        Some(reason) => Quotient::none(reason),
    };
    let p95s = direct.as_ref().and_then(|d| d.end_to_end.p95_ms);
    let p95s = candidate.end_to_end.p95_ms.zip(p95s);
    let p95_end_to_end_ratio = match (structural, p95s) {
        (Some(reason), _) => Quotient::none(reason),
        (None, Some((_, 0))) => Quotient::none("zero_baseline"),
        (None, Some((c, d))) if !untimed => Quotient::of(c.into(), d.into(), 2),
        _ => Quotient::none("unknown_latency"),
    };

    let independent = families.len();
    let uncertainty = resample(
        pairs,
        &families,
        [
            savings_percent.reason,
            success_change_points.reason,
            p95_end_to_end_ratio.reason,
        ],
    );

    let mut reasons: Vec<&'static str> = Vec::new();
    if offline {
        reasons.push("measures_no_savings");
    }
    reasons.extend(structural);
    if unmetered {
        reasons.push("not_metered");
    }
    if unknown {
        reasons.push("unknown_charges");
    }
    if unscored {
        reasons.push("missing_outcomes");
    }
    if independent < MIN_FAMILIES {
        reasons.push("too_few_families");
    }
    if candidate.critical_failures > 0 {
        reasons.push("critical_failure");
    }
    let [savings_low, change_low, _] = uncertainty.bounds;
    let [_, _, p95_high] = uncertainty.upper;
    if let Some(value) = &savings_percent.value {
        if below(value, MIN_SAVINGS_PERCENT, 1) {
            reasons.push("savings_below_target");
        } else if savings_low.is_none_or(|low| low < i128::from(MIN_SAVINGS_PERCENT) * SCALE) {
            reasons.push("savings_uncertain");
        }
    } else if let Some(reason @ ("no_successes" | "zero_baseline" | "too_large")) =
        savings_percent.reason
    {
        reasons.push(reason);
    }
    if let Some(value) = &success_change_points.value {
        let margin = i128::from(MIN_SUCCESS_CHANGE_POINTS) * SCALE;
        let interval = &uncertainty.intervals.success_change_points;
        if below(value, MIN_SUCCESS_CHANGE_POINTS, 1) {
            reasons.push("quality_loss");
        } else if change_low.is_none_or(|low| low < margin) {
            reasons.push("quality_uncertain");
        } else if interval.lower == interval.upper {
            // Resamples that never differ are no proof of zero risk.
            reasons.push("degenerate_quality_interval");
        }
    }
    match &p95_end_to_end_ratio.value {
        None => reasons.push("latency_unknown"),
        Some(value) if above(value, MAX_P95_RATIO_TENTHS, 10) => {
            reasons.push("latency_regression");
        }
        Some(_) => {
            let limit = i128::from(MAX_P95_RATIO_TENTHS) * SCALE / 10;
            if p95_high.is_none_or(|high| high > limit) {
                reasons.push("latency_uncertain");
            }
        }
    }

    ReportGroup {
        // The caller sets the workload and the models from the group's key.
        workload: candidates[0].input.workload,
        comparison: candidate.comparison,
        policy: candidate.policy.clone(),
        baseline_model: None,
        model: String::new(),
        cache_stratum: candidates[0].input.observed_cache,
        matched_pairs,
        unmatched_pairs: unmatched,
        independent_families: independent as u64,
        exclusions: excluded
            .into_iter()
            .map(|(reason, count)| Exclusion { reason, count })
            .collect(),
        direct,
        candidate,
        savings_percent,
        success_change_points,
        p95_end_to_end_ratio,
        uncertainty: uncertainty.intervals,
        promotion: Promotion {
            eligible: reasons.is_empty(),
            reasons,
        },
    }
}

/// Whether `value < numerator / denominator`.
fn below(value: &Exact, numerator: i64, denominator: i64) -> bool {
    i128::from(value.numerator) * i128::from(denominator)
        < i128::from(numerator) * i128::from(value.denominator)
}

fn above(value: &Exact, numerator: i64, denominator: i64) -> bool {
    i128::from(value.numerator) * i128::from(denominator)
        > i128::from(numerator) * i128::from(value.denominator)
}

struct Resampled {
    intervals: Uncertainty,
    /// Lower and upper bounds in [`SCALE`] units, in the order of `blocked`.
    bounds: [Option<i128>; 3],
    upper: [Option<i128>; 3],
}

/// Draws as many families as there are, with replacement, [`BOOTSTRAP_DRAWS`]
/// times. A drawn family brings every repeat of both its arms.
fn resample(
    pairs: &[(&Row, Option<&Row>)],
    families: &BTreeMap<&str, Sums>,
    blocked: [Option<&'static str>; 3],
) -> Resampled {
    let count = families.len();
    let sums: Vec<Sums> = families.values().copied().collect();
    let index: BTreeMap<&str, usize> = families.keys().copied().zip(0..).collect();
    // Each arm's times once in order, so that a draw only has to walk them.
    let sorted = |candidate: bool| {
        let mut times: Vec<(u64, usize)> = pairs
            .iter()
            .filter_map(|(row, base)| {
                let family = *index.get(row.input.family_id.as_str())?;
                let row = if candidate { Some(*row) } else { *base };
                Some((row?.end_to_end?, family))
            })
            .collect();
        times.sort_unstable();
        times
    };
    let (direct_times, candidate_times) = (sorted(false), sorted(true));
    let p95 = |times: &[(u64, usize)], weight: &[usize]| {
        let total: usize = times.iter().map(|(_, f)| weight[*f]).sum();
        let target = rank(total, 950);
        let mut seen = 0;
        times.iter().find_map(|(ms, f)| {
            seen += weight[*f];
            (seen >= target).then_some(*ms)
        })
    };

    let mut draws: [Vec<i128>; 3] = Default::default();
    let few = count < MIN_FAMILIES;
    let total_draws = if few || blocked.iter().all(Option::is_some) {
        0
    } else {
        BOOTSTRAP_DRAWS
    };
    let scaled = |(n, d): (i128, i128)| n.checked_mul(SCALE).map(|n| n.div_euclid(d));
    for draw in 0..total_draws {
        let mut weight = vec![0usize; count];
        let mut block = [0u8; 32];
        for i in 0..count {
            if i % 4 == 0 {
                let block_number = (i / 4) as u64;
                block = *Fingerprint::of(&[
                    BOOTSTRAP_METHOD.as_bytes(),
                    &BOOTSTRAP_SEED.to_be_bytes(),
                    &draw.to_be_bytes(),
                    &block_number.to_be_bytes(),
                ])
                .as_bytes();
            }
            let at = (i % 4) * 8;
            let word = u64::from_be_bytes(block[at..at + 8].try_into().expect("eight bytes"));
            weight[(word % count as u64) as usize] += 1;
        }
        let mut s = Sums::default();
        for (f, w) in sums.iter().zip(&weight) {
            let w = *w as i128;
            s.pairs += w * f.pairs;
            s.direct_spend += w * f.direct_spend;
            s.candidate_spend += w * f.candidate_spend;
            s.direct_successes += w * f.direct_successes;
            s.candidate_successes += w * f.candidate_successes;
        }
        let ratio = p95(&candidate_times, &weight)
            .zip(p95(&direct_times, &weight))
            .filter(|(_, d)| *d > 0)
            .map(|(c, d)| (i128::from(c), i128::from(d)));
        let values = [
            savings(s).ok().and_then(scaled),
            scaled(change(s)),
            ratio.and_then(scaled),
        ];
        for (kept, value) in draws.iter_mut().zip(values) {
            kept.extend(value);
        }
    }

    let mut bounds = [None; 3];
    let mut upper = [None; 3];
    let mut intervals: [Interval; 3] = Default::default();
    for (i, values) in draws.iter_mut().enumerate() {
        let interval = &mut intervals[i];
        if let Some(reason) = blocked[i] {
            interval.reason = Some(reason);
            continue;
        }
        if few {
            interval.reason = Some("too_few_families");
            continue;
        }
        values.sort_unstable();
        interval.valid_draws = values.len() as u32;
        interval.invalid_draws = total_draws - interval.valid_draws;
        // More than one draw in twenty undefined: the rest mislead.
        if values.is_empty() || interval.invalid_draws > total_draws / 20 {
            interval.reason = Some("too_many_invalid_draws");
            continue;
        }
        let tail = (1000 - CONFIDENCE_PERCENT as usize * 10) / 2;
        let low = values[rank(values.len(), tail) - 1];
        let high = values[rank(values.len(), 1000 - tail) - 1];
        // Two decimals, rounded outwards.
        interval.lower = Some(decimal(low.div_euclid(SCALE / 100), 2));
        interval.upper = Some(decimal(-(-high).div_euclid(SCALE / 100), 2));
        bounds[i] = Some(low);
        upper[i] = Some(high);
    }
    let [savings_percent, success_change_points, p95_end_to_end_ratio] = intervals;
    Resampled {
        intervals: Uncertainty {
            savings_percent,
            success_change_points,
            p95_end_to_end_ratio,
        },
        bounds,
        upper,
    }
}
