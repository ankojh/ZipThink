//! Whether one workload may be served by an optimized route.
//!
//! Pure: no database, clock or network. [`assess`] judges a [`Study`] against a
//! frozen [`SamplePlan`], and [`Record::blockers`] says why a stored record does
//! not cover what would run now. Whole numbers and exact fractions only.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use zipthink_core::Fingerprint;

use crate::{
    cases::TaskProfile,
    metrics::{Evidence, Exact, MIN_FAMILIES, ReportGroup, ReportV1},
};

/// The proposed gates of `tickets/RELEASES.md`: the smallest change of the
/// success rate in points, the smallest saving in percent and the largest p95
/// end-to-end ratio to direct, in tenths.
pub const MIN_SUCCESS_CHANGE_POINTS: i64 = -2;
pub const MIN_SAVINGS_PERCENT: i64 = 20;
pub const MAX_P95_RATIO_TENTHS: i64 = 12;
/// A pilot that never disagreed still counts as disagreeing this often.
const MIN_DISCORDANCE_BASIS_POINTS: u32 = 100;

/// The operational drills and the compatibility evidence a person attests.
pub const DRILLS: [&str; 9] = [
    "overload",
    "disconnect",
    "bounded_recovery",
    "bypass",
    "backup",
    "deletion",
    "isolation",
    "rollback",
    "compatibility",
];

/// A revision that changes whenever one of these sources does.
pub fn source_revision(sources: &[&[u8]]) -> String {
    let digest = Fingerprint::of(sources);
    let hex = digest.as_bytes()[..8].iter().map(|b| format!("{b:02x}"));
    format!("src-{}", hex.collect::<String>())
}

/// The revision of the deterministic scorer.
pub fn scorer_revision() -> String {
    source_revision(&[include_bytes!("score.rs")])
}

/// Everything one result holds for. A change to any field is another result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceKey {
    pub project: String,
    /// The workload policy's ID.
    pub workload: String,
    /// The concrete model of each role, after pinning.
    pub models: BTreeMap<String, String>,
    pub connection: String,
    /// The protocol features the measured requests used.
    pub features: BTreeSet<String>,
    /// The effective revision of the workload policy.
    pub policy_revision: String,
    pub adapter: String,
    pub suite: String,
    pub pricing: String,
    pub scorer: String,
}

impl EvidenceKey {
    /// The fields in which `now` is not what was measured.
    pub fn differences(&self, now: &Self) -> Vec<&'static str> {
        [
            (self.project != now.project, "changed_project"),
            (self.workload != now.workload, "changed_workload"),
            (self.models != now.models, "changed_models"),
            (self.connection != now.connection, "changed_connection"),
            (self.features != now.features, "changed_features"),
            (
                self.policy_revision != now.policy_revision,
                "changed_policy_revision",
            ),
            (self.adapter != now.adapter, "changed_adapter"),
            (self.suite != now.suite, "changed_suite"),
            (self.pricing != now.pricing, "changed_pricing"),
            (self.scorer != now.scorer, "changed_scorer"),
        ]
        .into_iter()
        .filter_map(|(changed, reason)| changed.then_some(reason))
        .collect()
    }
}

/// What is frozen before the held-out cases are run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SamplePlan {
    pub key: EvidenceKey,
    /// The task population.
    pub population: TaskProfile,
    /// The arm of the comparison job that stands for the live route.
    pub variant: String,
    /// The share of pilot pairs that disagreed, in basis points.
    pub pilot_discordance_basis_points: u32,
    /// Independent families needed, from [`families_needed`].
    pub families_target: u64,
    /// The largest p95 end-to-end time of the candidate.
    pub p95_budget_ms: u64,
    /// The share of tasks a first activation optimizes, in basis points.
    pub cohort_basis_points: u32,
    /// How long, and how many optimized runs, before the cohort may grow.
    pub window_ms: u64,
    pub cohort_runs: u64,
    pub created_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
}

/// The independent families needed to show that a paired success rate is at most
/// two points worse, at a one-sided 2.5% level with 80% power and no true
/// difference: `(1.96 + 0.8416)^2 * discordance / 0.02^2`.
pub fn families_needed(pilot_discordance_basis_points: u32) -> u64 {
    let discordance = pilot_discordance_basis_points.clamp(MIN_DISCORDANCE_BASIS_POINTS, 10_000);
    (7_849 * u64::from(discordance))
        .div_ceil(4_000)
        .max(MIN_FAMILIES as u64)
}

/// What one held-out comparison found for one group. Bounds are the
/// conservative ends of the report's intervals, in hundredths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Study {
    pub evidence: Evidence,
    /// Only held-out cases are in it.
    pub held_out: bool,
    pub families: u64,
    pub critical_failures: u64,
    /// Why the pairs are not whole, such as a failed cell or an unknown charge.
    pub incomplete: Vec<String>,
    pub success_change_points: Option<Exact>,
    pub success_change_lower: Option<i64>,
    /// Resamples that never differed, which prove no absence of risk.
    pub success_interval_degenerate: bool,
    pub savings_percent: Option<Exact>,
    pub savings_lower: Option<i64>,
    pub p95_ratio: Option<Exact>,
    pub p95_ratio_upper: Option<i64>,
    pub p95_ms: Option<u64>,
}

/// Two-decimal text of a report's interval as hundredths.
fn hundredths(text: Option<&String>) -> Option<i64> {
    let text = text?;
    let (whole, part) = text.split_once('.')?;
    let magnitude = whole.trim_start_matches('-').parse::<i64>().ok()?;
    let part = (part.len() == 2).then(|| part.parse::<i64>().ok())??;
    let value = magnitude.checked_mul(100)?.checked_add(part)?;
    Some(if whole.starts_with('-') {
        -value
    } else {
        value
    })
}

impl Study {
    /// The study of one group of a report on held-out cases.
    pub fn of(report: &ReportV1, group: &ReportGroup) -> Self {
        let incomplete = group.promotion.reasons.iter().filter(|r| {
            [
                "job_incomplete",
                "no_baseline",
                "unmatched_trials",
                "not_metered",
                "unknown_charges",
                "missing_outcomes",
            ]
            .contains(r)
        });
        let interval = &group.uncertainty.success_change_points;
        let timed = group.candidate.end_to_end.unknown == 0;
        Self {
            evidence: report.evidence,
            held_out: true,
            families: group.independent_families,
            critical_failures: group.candidate.critical_failures,
            incomplete: incomplete.map(|r| (*r).to_owned()).collect(),
            success_change_points: group.success_change_points.value.clone(),
            success_change_lower: hundredths(interval.lower.as_ref()),
            success_interval_degenerate: interval.lower == interval.upper,
            savings_percent: group.savings_percent.value.clone(),
            savings_lower: hundredths(group.uncertainty.savings_percent.lower.as_ref()),
            p95_ratio: group.p95_end_to_end_ratio.value.clone(),
            p95_ratio_upper: hundredths(group.uncertainty.p95_end_to_end_ratio.upper.as_ref()),
            p95_ms: group.candidate.end_to_end.p95_ms.filter(|_| timed),
        }
    }
}

/// A named operational check that an authorized person says was done. It is
/// attested, not measured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attestation {
    pub drill: String,
    /// Where its record is, such as a run or document name.
    pub reference: String,
    /// The day it was done, `YYYY-MM-DD`.
    pub date: String,
    pub actor: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
    Inconclusive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub verdict: Verdict,
    pub reason: Option<String>,
    /// Said by a person rather than measured.
    pub attested: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub verdict: Verdict,
    pub checks: Vec<Check>,
}

/// How an estimate and its conservative bound stand against a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Standing {
    Met,
    /// The estimate meets the limit and its bound does not.
    Uncertain,
    Missed,
}

/// Whether `value` is at least (`direction` 1) or at most (-1) `limit`, a
/// fraction. `bound` is in units of `1 / scale`.
pub(crate) fn stands(
    value: &Exact,
    bound: Option<i128>,
    scale: i128,
    (numerator, denominator): (i64, i64),
    direction: i128,
) -> Standing {
    let (numerator, denominator) = (i128::from(numerator), i128::from(denominator));
    let estimate = i128::from(value.numerator) * denominator;
    if direction * (estimate - numerator * i128::from(value.denominator)) < 0 {
        Standing::Missed
    } else if bound.is_none_or(|b| direction * (b * denominator - numerator * scale) < 0) {
        Standing::Uncertain
    } else {
        Standing::Met
    }
}

fn check(name: &str, verdict: Verdict, reason: Option<&str>) -> Check {
    Check {
        name: name.to_owned(),
        verdict,
        reason: reason.map(str::to_owned),
        attested: false,
    }
}

/// A check of an estimate against a limit.
fn limit(name: &str, standing: Option<Standing>, [unknown, unsure, missed]: [&str; 3]) -> Check {
    match standing {
        None => check(name, Verdict::Inconclusive, Some(unknown)),
        Some(Standing::Uncertain) => check(name, Verdict::Inconclusive, Some(unsure)),
        Some(Standing::Missed) => check(name, Verdict::Fail, Some(missed)),
        Some(Standing::Met) => check(name, Verdict::Pass, None),
    }
}

/// The decision on the groups of one study, each judged alone and never pooled.
/// A known failure wins over missing evidence.
pub fn assess(plan: &SamplePlan, studies: &[Study], attested: &[Attestation]) -> Decision {
    let mut checks = Vec::new();
    if studies.is_empty() {
        checks.push(check("sample", Verdict::Inconclusive, Some("no_study")));
    }
    for study in studies {
        let count = study.critical_failures;
        checks.push(if count > 0 {
            check("critical", Verdict::Fail, Some("critical_failure"))
        } else {
            check("critical", Verdict::Pass, None)
        });
        checks.push(if study.held_out {
            check("held_out", Verdict::Pass, None)
        } else {
            check("held_out", Verdict::Inconclusive, Some("not_held_out"))
        });
        match study.incomplete.first() {
            Some(why) => checks.push(check("complete", Verdict::Inconclusive, Some(why))),
            None => checks.push(check("complete", Verdict::Pass, None)),
        }
        checks.push(if study.families >= plan.families_target {
            check("sample", Verdict::Pass, None)
        } else {
            check("sample", Verdict::Inconclusive, Some("too_few_families"))
        });
        let quality = study.success_change_points.as_ref().map(|value| {
            let bound = study.success_change_lower.map(i128::from);
            let margin = (MIN_SUCCESS_CHANGE_POINTS, 1);
            match stands(value, bound, 100, margin, 1) {
                Standing::Met if study.success_interval_degenerate => Standing::Uncertain,
                standing => standing,
            }
        });
        checks.push(limit(
            "quality",
            quality,
            ["quality_unknown", "quality_uncertain", "quality_loss"],
        ));
        let savings = study.savings_percent.as_ref().map(|value| {
            let bound = study.savings_lower.map(i128::from);
            stands(value, bound, 100, (MIN_SAVINGS_PERCENT, 1), 1)
        });
        checks.push(limit(
            "savings",
            savings,
            [
                "savings_unknown",
                "savings_uncertain",
                "savings_below_target",
            ],
        ));
        let ratio = study.p95_ratio.as_ref().map(|value| {
            let bound = study.p95_ratio_upper.map(i128::from);
            stands(value, bound, 100, (MAX_P95_RATIO_TENTHS, 10), -1)
        });
        checks.push(limit(
            "latency_ratio",
            ratio,
            ["latency_unknown", "latency_uncertain", "latency_regression"],
        ));
        checks.push(match study.p95_ms {
            None => check(
                "latency_budget",
                Verdict::Inconclusive,
                Some("latency_unknown"),
            ),
            Some(ms) if ms > plan.p95_budget_ms => {
                check("latency_budget", Verdict::Fail, Some("latency_over_budget"))
            }
            Some(_) => check("latency_budget", Verdict::Pass, None),
        });
    }
    for drill in DRILLS {
        let done = attested.iter().any(|a| a.drill == drill);
        let mut found = if done {
            check(drill, Verdict::Pass, None)
        } else {
            check(drill, Verdict::Inconclusive, Some("not_attested"))
        };
        found.attested = done;
        checks.push(found);
    }
    let has = |verdict| checks.iter().any(|c| c.verdict == verdict);
    let verdict = if has(Verdict::Fail) {
        Verdict::Fail
    } else if has(Verdict::Inconclusive) {
        Verdict::Inconclusive
    } else {
        Verdict::Pass
    };
    Decision { verdict, checks }
}

/// One assessed plan, as it is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub plan: SamplePlan,
    /// `None` until a study is attached.
    pub evidence: Option<Evidence>,
    pub decision: Option<Decision>,
    /// Why it can never approve again.
    pub invalidated: Option<String>,
}

impl Record {
    /// Why this record does not approve `now`. Empty means it does. Only a
    /// built-in mock connection, which spends and measures nothing, may be
    /// approved by evidence that is not metered.
    pub fn blockers(&self, now: &EvidenceKey, built_in_mock: bool, at_unix_ms: u64) -> Vec<String> {
        let mut reasons = Vec::new();
        if let Some(why) = &self.invalidated {
            reasons.push(why.clone());
        }
        reasons.extend(
            self.plan
                .key
                .differences(now)
                .into_iter()
                .map(str::to_owned),
        );
        if at_unix_ms >= self.plan.expires_at_unix_ms {
            reasons.push("expired".into());
        }
        if !built_in_mock && self.evidence != Some(Evidence::Metered) {
            reasons.push("not_metered".into());
        }
        match self.decision.as_ref().map(|d| d.verdict) {
            Some(Verdict::Pass) => {}
            Some(Verdict::Fail) => reasons.push("gates_failed".into()),
            Some(Verdict::Inconclusive) => reasons.push("gates_inconclusive".into()),
            None => reasons.push("no_study".into()),
        }
        reasons
    }
}
