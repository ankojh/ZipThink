use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use zipthink_accounting::{Limits, RateSheet};
use zipthink_core::{
    builtin_registry,
    capability::{Resolution, SupportMode, Transform},
    config::{Connection, InstallationConfig},
    policy::{PartialPolicy, Strategy, compile_policy},
};
use zipthink_planner::*;

const RATES: &str = include_str!("../../../fixtures/planner/choices/rates.json");
const BASE: &str = include_str!("../../../fixtures/planner/choices/base.json");
const AT: u64 = 1_800_000_000_000;

macro_rules! setup {
    ($name:literal) => {
        setup(include_str!(concat!(
            "../../../fixtures/planner/choices/",
            $name,
            ".json"
        )))
    };
}

/// The base with the setup's values over it.
fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                merge(base.entry(key).or_insert(Value::Null), value);
            }
        }
        (base, over) => *base = over.clone(),
    }
}

fn setup(text: &str) -> Value {
    let mut found: Value = serde_json::from_str(BASE).unwrap();
    merge(&mut found, &serde_json::from_str(text).unwrap());
    found
}

fn layer(value: &Value) -> PartialPolicy {
    PartialPolicy::from_json(value.to_string().as_bytes()).unwrap()
}

/// Two mock destinations that list every model; the policy allows one.
fn connections() -> Vec<Connection> {
    let named = |name| {
        format!(
            "  - {{alias: {name}, provider: mock, auth: {{kind: none}}, models: [main, small, big, free, unpriced]}}\n"
        )
    };
    let yaml = format!(
        "version: 1\nproject: fixture\nselected: mock\npolicy: {{version: 1}}\nconnections:\n{}{}",
        named("mock"),
        named("other")
    );
    InstallationConfig::from_yaml(yaml.as_bytes())
        .unwrap()
        .connections
}

fn resolution(mode: &str) -> Resolution {
    let (mode, allowed_ops) = match mode {
        "supported" => (
            SupportMode::Supported,
            BTreeSet::from([Transform::InputEdit, Transform::OutputRender]),
        ),
        "native_only" => (SupportMode::NativeOnly, BTreeSet::new()),
        _ => (SupportMode::Unsupported, BTreeSet::new()),
    };
    Resolution {
        mode,
        allowed_ops,
        reason: zipthink_core::ReasonCode::new("fixture").unwrap(),
        fixture_id: None,
        model: None,
        blocking: None,
    }
}

/// A stage is `role connection model bytes [output tokens]`.
fn estimates(setup: &Value) -> Vec<Estimate> {
    let number = |field: &str| setup[field].as_u64().unwrap_or(0) as usize;
    let routes = setup["routes"].as_array().unwrap();
    let specs: Vec<Vec<Vec<&str>>> = routes
        .iter()
        .map(|route| {
            let stages = route["stages"].as_array().unwrap().iter();
            stages
                .map(|s| s.as_str().unwrap().split(' ').collect())
                .collect()
        })
        .collect();
    let bodies: Vec<Vec<Vec<u8>>> = routes
        .iter()
        .zip(&specs)
        .map(|(route, stages)| {
            let fill = if route["changes_prefix"] == true {
                b'b'
            } else {
                b'a'
            };
            let of = |s: &Vec<&str>| vec![fill; s[3].parse().unwrap()];
            stages.iter().map(of).collect()
        })
        .collect();
    let original = vec![b'a'; number("original_bytes")];
    let prefix = number("prefix_bytes");
    // The rate sheet has its own names for connections, as real ones do.
    let target = |connection, model| Target {
        connection,
        billing: match connection {
            "mock" => "mock-billing",
            _ => "other-billing",
        },
        model,
        tokenizer: "tok-1",
        tier: "standard",
        locations: &["global"],
    };
    let candidates: Vec<Candidate> = routes
        .iter()
        .zip(&specs)
        .zip(&bodies)
        .map(|((route, specs), bodies)| Candidate {
            id: route["id"].as_str().unwrap(),
            strategy: *Strategy::ALL
                .iter()
                .find(|s| route["strategy"] == s.as_str())
                .unwrap(),
            eligible_bytes: 1,
            stages: specs
                .iter()
                .zip(bodies)
                .map(|(spec, body)| {
                    let role = match spec[0] {
                        "compressor" => StageRole::Compressor,
                        "renderer" => StageRole::Renderer,
                        "fallback" => StageRole::Fallback,
                        _ => StageRole::Main,
                    };
                    let output = spec.get(4).map_or(0, |n| n.parse().unwrap());
                    Stage {
                        role,
                        body: Body(body),
                        target: target(spec[1], spec[2]),
                        cached: role == StageRole::Main && prefix > 0,
                        history: History {
                            probability: Some(Probability::CERTAIN),
                            output_tokens: Some(Range::exact(output)),
                            queue_ms: Some(Range::exact(5)),
                            call_ms: Some(Range::exact(100)),
                        },
                        limits: Some(Limits {
                            max_input_tokens: body.len() as u64,
                            max_output_tokens: output,
                            tools: &[],
                        }),
                    }
                })
                .collect(),
        })
        .collect();
    let calibrations: Vec<_> = ["main", "small", "big", "free", "unpriced"]
        .map(|model| Calibration::from_samples(model, "tok-1", &[(100, 100)]).unwrap())
        .into();
    let prices = RateSheet::parse(RATES).unwrap();
    let input = EstimateInput {
        prices: &prices,
        at_ms: AT,
        original: Original {
            body: Body(&original),
            stable_prefix: prefix,
            target: target("mock", setup["request"]["model"].as_str().unwrap()),
            state: match setup["cache"].as_str() {
                Some("warm") => CacheState::Warm,
                Some("unknown") => CacheState::Unknown,
                _ => CacheState::Cold,
            },
            write: WriteTtl::FiveMinutes,
        },
        calibrations: &calibrations,
        counts: &CountCache::default(),
    };
    estimate(&input, &candidates)
}

/// Selects with the routes in the order `order` gives their indexes.
fn choose_in(setup: &Value, order: &[usize]) -> Result<RoutePlan, NoRoute> {
    let none = PartialPolicy::default();
    let installed = layer(&setup["policy"]);
    let policy = compile_policy(&installed, &none, &none, &none).unwrap();
    if let Some(over) = setup.get("override") {
        // The request layer may not widen what the deployment set.
        let refused = policy.restrict(&layer(over)).unwrap_err();
        assert_eq!(refused.reason, "request_widens_permission");
    }
    let estimates = estimates(setup);
    let routes = setup["routes"].as_array().unwrap();
    let resolutions: Vec<Vec<Resolution>> = routes
        .iter()
        .zip(&estimates)
        .map(|(route, e)| {
            let mode = route["resolution"].as_str().unwrap_or("supported");
            vec![resolution(mode); e.stages.len()]
        })
        .collect();
    let registry = builtin_registry().unwrap();
    let request = &setup["request"];
    let text = |field: &str| request[field].as_str().unwrap();
    let snapshot = Snapshot {
        policy: &policy,
        registry: &registry,
        registry_revision: Some("registry-1"),
        connections: &connections(),
        request: RequestFacts {
            model: text("model"),
            data_class: "general",
            stream: request["stream"] == true,
            delivery: match text("delivery") {
                "buffered" => Delivery::Buffered,
                _ => Delivery::Immediate,
            },
            output: match text("output") {
                "text" => OutputContract::Text,
                "record" => OutputContract::Record,
                _ => OutputContract::Native,
            },
            recipient_authorized: request["recipient_authorized"] == true,
        },
        purpose: Purpose::Live,
        bypass: setup["bypass"] == true,
        adaptive_disabled: false,
    };
    let routes: Vec<Route> = order
        .iter()
        .map(|&i| Route {
            estimate: &estimates[i],
            resolutions: &resolutions[i],
            approval: (routes[i]["approved"] != false).then_some(Approval {
                revision: "gate-1",
                policy_revision: policy.revision(),
            }),
        })
        .collect();
    select(&snapshot, &routes)
}

fn choose(setup: &Value) -> Result<RoutePlan, NoRoute> {
    let count = setup["routes"].as_array().unwrap().len();
    choose_in(setup, &(0..count).collect::<Vec<_>>())
}

/// The setup's `expect` block against the decision.
fn check(setup: &Value) {
    let expect = &setup["expect"];
    let found = choose(setup);
    let (rejected, shown) = match &found {
        Ok(plan) => {
            assert_eq!(expect["selected"], plan.selected.id.as_str(), "{setup}");
            assert_eq!(expect["primary"], json!(plan.primary_reason), "{setup}");
            let fallbacks: Vec<_> = plan.allowed_fallbacks.iter().map(|f| &f.id).collect();
            let wanted = expect.get("fallbacks").cloned().unwrap_or(json!([]));
            assert_eq!(wanted, json!(fallbacks), "{setup}");
            (&plan.rejected, json!(plan))
        }
        Err(none) => {
            assert_eq!(expect["no_route"], json!(none.kind), "{setup}");
            (&none.rejected, json!(none))
        }
    };
    let reasons: BTreeMap<_, _> = rejected.iter().map(|r| (&r.id, &r.reasons)).collect();
    assert_eq!(expect["rejected"], json!(reasons), "{setup}");
    // No request body reaches an explanation.
    assert!(!shown.to_string().contains("aaaa"));
}

#[test]
fn test_g02_1() {
    check(&setup!("restricted_helper"));
    check(&setup!("unapproved_recipient"));
    check(&setup!("immediate_stream"));
    check(&setup!("blocked_direct"));
    check(&setup!("unsupported_tool"));
    check(&setup!("unapproved_renderer"));
}

#[test]
fn test_g02_2() {
    let mut pair = setup(
        r#"{"original_bytes": 100, "routes": [
            {"id": "direct", "strategy": "direct", "stages": ["main mock main 100"]},
            {"id": "at-86", "strategy": "input", "stages": ["main mock main 86"]},
            {"id": "at-85", "strategy": "input", "stages": ["main mock main 85"]},
            {"id": "a-85-helped", "strategy": "input",
             "stages": ["compressor mock small 1", "main mock main 84"]}
        ]}"#,
    );
    let first = choose(&pair).unwrap();
    assert_eq!(first.selected.id, "at-85");
    assert_eq!(first.expected_benefit.unwrap().fraction.to_string(), "0.15");
    let under = first.rejected.iter().find(|r| r.id == "at-86").unwrap();
    assert_eq!(
        under.reasons,
        [RouteReason::SavingsBelowMinimum].into_iter().collect()
    );
    // 20 shuffles, from a fixed generator.
    let mut seed = 7usize;
    let mut order = [0, 1, 2, 3];
    for _ in 0..20 {
        for i in (1..order.len()).rev() {
            seed = (seed * 75 + 74) % 65_537;
            order.swap(i, seed % (i + 1));
        }
        assert_eq!(choose_in(&pair, &order).unwrap(), first);
    }

    // A fixed choice runs without a benefit, but not without approval.
    pair["policy"]["strategy"] = "input".into();
    pair["routes"] = json!([pair["routes"][0], pair["routes"][1]]);
    let fixed = choose(&pair).unwrap();
    assert_eq!(fixed.selected.id, "at-86");
    assert_eq!(fixed.primary_reason, PrimaryReason::FixedChoice);
    pair["routes"][1]["approved"] = false.into();
    let fixed = choose(&pair).unwrap();
    assert_eq!(fixed.selected.id, "direct");
    assert_eq!(fixed.primary_reason, PrimaryReason::FixedChoiceUnavailable);

    // Nothing beats a free or an unknown baseline.
    let free = setup(
        r#"{"original_bytes": 100, "request": {"model": "free"}, "routes": [
            {"id": "direct", "strategy": "direct", "stages": ["main mock free 100"]},
            {"id": "input", "strategy": "input", "stages": ["main mock free 10"]}
        ]}"#,
    );
    let plan = choose(&free).unwrap();
    assert_eq!(plan.selected.id, "direct");
    assert_eq!(plan.primary_reason, PrimaryReason::BaselineFree);
    // An unknown cache is not read as cold, however much cheaper that looks.
    let unknown = setup(
        r#"{"original_bytes": 100, "prefix_bytes": 80, "cache": "unknown", "routes": [
            {"id": "direct", "strategy": "direct", "stages": ["main mock main 100"]},
            {"id": "input", "strategy": "input", "stages": ["main mock main 85"]}
        ]}"#,
    );
    let plan = choose(&unknown).unwrap();
    assert_eq!(plan.selected.id, "direct");
    assert_eq!(plan.primary_reason, PrimaryReason::BaselineUnknown);
}

#[test]
fn test_g02_3() {
    let warm = setup!("warm_short_prompt");
    check(&warm);
    assert!(
        choose(&warm)
            .unwrap()
            .primary_reason
            .text()
            .contains("cached")
    );
    check(&setup!("long_log"));
    check(&setup!("expensive_answer"));
    check(&setup!("missing_price"));
    check(&setup!("conflicting_override"));

    let plan = choose(&setup!("long_log")).unwrap();
    assert_eq!(plan.policy_revision.len(), "sha256:".len() + 64);
    assert_eq!(plan.rate_version, "choices-fixture-1");
    assert_eq!(plan.registry_revision.as_deref(), Some("registry-1"));
    assert_eq!(plan.approval_revision.as_deref(), Some("gate-1"));
    assert_eq!(plan.selected.calls[0].model, "main");

    // A cap below every bound stops the request before anything is sent.
    let mut poor = setup!("long_log");
    poor["policy"]["limits"]["max_spend_usd"] = "0.000000100".into();
    let none = choose(&poor).unwrap_err();
    assert_eq!(none.kind, NoRouteKind::Limit);
    for route in &none.rejected {
        assert!(route.reasons.contains(&RouteReason::OverSpendLimit));
    }
}
