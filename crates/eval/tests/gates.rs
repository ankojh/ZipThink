//! J05: what may approve an optimized route.

use zipthink_eval::{
    cases::TaskProfile,
    gates::{
        Attestation, DRILLS, EvidenceKey, Record, SamplePlan, Study, Verdict, assess,
        families_needed,
    },
    metrics::{Evidence, Exact},
};

fn exact(numerator: i64, denominator: u64) -> Option<Exact> {
    Some(Exact {
        numerator,
        denominator,
        decimal: String::new(),
    })
}

fn key() -> EvidenceKey {
    EvidenceKey {
        project: "local".into(),
        workload: "review".into(),
        models: [("main".to_owned(), "model-1".to_owned())].into(),
        connection: "live".into(),
        features: ["system".to_owned()].into(),
        policy_revision: "policy-1".into(),
        adapter: "adapter-1".into(),
        suite: "suite-1".into(),
        pricing: "price-1".into(),
        scorer: "scorer-1".into(),
    }
}

fn plan() -> SamplePlan {
    SamplePlan {
        key: key(),
        population: TaskProfile::Review,
        variant: "input_local".into(),
        pilot_discordance_basis_points: 500,
        families_target: 982,
        p95_budget_ms: 3_000,
        cohort_basis_points: 500,
        window_ms: 1_000,
        cohort_runs: 10,
        created_at_unix_ms: 1_000,
        expires_at_unix_ms: 10_000,
    }
}

/// Every number exactly on its limit.
fn study(evidence: Evidence) -> Study {
    Study {
        evidence,
        held_out: true,
        families: 982,
        critical_failures: 0,
        incomplete: Vec::new(),
        success_change_points: exact(-2, 1),
        success_change_lower: Some(-200),
        success_interval_degenerate: false,
        savings_percent: exact(20, 1),
        savings_lower: Some(2_000),
        p95_ratio: exact(6, 5),
        p95_ratio_upper: Some(120),
        p95_ms: Some(3_000),
    }
}

fn attested() -> Vec<Attestation> {
    DRILLS
        .iter()
        .map(|drill| Attestation {
            drill: (*drill).to_owned(),
            reference: "drill log".into(),
            date: "2026-01-02".into(),
            actor: "admin".into(),
        })
        .collect()
}

fn record(evidence: Evidence) -> Record {
    Record {
        plan: plan(),
        evidence: Some(evidence),
        decision: Some(assess(&plan(), &[study(evidence)], &attested())),
        invalidated: None,
    }
}

#[test]
fn test_j05_1() {
    let metered = record(Evidence::Metered);
    assert!(metered.blockers(&key(), false, 2_000).is_empty());

    // Each field alone is another result.
    type Change = fn(&mut EvidenceKey);
    let changes: [(&str, Change); 10] = [
        ("changed_project", |k| k.project = "other".into()),
        ("changed_workload", |k| k.workload = "patch".into()),
        ("changed_models", |k| {
            k.models.insert("main".into(), "model-2".into());
        }),
        ("changed_connection", |k| k.connection = "other".into()),
        ("changed_features", |k| {
            k.features.insert("tools".into());
        }),
        ("changed_policy_revision", |k| {
            k.policy_revision = "policy-2".into()
        }),
        ("changed_adapter", |k| k.adapter = "adapter-2".into()),
        ("changed_suite", |k| k.suite = "suite-2".into()),
        ("changed_pricing", |k| k.pricing = "price-2".into()),
        ("changed_scorer", |k| k.scorer = "scorer-2".into()),
    ];
    for (reason, change) in changes {
        let mut now = key();
        change(&mut now);
        assert_eq!(metered.blockers(&now, false, 2_000), [reason]);
    }

    // Mock evidence exercises the evaluator and approves only the built-in mock.
    for evidence in [Evidence::Mock, Evidence::Offline] {
        let record = record(evidence);
        assert_eq!(record.decision.as_ref().unwrap().verdict, Verdict::Pass);
        assert_eq!(record.blockers(&key(), false, 2_000), ["not_metered"]);
        assert!(record.blockers(&key(), true, 2_000).is_empty());
    }

    // An expired record is still there, with its reason.
    assert_eq!(metered.blockers(&key(), false, 10_000), ["expired"]);
    let kept: Record = serde_json::from_slice(&serde_json::to_vec(&metered).unwrap()).unwrap();
    assert_eq!(kept, metered);
}

/// The verdict of one study and the reasons of the checks that did not pass.
fn judged(change: impl FnOnce(&mut Study)) -> (Verdict, Vec<String>) {
    let mut changed = study(Evidence::Metered);
    change(&mut changed);
    let decision = assess(&plan(), &[changed], &attested());
    let reasons = decision.checks.into_iter().filter_map(|c| c.reason);
    (decision.verdict, reasons.collect())
}

#[test]
fn test_j05_2() {
    use Verdict::{Fail, Inconclusive, Pass};
    let found = |verdict, reason: &str| (verdict, vec![reason.to_owned()]);

    // Equality at every limit passes.
    assert_eq!(judged(|_| {}), (Pass, Vec::new()));
    // A five-point pilot discordance needs 982 families.
    assert_eq!(families_needed(500), 982);

    assert_eq!(
        judged(|s| s.success_change_lower = Some(-210)),
        found(Inconclusive, "quality_uncertain"),
    );
    // 36.47% cheaper and five points worse.
    assert_eq!(
        judged(|s| {
            s.savings_percent = exact(3_647, 100);
            s.savings_lower = Some(3_000);
            s.success_change_points = exact(-5, 1);
            s.success_change_lower = Some(-700);
        }),
        found(Fail, "quality_loss"),
    );
    // A zero baseline or no success gives no saving to prove.
    assert_eq!(
        judged(|s| (s.savings_percent, s.savings_lower) = (None, None)),
        found(Inconclusive, "savings_unknown"),
    );
    assert_eq!(
        judged(|s| s.savings_percent = exact(1_999, 100)),
        found(Fail, "savings_below_target"),
    );
    assert_eq!(
        judged(|s| s.p95_ratio = exact(121, 100)),
        found(Fail, "latency_regression"),
    );
    assert_eq!(
        judged(|s| s.p95_ms = Some(3_001)),
        found(Fail, "latency_over_budget"),
    );
    assert_eq!(
        judged(|s| s.families = 981),
        found(Inconclusive, "too_few_families"),
    );
    assert_eq!(
        judged(|s| s.incomplete = vec!["unknown_charges".into()]),
        found(Inconclusive, "unknown_charges"),
    );
    assert_eq!(
        judged(|s| s.success_interval_degenerate = true),
        found(Inconclusive, "quality_uncertain"),
    );
    // One critical failure fails whatever else is missing.
    let (verdict, reasons) = judged(|s| {
        s.critical_failures = 1;
        s.families = 1;
    });
    assert_eq!(verdict, Fail);
    assert_eq!(reasons, ["critical_failure", "too_few_families"]);

    // A drill nobody attests leaves the whole result open.
    let decision = assess(&plan(), &[study(Evidence::Metered)], &attested()[1..]);
    assert_eq!(decision.verdict, Inconclusive);
}
