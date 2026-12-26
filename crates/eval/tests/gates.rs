//! J05: what may approve an optimized route.

use zipthink_eval::{
    cases::TaskProfile,
    gates::{Attestation, DRILLS, EvidenceKey, Record, SamplePlan, Study, Verdict, assess},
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
