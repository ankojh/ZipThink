use zipthink_accounting::{
    Attempts, Basis, Category, Counters, Gap, Limits, Measurement, Problem, Query, RateSheet,
    Receipt, SheetError, Tool, Unbounded, UsageV1, reconcile, sum,
};
use zipthink_core::{AttemptId, Measure, policy::Usd};
use zipthink_fixtures::PriceCatalog;

const SYNTHETIC: &str = include_str!("../../../config/prices/synthetic.json");
const OPENAI: &str = include_str!("../../../config/prices/openai-2026-12-25.json");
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

fn responses(json: &str) -> Measurement {
    Measurement::openai_responses(json.as_bytes())
}

/// The counts of [`INCLUSIVE`], with cached input counted apart.
fn separate() -> Measurement {
    Measurement::estimate(Counters {
        input: Some(100),
        cache_read: Some(40),
        cache_write: Some(20),
        output: Some(10),
        ..Counters::default()
    })
}

const INCLUSIVE: &str = r#"{"input_tokens":160,"output_tokens":10,"total_tokens":170,
    "input_tokens_details":{"cached_tokens":40,"cache_write_tokens":20},
    "output_tokens_details":{"reasoning_tokens":4}}"#;

#[test]
fn test_c02_1() {
    let inclusive = responses(INCLUSIVE).usage();
    assert_eq!(inclusive.input_tokens, Measure::Measured(100));
    assert_eq!(inclusive.cache_read_tokens, Measure::Measured(40));
    assert_eq!(inclusive.cache_write_tokens, Measure::Measured(20));
    // Reasoning is part of the ten, not added to them.
    assert_eq!(inclusive.output_tokens, Measure::Measured(10));
    assert_eq!(inclusive.reasoning_tokens, Measure::Measured(4));
    let chat = Measurement::openai_chat(
        br#"{"prompt_tokens":160,"completion_tokens":10,"total_tokens":170,
            "prompt_tokens_details":{"cached_tokens":40,"cache_write_tokens":20}}"#,
    )
    .usage();
    assert_eq!(chat.input_tokens, inclusive.input_tokens);
    assert_eq!(chat.cache_read_tokens, inclusive.cache_read_tokens);
    assert_eq!(chat.cache_write_tokens, inclusive.cache_write_tokens);
    assert_eq!(chat.reasoning_tokens, Measure::Absent);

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
            r#"{"input_tokens_details":{"audio_tokens":3}}"#,
            Problem::Unrecognized,
        ),
        (r#"{"input_tokens":1.5}"#, Problem::Malformed),
    ] {
        assert!(responses(json).problems().contains(&problem), "{json}");
    }
}

#[test]
fn test_c02_2() {
    let sheet = RateSheet::parse(SYNTHETIC).unwrap();
    let price = |json: &str| sheet.price(&query("mock-bracket"), &responses(json), NOW);

    // 160 total input is the lower bracket; 161 is the upper, on every item.
    let low = price(
        r#"{"input_tokens":160,"input_tokens_details":{"cached_tokens":60},"output_tokens":0}"#,
    );
    assert_eq!(low.total, Measure::Measured(micros(260)));
    let high = price(
        r#"{"input_tokens":161,"input_tokens_details":{"cached_tokens":60},"output_tokens":0}"#,
    );
    assert_eq!(high.total, Measure::Measured(micros(524)));

    let lifetimes = Measurement::estimate(Counters {
        input: Some(0),
        output: Some(0),
        cache_write: Some(20),
        cache_write_5m: Some(10),
        cache_write_1h: Some(10),
        ..Counters::default()
    });
    let lifetimes = sheet.price(&query("mock-bracket"), &lifetimes, NOW);
    assert_eq!(lifetimes.total, Measure::Estimated(micros(70)));

    // A write of unreported lifetime has no rate here: the rest stays known.
    let partial = price(INCLUSIVE);
    assert_eq!(partial.total, Measure::Unknown);
    assert_eq!(partial.known_amount, micros(290));
    assert!(partial.gaps.contains(&Gap::NoRate(Category::CacheWrite)));
    let unpriced = sheet.price(&query("nobody"), &responses(INCLUSIVE), NOW);
    assert_eq!(unpriced.total, Measure::Unknown);
    assert!(unpriced.gaps.contains(&Gap::NoRow));

    let overlapping = SYNTHETIC.replace("\"input_above\": 160", "\"input_above\": 159");
    assert_eq!(
        RateSheet::parse(&overlapping).unwrap_err(),
        SheetError::Overlap(3, 4)
    );
    RateSheet::parse(OPENAI).unwrap();
}

#[test]
fn test_c02_3() {
    let sheet = RateSheet::parse(SYNTHETIC).unwrap();
    let price = |m: &Measurement| sheet.price(&query("mock-small"), m, NOW);

    let charge = price(&responses(INCLUSIVE));
    assert_eq!(charge.total, Measure::Measured(micros(350)));
    assert_eq!(price(&separate()).total, Measure::Estimated(micros(350)));
    let catalog = PriceCatalog::artificial().charge("mock-small", &charge.measurement.usage());
    assert_eq!(catalog, Measure::Estimated(350));

    // A stream: each report replaces the totals, also when one is repeated.
    let attempt = AttemptId::new("att_1").unwrap();
    let start = responses(
        r#"{"input_tokens":160,"output_tokens":1,
            "input_tokens_details":{"cached_tokens":40,"cache_write_tokens":20}}"#,
    )
    .interim();
    assert_eq!(price(&start).total, Measure::Unknown);
    let mut attempts = Attempts::default();
    attempts.record(&attempt, start);
    for _ in 0..2 {
        attempts.record(&attempt, responses(r#"{"output_tokens":10}"#));
        let replayed = price(attempts.get(&attempt).unwrap());
        assert_eq!(replayed.total, charge.total);
    }

    let stored = serde_json::to_string(&charge).unwrap();
    assert_eq!(serde_json::from_str::<UsageV1>(&stored).unwrap(), charge);

    let mut euro = query("mock-euro");
    euro.currency = "EUR";
    let euro = sheet.price(&euro, &responses(INCLUSIVE), NOW);
    let mixed = sum([&charge, &euro]);
    assert_eq!(mixed.combined(), None);
    assert_eq!(mixed.0["USD"].known, micros(350));
    assert_eq!(sum([&charge]).combined(), Some(("USD", micros(350))));
    let receipt = Receipt {
        source_id: "invoice-1".into(),
        currency: "EUR".into(),
        amount: micros(1),
    };
    assert!(reconcile(&charge, receipt).is_none());
    assert_eq!(
        price(&Measurement::missing(Basis::Inclusive)).total,
        Measure::Unknown
    );
}

/// A reservation below the real charge would let a cap be overspent.
#[test]
fn upper_bound_covers_the_worst_case_or_fails() {
    let sheet = RateSheet::parse(OPENAI).unwrap();
    let mut luna = query("gpt-6-luna");
    luna.connection = "openai-api";
    let limits = Limits {
        max_input_tokens: 272_001,
        max_output_tokens: 1,
        tools: &[],
    };
    // Upper bracket at the write rate: 272001 * $0.25 + 1 * $0.75 per MTok.
    let bound = sheet.upper_bound(&luna, &limits, NOW).unwrap();
    assert_eq!(bound.amount.nanos(), 272_001 * 250 + 750);
    // Up to the step the lower bracket holds: 272000 * $0.125.
    let small = Limits {
        max_input_tokens: 272_000,
        max_output_tokens: 0,
        tools: &[],
    };
    let amount = sheet.upper_bound(&luna, &small, NOW).unwrap().amount;
    assert_eq!(amount.nanos(), 34_000_000);
    // One written token at $0.125 per MTok is 125 nanodollars; no fraction is
    // dropped.
    let one = responses(
        r#"{"input_tokens":1,"output_tokens":0,
            "input_tokens_details":{"cache_write_tokens":1}}"#,
    );
    assert_eq!(sheet.price(&luna, &one, NOW).known_amount.nanos(), 125);

    // A dearer lower bracket still counts above the step.
    let falling = SYNTHETIC
        .replace(
            r#""per_mtok": {"input": "4", "cache_read": "2", "cache_write_5m": "6", "cache_write_1h": "8""#,
            r#""per_thousand": {"web_search": "10"}, "per_mtok": {"input": "1", "cache_read": "1", "cache_write_5m": "1", "cache_write_1h": "1""#,
        )
        .replace(
            r#""input_up_to": 160,"#,
            r#""input_up_to": 160, "per_thousand": {"web_search": "10"},"#,
        );
    let falling = RateSheet::parse(&falling).unwrap();
    let bracket = query("mock-bracket");
    let search = |uses| Limits {
        max_input_tokens: 161,
        max_output_tokens: 0,
        tools: match uses {
            true => &[(Tool::WebSearch, Some(2))],
            false => &[(Tool::WebSearch, None)],
        },
    };
    // 160 * $4 per MTok and two searches.
    let bound = falling.upper_bound(&bracket, &search(true), NOW).unwrap();
    assert_eq!(bound.amount.nanos(), 640_000 + 20_000_000);
    assert_eq!(
        falling.upper_bound(&bracket, &search(false), NOW),
        Err(Unbounded::Tool(Tool::WebSearch))
    );
    let code = Limits {
        tools: &[(Tool::CodeExecution, Some(1))],
        ..limits
    };
    assert!(falling.upper_bound(&bracket, &code, NOW).is_err());
    // Before the effective date there is no price.
    assert_eq!(sheet.upper_bound(&luna, &limits, 0), Err(Unbounded::NoRow));
}
