//! D06: task economics, latency and uncertainty from frozen inputs.

use zipthink_accounting::AccountBasis;
use zipthink_core::policy::Usd;
use zipthink_eval::{
    cases::TaskProfile,
    jobs::{CellState, JobMode, JobState, Stratum},
    metrics::{
        Amount, Outcome, ReportInput, ReportV1, Settlement, Spend, Times, TrialInput, report,
    },
    variants::{CacheSeen, Group, Verdict},
};

/// `tasks` matched pairs, one family each. An arm's money is split evenly over
/// its tasks and its first `successes` tasks succeed.
fn input(tasks: u32, direct: (&str, u32), candidate: (&str, u32)) -> ReportInput {
    let mut input = ReportInput {
        job_id: "job_d06".into(),
        job_state: JobState::Completed,
        mode: JobMode::Paid,
        suite_digest: "sha256:d06".into(),
        seed: 0,
        repeats: 1,
        price_revision: Some("test-1".into()),
        trials: Vec::new(),
        outcomes: Vec::new(),
        settlements: Vec::new(),
        times: Vec::new(),
        job_overhead: Spend::default(),
    };
    for task in 0..tasks {
        for (arm, (policy, money, successes)) in [
            ("direct", direct.0, direct.1),
            ("brevity", candidate.0, candidate.1),
        ]
        .into_iter()
        .enumerate()
        {
            let ordinal = task * 2 + arm as u32;
            input.trials.push(TrialInput {
                ordinal,
                case_id: format!("case_{task}"),
                family_id: format!("family_{task}"),
                workload: TaskProfile::Diagnosis,
                policy: policy.into(),
                comparison: Group::Compression,
                model: "model-a".into(),
                repeat: 0,
                cache_stratum: Stratum::Cold,
                state: CellState::Completed,
                billing_basis: AccountBasis::Metered,
                verdict: (arm == 1).then_some(Verdict::Comparable),
                observed_cache: CacheSeen::Unknown,
            });
            input.outcomes.push(Outcome {
                ordinal,
                success: Some(task < successes),
                critical_failure: false,
            });
            let paid = Usd::parse(money).unwrap().nanos() / u64::from(tasks);
            input.settlements.push(Settlement {
                attempt: format!("att_{ordinal}"),
                ordinal,
                amount: Amount::Settled {
                    paid: Usd::try_from(paid).unwrap(),
                    confirmed: false,
                },
                synthetic: false,
                tokens: None,
            });
            input.times.push(Times {
                ordinal,
                first_useful_ms: None,
                end_to_end_ms: Some(100),
            });
        }
    }
    input
}

fn savings(report: &ReportV1) -> (Option<&str>, Option<&str>) {
    let ratio = &report.groups[0].savings_percent;
    (
        ratio.value.as_ref().map(|v| v.decimal.as_str()),
        ratio.reason,
    )
}

#[test]
fn test_d06_1() {
    let frozen = input(100, ("10", 90), ("6", 85));
    let first = report(&frozen);
    let group = &first.groups[0];
    // 1 - (6/85)/(10/90) = 31/85.
    let exact = group.savings_percent.value.as_ref().unwrap();
    assert_eq!((exact.numerator, exact.denominator), (620, 17));
    assert_eq!(savings(&first), (Some("36.47"), None));
    let change = group.success_change_points.value.as_ref().unwrap();
    assert_eq!(change.decimal, "-5.00");
    // Cheaper, and still rejected on quality.
    assert!(!group.promotion.eligible);
    assert!(group.promotion.reasons.contains(&"quality_loss"));
    assert!(!group.promotion.reasons.contains(&"savings_below_target"));

    let mut again = frozen.clone();
    again.settlements.push(again.settlements[0].clone());
    again.outcomes.push(again.outcomes[0]);
    assert_eq!(report(&again), first);

    let mut failed = frozen.clone();
    failed
        .outcomes
        .iter_mut()
        .for_each(|o| o.success = Some(false));
    let failed = report(&failed);
    assert_eq!(savings(&failed), (None, Some("no_successes")));
    for arm in &failed.arms {
        assert_eq!(arm.cost_per_success_usd.value, None);
        assert_eq!(arm.cost_per_success_usd.reason, Some("no_successes"));
    }

    // Each other way to lose the ratio says so; the known spend stays.
    let mut free = frozen.clone();
    for s in free.settlements.iter_mut().step_by(2) {
        s.amount = Amount::Released;
    }
    assert_eq!(savings(&report(&free)), (None, Some("zero_baseline")));
    let mut unknown = frozen.clone();
    unknown.settlements[1].amount = Amount::Held {
        bound: Usd::try_from(5).unwrap(),
    };
    let unknown = report(&unknown);
    assert_eq!(savings(&unknown), (None, Some("unknown_charges")));
    assert_eq!(unknown.policy_spend.unknown_charges, 1);
    let mut unrecorded = frozen.clone();
    unrecorded.settlements.remove(1);
    assert_eq!(
        savings(&report(&unrecorded)),
        (None, Some("unknown_charges"))
    );
    let mut unscored = frozen.clone();
    unscored.outcomes[1].success = None;
    assert_eq!(
        savings(&report(&unscored)),
        (None, Some("missing_outcomes"))
    );
    let mut unmatched = frozen.clone();
    unmatched.trials[1].state = CellState::Failed;
    unmatched.trials[1].verdict = Some(Verdict::Partial);
    let unmatched = report(&unmatched);
    assert_eq!(savings(&unmatched), (None, Some("unmatched_trials")));
    assert_eq!(unmatched.policy_spend, first.policy_spend);
}

#[test]
fn test_d06_2() {
    let mut frozen = input(20, ("10", 18), ("6", 18));
    for time in &mut frozen.times {
        time.end_to_end_ms = Some(u64::from(time.ordinal / 2) + 1);
    }
    let first = report(&frozen);
    let group = &first.groups[0];
    for arm in &first.arms {
        assert_eq!(arm.end_to_end.median_ms.as_ref().unwrap().decimal, "10.5");
        assert_eq!(arm.end_to_end.p95_ms, Some(19));
        assert_eq!((arm.first_useful.known, arm.first_useful.unknown), (0, 20));
        assert_eq!(arm.first_useful.p95_ms, None);
    }
    let bounds = &group.uncertainty.savings_percent;
    assert!(bounds.lower.is_some() && bounds.upper.is_some());
    assert_eq!(
        bounds.valid_draws + bounds.invalid_draws,
        first.method.draws
    );
    assert_eq!(report(&frozen).groups[0].uncertainty, group.uncertainty);

    // Every task again, twice over, in the same families.
    let mut repeated = frozen.clone();
    for repeat in 1..3 {
        let offset = repeat * 100;
        for mut trial in frozen.trials.clone() {
            trial.ordinal += offset;
            trial.repeat = repeat;
            repeated.trials.push(trial);
        }
        for mut outcome in frozen.outcomes.clone() {
            outcome.ordinal += offset;
            repeated.outcomes.push(outcome);
        }
    }
    let repeated = report(&repeated);
    assert_eq!(repeated.groups[0].matched_pairs, 60);
    assert_eq!(repeated.groups[0].independent_families, 20);

    let mut few = frozen.clone();
    for trial in &mut few.trials {
        trial.family_id = format!("family_{}", trial.ordinal / 2 % 3);
    }
    let few = report(&few);
    let interval = &few.groups[0].uncertainty.savings_percent;
    assert_eq!(
        (interval.lower.as_ref(), interval.reason),
        (None, Some("too_few_families"))
    );
}
