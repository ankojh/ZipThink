use zipthink_accounting::{
    Attempts, Basis, Category, Gap, Limits, Measurement, Problem, Query, RateSheet, Receipt,
    SheetError, Tool, Unbounded, UsageV1, reconcile, sum,
};
use zipthink_core::{AttemptId, Measure, policy::Usd};
use zipthink_fixtures::PriceCatalog;

const SYNTHETIC: &str = include_str!("../../../config/prices/synthetic.json");
const ANTHROPIC: &str = include_str!("../../../config/prices/anthropic-2026-12-24.json");
/// 2026-12-25, after both sheets take effect.
const NOW: u64 = 1_798_156_800_000;

fn query(model: &str) -> Query<'_> {
    Query {
        connection: "mock",
        model,
        currency: "USD",
        tier: "standard",
        location: "global",
    }
}

fn micros(n: u64) -> Usd {
    Usd::from_nanos(n * 1_000).unwrap()
}

fn anthropic(json: &str) -> Measurement {
    Measurement::anthropic_messages(json.as_bytes())
}

const SEPARATE: &str = r#"{"input_tokens":100,"cache_read_input_tokens":40,
    "cache_creation_input_tokens":20,"output_tokens":10}"#;
const INCLUSIVE: &str = r#"{"input_tokens":160,"output_tokens":10,"total_tokens":170,
    "input_tokens_details":{"cached_tokens":40,"cache_write_tokens":20},
    "output_tokens_details":{"reasoning_tokens":4}}"#;

#[test]
fn test_c02_1() {
    let separate = anthropic(SEPARATE).usage();
    let inclusive = Measurement::openai_responses(INCLUSIVE.as_bytes()).usage();
    assert_eq!(inclusive.input_tokens, Measure::Measured(100));
    assert_eq!(separate.input_tokens, inclusive.input_tokens);
    assert_eq!(separate.cache_read_tokens, inclusive.cache_read_tokens);
    assert_eq!(separate.cache_write_tokens, inclusive.cache_write_tokens);
    // Reasoning is part of the ten, not added to them.
    assert_eq!(inclusive.output_tokens, Measure::Measured(10));
    assert_eq!(inclusive.reasoning_tokens, Measure::Measured(4));
    assert_eq!(separate.reasoning_tokens, Measure::Absent);

    let over = Measurement::openai_chat(
        br#"{"prompt_tokens":30,"completion_tokens":1,"prompt_tokens_details":{"cached_tokens":40}}"#,
    );
    assert!(over.problems().contains(&Problem::Contradictory));
    assert_eq!(over.usage().input_tokens, Measure::Unknown);
    for (json, problem) in [
        (
            r#"{"input_tokens":1,"new_tokens":5}"#,
            Problem::Unrecognized,
        ),
        (
            r#"{"iterations":[{"type":"compaction"}]}"#,
            Problem::Unrecognized,
        ),
        (r#"{"input_tokens":1.5}"#, Problem::Malformed),
    ] {
        assert!(anthropic(json).problems().contains(&problem), "{json}");
    }
}

#[test]
fn test_c02_2() {
    let sheet = RateSheet::parse(SYNTHETIC).unwrap();
    let price = |json: &str| sheet.price(&query("mock-bracket"), &anthropic(json), NOW);

    // 160 total input is the lower bracket; 161 is the upper, on every item.
    let low = price(r#"{"input_tokens":100,"cache_read_input_tokens":60,"output_tokens":0}"#);
    assert_eq!(low.total, Measure::Measured(micros(260)));
    let high = price(r#"{"input_tokens":101,"cache_read_input_tokens":60,"output_tokens":0}"#);
    assert_eq!(high.total, Measure::Measured(micros(524)));

    let lifetimes = price(
        r#"{"input_tokens":0,"output_tokens":0,"cache_creation_input_tokens":20,
            "cache_creation":{"ephemeral_5m_input_tokens":10,"ephemeral_1h_input_tokens":10}}"#,
    );
    assert_eq!(lifetimes.total, Measure::Measured(micros(70)));

    // A write of unreported lifetime has no rate here: the rest stays known.
    let partial = price(SEPARATE);
    assert_eq!(partial.total, Measure::Unknown);
    assert_eq!(partial.known_amount, micros(290));
    assert!(partial.gaps.contains(&Gap::NoRate(Category::CacheWrite)));
    let unpriced = sheet.price(&query("nobody"), &anthropic(SEPARATE), NOW);
    assert_eq!(unpriced.total, Measure::Unknown);
    assert!(unpriced.gaps.contains(&Gap::NoRow));

    let overlapping = SYNTHETIC.replace("\"input_above\": 160", "\"input_above\": 159");
    assert_eq!(
        RateSheet::parse(&overlapping).unwrap_err(),
        SheetError::Overlap(3, 4)
    );
    RateSheet::parse(ANTHROPIC).unwrap();
}

#[test]
fn test_c02_3() {
    let sheet = RateSheet::parse(SYNTHETIC).unwrap();
    let price = |m: &Measurement| sheet.price(&query("mock-small"), m, NOW);

    let separate = price(&anthropic(SEPARATE));
    assert_eq!(separate.total, Measure::Measured(micros(350)));
    let inclusive = price(&Measurement::openai_responses(INCLUSIVE.as_bytes()));
    assert_eq!(inclusive.total, separate.total);
    let catalog = PriceCatalog::artificial().charge("mock-small", &separate.measurement.usage());
    assert_eq!(catalog, Measure::Estimated(350));

    // A stream: each report replaces the totals, also when one is repeated.
    let attempt = AttemptId::new("att_1").unwrap();
    let start = anthropic(
        r#"{"input_tokens":100,"cache_read_input_tokens":40,
            "cache_creation_input_tokens":20,"output_tokens":1}"#,
    )
    .interim();
    assert_eq!(price(&start).total, Measure::Unknown);
    let mut attempts = Attempts::default();
    attempts.record(&attempt, start);
    for _ in 0..2 {
        attempts.record(&attempt, anthropic(r#"{"output_tokens":10}"#));
        let replayed = price(attempts.get(&attempt).unwrap());
        assert_eq!(replayed.total, separate.total);
    }

    let stored = serde_json::to_string(&separate).unwrap();
    assert_eq!(serde_json::from_str::<UsageV1>(&stored).unwrap(), separate);

    let mut euro = query("mock-euro");
    euro.currency = "EUR";
    let euro = sheet.price(&euro, &anthropic(SEPARATE), NOW);
    let mixed = sum([&separate, &euro]);
    assert_eq!(mixed.combined(), None);
    assert_eq!(mixed.0["USD"].known, micros(350));
    assert_eq!(sum([&separate]).combined(), Some(("USD", micros(350))));
    let receipt = Receipt {
        source_id: "invoice-1".into(),
        currency: "EUR".into(),
        amount: micros(1),
    };
    assert!(reconcile(&separate, receipt).is_none());
    assert_eq!(
        price(&Measurement::missing(Basis::Separate)).total,
        Measure::Unknown
    );
}

/// A reservation below the real charge would let a cap be overspent.
#[test]
fn upper_bound_covers_the_worst_case_or_fails() {
    let sheet = RateSheet::parse(ANTHROPIC).unwrap();
    let mut haiku = query("claude-haiku-5-5");
    haiku.connection = "anthropic-api";
    let limits = Limits {
        max_input_tokens: 100_001,
        max_output_tokens: 1,
        tools: &[(Tool::WebSearch, Some(2))],
    };
    // Upper bracket, 1 h write rate: 100001 * $1 + 1 * $2.50 per MTok, 2 searches.
    let bound = sheet.upper_bound(&haiku, &limits, NOW).unwrap();
    assert_eq!(bound.amount.nanos(), 100_001_000 + 2_500 + 20_000_000);
    // Below the step the dearer lower bracket still counts: 100000 * $0.20.
    let small = Limits {
        max_input_tokens: 100_000,
        max_output_tokens: 0,
        tools: &[],
    };
    let amount = sheet.upper_bound(&haiku, &small, NOW).unwrap().amount;
    assert_eq!(amount.nanos(), 20_000_000);
    // One token at $0.125 per MTok is 125 nanodollars; no fraction is dropped.
    let one = anthropic(
        r#"{"input_tokens":0,"output_tokens":0,
            "cache_creation":{"ephemeral_5m_input_tokens":1}}"#,
    );
    assert_eq!(sheet.price(&haiku, &one, NOW).known_amount.nanos(), 125);

    let unbounded = Limits {
        tools: &[(Tool::WebSearch, None)],
        ..limits
    };
    assert_eq!(
        sheet.upper_bound(&haiku, &unbounded, NOW),
        Err(Unbounded::Tool(Tool::WebSearch))
    );
    let code = Limits {
        tools: &[(Tool::CodeExecution, Some(1))],
        ..limits
    };
    assert!(sheet.upper_bound(&haiku, &code, NOW).is_err());
    // Before the effective date there is no price.
    assert_eq!(sheet.upper_bound(&haiku, &limits, 0), Err(Unbounded::NoRow));
}
