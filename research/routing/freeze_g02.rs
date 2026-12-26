//! Freezes G02's real decisions for the R02 routing study. It lives outside the
//! Cargo workspace so the normal build never compiles it. To refresh
//! fixtures/research/routing/g02.json, from the repository root:
//!
//! 1. cp research/routing/freeze_g02.rs crates/planner/tests/zz_freeze_r02.rs
//! 2. R02_OUT="$PWD/target/r02-decisions.json" cargo test --locked -p zipthink-planner --test zz_freeze_r02
//! 3. rm crates/planner/tests/zz_freeze_r02.rs
//! 4. python3 research/routing/dataset.py target/r02-decisions.json
//! 5. python3 research/routing/make_fixtures.py   (outcomes follow the decisions)
//! 6. python3 research/routing/evaluate.py > research/reports/test-learned-routing-against-fixed-rules.md

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use zipthink_accounting::{Limits, RateSheet};
use zipthink_core::{
    builtin_registry,
    capability::{Resolution, SupportMode, Transform},
    config::InstallationConfig,
    policy::{PartialPolicy, Strategy, compile_policy},
};
use zipthink_planner::*;

const RATES: &str = include_str!("../../../fixtures/research/routing/rates.json");
const CASES: &str = include_str!("../../../fixtures/research/routing/cases.json");
const AT: u64 = 1_800_000_000_000;

/// (role, connection, model, body bytes, output tokens)
type Spec = (StageRole, &'static str, &'static str, usize, u64);

#[test]
fn freeze() {
    use StageRole::{Compressor, Main, Renderer};
    let yaml = "version: 1\nproject: fixture\nselected: mock\npolicy: {version: 1}\nconnections:\n  - {alias: mock, provider: mock, auth: {kind: none}, models: [main, small]}\n  - {alias: other, provider: mock, auth: {kind: none}, models: [main, small]}\n";
    let connections = InstallationConfig::from_yaml(yaml.as_bytes())
        .unwrap()
        .connections;
    let registry = builtin_registry().unwrap();
    let prices = RateSheet::parse(RATES).unwrap();
    let calibrations: Vec<_> = ["main", "small"]
        .map(|m| Calibration::from_samples(m, "tok-1", &[(400, 100)]).unwrap())
        .into();
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let mut out = BTreeMap::new();
    for case in cases["cases"].as_array().unwrap() {
        let f = &case["features"];
        let n = f["input_bytes"].as_u64().unwrap() as usize;
        let text = |k: &str| f[k].as_str().unwrap();
        let layer = json!({"version": 1, "mode": "compare", "strategy": "adaptive",
            "models": {"main": "requested", "compressor": "small", "renderer": "small", "allowed": ["main", "small"]},
            "output": {"audience": "human", "streaming": "buffered"},
            "limits": {"max_extra_calls": 3, "max_spend_usd": case["max_spend_usd"]},
            "privacy": {"allowed_connections": ["mock"]}});
        let none = PartialPolicy::default();
        let installed = PartialPolicy::from_json(layer.to_string().as_bytes()).unwrap();
        let policy = compile_policy(&installed, &none, &none, &none).unwrap();
        let small = n * 2 / 5;
        let routes: Vec<(&str, Strategy, Vec<Spec>)> = vec![
            (
                "direct",
                Strategy::Direct,
                vec![(Main, "mock", "main", n, 900)],
            ),
            (
                "input",
                Strategy::Input,
                vec![
                    (Compressor, "mock", "small", n, 300),
                    (Main, "mock", "main", small, 900),
                ],
            ),
            (
                "output",
                Strategy::Output,
                vec![
                    (Main, "mock", "main", n, 200),
                    (Renderer, "mock", "small", 800, 700),
                ],
            ),
            (
                "both",
                Strategy::Both,
                vec![
                    (Compressor, "mock", "small", n, 300),
                    (Main, "mock", "main", small, 200),
                    (Renderer, "mock", "small", 800, 700),
                ],
            ),
            // A helper on a destination the policy does not allow.
            (
                "outsider",
                Strategy::Input,
                vec![
                    (Compressor, "other", "small", n, 300),
                    (Main, "mock", "main", small, 900),
                ],
            ),
        ];
        let bodies: Vec<Vec<Vec<u8>>> = routes
            .iter()
            .map(|r| r.2.iter().map(|s| vec![b'a'; s.3]).collect())
            .collect();
        let target = |connection: &'static str, model: &'static str| Target {
            connection,
            billing: if connection == "mock" {
                "mock-billing"
            } else {
                "other-billing"
            },
            model,
            tokenizer: "tok-1",
            tier: "standard",
            locations: &["global"],
        };
        let candidates: Vec<Candidate> = routes
            .iter()
            .zip(&bodies)
            .map(|((id, strategy, specs), bodies)| Candidate {
                id,
                strategy: *strategy,
                eligible_bytes: n as u64,
                stages: specs
                    .iter()
                    .zip(bodies)
                    .map(|(s, body)| Stage {
                        role: s.0,
                        body: Body(body),
                        target: target(s.1, s.2),
                        cached: false,
                        history: History {
                            probability: Some(Probability::CERTAIN),
                            output_tokens: Some(Range::exact(s.4)),
                            queue_ms: Some(Range::exact(5)),
                            call_ms: Some(Range::exact(400 + s.4)),
                        },
                        limits: Some(Limits {
                            max_input_tokens: body.len() as u64,
                            max_output_tokens: s.4,
                            tools: &[],
                        }),
                    })
                    .collect(),
            })
            .collect();
        let original = vec![b'a'; n];
        let estimates = estimate(
            &EstimateInput {
                prices: &prices,
                at_ms: AT,
                original: Original {
                    body: Body(&original),
                    stable_prefix: 0,
                    target: target("mock", "main"),
                    state: CacheState::Cold,
                    write: WriteTtl::FiveMinutes,
                },
                calibrations: &calibrations,
                counts: &CountCache::default(),
            },
            &candidates,
        );
        let resolutions: Vec<Vec<Resolution>> = estimates
            .iter()
            .map(|e| {
                vec![
                    Resolution {
                        mode: SupportMode::Supported,
                        allowed_ops: BTreeSet::from([
                            Transform::InputEdit,
                            Transform::OutputRender
                        ]),
                        reason: zipthink_core::ReasonCode::new("fixture").unwrap(),
                        fixture_id: None,
                        model: None,
                        blocking: None,
                    };
                    e.stages.len()
                ]
            })
            .collect();
        let snapshot = Snapshot {
            policy: &policy,
            registry: &registry,
            registry_revision: Some("registry-1"),
            connections: &connections,
            request: RequestFacts {
                model: text("main_model"),
                data_class: text("data_class"),
                stream: f["stream"] == true,
                delivery: if text("delivery") == "buffered" {
                    Delivery::Buffered
                } else {
                    Delivery::Immediate
                },
                output: if text("output_contract") == "text" {
                    OutputContract::Text
                } else {
                    OutputContract::Native
                },
                recipient_authorized: false,
            },
            purpose: Purpose::Comparison,
            bypass: false,
            adaptive_disabled: false,
        };
        let offered: Vec<Route> = estimates
            .iter()
            .zip(&resolutions)
            .map(|(e, r)| Route {
                estimate: e,
                resolutions: r,
                approval: None,
            })
            .collect();
        let (selected, primary, rejected) = match select(&snapshot, &offered) {
            Ok(plan) => (
                json!(plan.selected.id),
                json!(plan.primary_reason),
                plan.rejected,
            ),
            Err(no) => (Value::Null, json!(no.kind), no.rejected),
        };
        // Allowed is what passed every hard limit: nothing but preferences held it back.
        let allowed: Vec<&str> = routes
            .iter()
            .map(|r| r.0)
            .filter(|id| {
                rejected.iter().find(|r| r.id == *id).is_none_or(|r| {
                    r.reasons
                        .iter()
                        .all(|x| x.kind() == RouteReasonKind::Preference)
                })
            })
            .collect();
        let costs: BTreeMap<&str, Value> = estimates
            .iter()
            .map(|e| (e.id.as_str(), json!(e.expected.map(|c| c.high.nanos()))))
            .collect();
        let refused: BTreeMap<&String, Value> =
            rejected.iter().map(|r| (&r.id, json!(r.reasons))).collect();
        out.insert(case["id"].as_str().unwrap().to_owned(), json!({"selected": selected, "primary_reason": primary, "allowed": allowed, "estimated_cost_nanos": costs, "rejected": refused, "rate_version": estimates[0].rate_version}));
    }
    std::fs::write(
        std::env::var("R02_OUT").unwrap(),
        serde_json::to_string(&out).unwrap(),
    )
    .unwrap();
}
