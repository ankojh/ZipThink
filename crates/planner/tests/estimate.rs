use serde_json::Value;
use zipthink_accounting::{Limits, RateSheet};
use zipthink_core::policy::{Strategy, Usd};
use zipthink_planner::*;

const RATES: &str = include_str!("../../../fixtures/planner/rates.json");
const CASES: &str = include_str!("../../../fixtures/planner/cases.json");
const AT: u64 = 1_800_000_000_000;

fn target(model: &str) -> Target<'_> {
    Target {
        connection: "mock",
        billing: "mock",
        model,
        tokenizer: "tok-1",
        tier: "standard",
        locations: &["global"],
    }
}

/// A call that always runs, answers nothing and is bounded at one token a byte.
fn stage<'a>(role: StageRole, body: &'a [u8], model: &'a str) -> Stage<'a> {
    Stage {
        role,
        body: Body(body),
        target: target(model),
        cached: false,
        history: History {
            probability: Some(Probability::CERTAIN),
            output_tokens: Some(Range::exact(0)),
            queue_ms: Some(Range::exact(5)),
            call_ms: Some(Range::exact(100)),
        },
        limits: Some(Limits {
            max_input_tokens: body.len() as u64,
            max_output_tokens: 0,
            tools: &[],
        }),
    }
}

fn candidate(stages: Vec<Stage<'_>>) -> Candidate<'_> {
    Candidate {
        id: "route",
        strategy: Strategy::Input,
        eligible_bytes: 0,
        stages,
    }
}

fn original<'a>(body: &'a [u8], prefix: usize, model: &'a str, state: CacheState) -> Original<'a> {
    Original {
        body: Body(body),
        stable_prefix: prefix,
        target: target(model),
        state,
        write: WriteTtl::FiveMinutes,
    }
}

fn run(original: Original, counts: &CountCache, candidates: &[Candidate]) -> Vec<Estimate> {
    let prices = RateSheet::parse(RATES).unwrap();
    // One token a byte for these models, so units are easy to read.
    let calibrations: Vec<_> = ["cached", "flat", "dear-renderer"]
        .map(|model| Calibration::from_samples(model, "tok-1", &[(100, 100)]).unwrap())
        .into();
    let input = EstimateInput {
        prices: &prices,
        at_ms: AT,
        original,
        calibrations: &calibrations,
        counts,
    };
    estimate(&input, candidates)
}

fn usd(nanos: u64) -> Usd {
    Usd::from_nanos(nanos).unwrap()
}

fn cost(low: u64, high: u64) -> Option<ExpectedCost> {
    Some(ExpectedCost {
        low: usd(low),
        high: usd(high),
    })
}

fn text<'a>(cases: &'a Value, case: &str, field: &str) -> &'a [u8] {
    cases[case][field].as_str().unwrap().as_bytes()
}

#[test]
fn test_g01_1_serialized_size_and_tokenizer_revision() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let base = text(&cases, "short_input", "original");
    let short = text(&cases, "short_input", "short");
    let wrapped = text(&cases, "short_input", "wrapped");
    let found = run(
        original(base, 0, "flat", CacheState::Cold),
        &CountCache::default(),
        &[
            candidate(vec![stage(StageRole::Main, short, "flat")]),
            candidate(vec![stage(StageRole::Main, wrapped, "flat")]),
        ],
    );
    assert_eq!(
        found[0].saved_input_tokens,
        (base.len() - short.len()) as u64
    );
    assert_eq!(found[1].saved_input_tokens, 0);
    assert!(found[1].reasons.contains(&Reason::LargerThanOriginal));
    assert_eq!(found[1].stages[0].input.bytes, wrapped.len() as u64);
    assert_eq!(
        found[1].expected,
        cost(wrapped.len() as u64, wrapped.len() as u64)
    );

    // A count recorded for these bytes holds only for that model and revision.
    let same = text(&cases, "two_tokenizers", "text");
    let samples = |name: &str| -> Vec<(u64, u64)> {
        serde_json::from_value(cases["two_tokenizers"][name].clone()).unwrap()
    };
    let mut counts = CountCache::default();
    counts.record(CountKey::new(same, "flat", "tok-1"), 7);
    let calibrations = [
        Calibration::from_samples("flat", "tok-1", &samples("samples_a")).unwrap(),
        Calibration::from_samples("flat", "tok-2", &samples("samples_b")).unwrap(),
    ];
    let prices = RateSheet::parse(RATES).unwrap();
    let count = |tokenizer: &str, counts: &CountCache, calibrations: &[Calibration]| {
        let mut main = stage(StageRole::Main, same, "flat");
        main.target.tokenizer = tokenizer;
        let input = EstimateInput {
            prices: &prices,
            at_ms: AT,
            original: original(same, 0, "flat", CacheState::Cold),
            calibrations,
            counts,
        };
        let found = estimate(&input, &[candidate(vec![main])]).remove(0);
        (found.stages[0].input, found.confidence, found.reasons)
    };
    let (recorded, ..) = count("tok-1", &counts, &calibrations);
    assert_eq!(
        (recorded.method, recorded.tokens),
        (TokenMethod::RecordedCount, Range::exact(7))
    );
    let (other, ..) = count("tok-2", &counts, &calibrations);
    assert_eq!(
        (other.method, other.tokens),
        (TokenMethod::CalibratedBytes, Range::exact(20))
    );
    let (first, ..) = count("tok-1", &CountCache::default(), &calibrations);
    assert_eq!(first.tokens, Range::new(10, 12));
    let (stale, confidence, reasons) = count("tok-3", &counts, &calibrations);
    assert_eq!(stale.method, TokenMethod::UncalibratedBytes);
    assert_eq!(stale.tokens, Range::new(5, 40));
    assert_eq!(confidence, Confidence::Low);
    assert!(reasons.contains(&Reason::StaleCalibration));

    // An unobserved output length spans nothing to the enforced maximum.
    let uncertain = &cases["uncertain_output"];
    let number = |field: &str| uncertain[field].as_u64().unwrap();
    let mut long = stage(StageRole::Main, short, "flat");
    long.limits.as_mut().unwrap().max_output_tokens = number("max_output_tokens");
    long.history.output_tokens = Some(Range::new(number("low"), number("high")));
    let mut unseen = long;
    unseen.history.output_tokens = None;
    let found = run(
        original(base, 0, "flat", CacheState::Cold),
        &CountCache::default(),
        &[candidate(vec![long]), candidate(vec![unseen])],
    );
    let bytes = short.len() as u64;
    assert_eq!(found[0].expected, cost(bytes + 5, bytes + 200));
    assert_eq!(found[1].expected, cost(bytes, bytes + 200));
    assert!(found[1].reasons.contains(&Reason::OutputHistoryMissing));

    // Nothing here can send: the crate has no way to reach a provider.
    let manifest = include_str!("../Cargo.toml");
    for sender in [
        "providers",
        "runtime",
        "server",
        "reqwest",
        "hyper",
        "tokio",
    ] {
        let named = manifest.lines().any(|line| {
            let name = line.split('=').next().unwrap().trim();
            name.trim_start_matches("zipthink-") == sender
        });
        assert!(!named, "{sender}");
    }
    // Debug output of an input holds no request text.
    let shown = format!("{:?}", stage(StageRole::Main, base, "flat"));
    assert!(!shown.contains("evidence") && !shown.contains("101, 118"));
}

#[test]
fn test_g01_2_retry_cost_and_cache_scenarios() {
    let bytes = [b'a'; 100];
    let direct = candidate(vec![stage(StageRole::Main, &bytes, "flat")]);
    let mut retry = stage(StageRole::Retry, &bytes[..40], "flat");
    retry.history.probability = Probability::ppm(250_000);
    let tried = candidate(vec![stage(StageRole::Main, &bytes[..60], "flat"), retry]);
    let found = run(
        original(&bytes, 0, "flat", CacheState::Cold),
        &CountCache::default(),
        &[direct, tried],
    );
    assert_eq!(found[0].expected, cost(100, 100));
    assert_eq!(found[1].expected, cost(70, 70));
    assert_eq!(found[1].exposure.amount(), Some(usd(100)));
    assert_eq!(found[1].latency_ms, Some(Range::new(105, 210)));

    let cases: Value = serde_json::from_str(CASES).unwrap();
    let body = text(&cases, "stable_prefix", "original");
    let prefix = cases["stable_prefix"]["prefix_bytes"].as_u64().unwrap() as usize;
    let changed = text(&cases, "invalidated_prefix", "proposal");
    let cached = |body| {
        let mut main = stage(StageRole::Main, body, "cached");
        main.cached = true;
        candidate(vec![main])
    };
    let routes = [cached(body), cached(changed)];
    let at = |state| {
        run(
            original(body, prefix, "cached", state),
            &CountCache::default(),
            &routes,
        )
    };
    let (cold, warm) = (at(CacheState::Cold), at(CacheState::Warm));
    // The changed proposal is smaller, and dearer once it loses a warm prefix.
    assert!(changed.len() < body.len());
    assert!(cold[1].expected.unwrap().high < cold[0].expected.unwrap().low);
    assert!(warm[0].expected.unwrap().high < warm[1].expected.unwrap().low);
    assert!(warm[1].reasons.contains(&Reason::PrefixChanged));
    assert!(!warm[1].stages[0].prefix.unwrap().reusable);
    assert_eq!(warm[1].stages[0].prefix.unwrap().common, 8);
    assert_eq!(warm[1].warm, warm[1].cold);

    // A dear helper is charged in full and bounded in full.
    let spoken = text(&cases, "expensive_renderer", "body");
    let output = cases["expensive_renderer"]["output_tokens"]
        .as_u64()
        .unwrap();
    let mut renderer = stage(StageRole::Renderer, spoken, "dear-renderer");
    renderer.history.output_tokens = Some(Range::exact(output));
    renderer.limits.as_mut().unwrap().max_output_tokens = output;
    let found = run(
        original(&bytes, 0, "flat", CacheState::Cold),
        &CountCache::default(),
        &[candidate(vec![
            stage(StageRole::Main, &bytes[..60], "flat"),
            renderer,
        ])],
    );
    let helper = 10 * spoken.len() as u64 + 50 * output;
    assert_eq!(found[0].expected, cost(60 + helper, 60 + helper));
    assert_eq!(found[0].exposure.amount(), Some(usd(60 + helper)));
}

#[test]
fn test_g01_3_unknown_cache_bounds_and_missing_price() {
    let bytes = [b'a'; 70];
    let mut main = stage(StageRole::Main, &bytes, "cached");
    main.cached = true;
    let unknown = stage(StageRole::Main, &bytes, "not-on-the-sheet");
    let mut unbounded = main;
    unbounded.limits = None;
    let found = run(
        original(&bytes, 40, "cached", CacheState::Unknown),
        &CountCache::default(),
        &[
            candidate(vec![main]),
            candidate(vec![unknown]),
            candidate(vec![unbounded]),
            candidate(vec![]),
        ],
    );
    let spans = &found[0];
    assert_eq!(spans.warm, cost(40, 40));
    assert_eq!(spans.cold, cost(90, 90));
    assert_eq!(spans.expected, cost(40, 90));
    assert_eq!(spans.confidence, Confidence::Low);
    assert!(spans.reasons.contains(&Reason::CacheStateUnknown));
    // Only the exposure meets a cap, however cheap the warm case looks.
    assert!(!spans.exposure.approves(usd(50)));
    assert_eq!(spans.exposure.amount(), Some(usd(105)));
    assert!(spans.exposure.approves(usd(105)));

    // The total is recorded and the split is not: a warm prefix of 5 to 40
    // tokens (one in eight bytes at least) and an answer of 0 to 20 are independent.
    let mut counts = CountCache::default();
    counts.record(CountKey::new(&bytes, "cached", "tok-9"), 70);
    let mut split = main;
    split.target.tokenizer = "tok-9";
    split.history.output_tokens = Some(Range::new(0, 20));
    split.limits.as_mut().unwrap().max_output_tokens = 20;
    let mut asked = original(&bytes, 40, "cached", CacheState::Warm);
    asked.target.tokenizer = "tok-9";
    let recorded = run(asked, &counts, &[candidate(vec![split])]).remove(0);
    assert_eq!(recorded.expected, cost(40, 87));
    assert_eq!(recorded.confidence, Confidence::Low);

    let missing = &found[1];
    assert_eq!((missing.expected, missing.exposure.amount()), (None, None));
    assert!(missing.reasons.contains(&Reason::PriceMissing));
    let largest = usd(i64::MAX as u64);
    for route in &found[1..] {
        assert!(!route.exposure.approves(largest));
    }
    assert!(found[2].reasons.contains(&Reason::Unbounded));
    assert_eq!(found[3].expected, None);
}
