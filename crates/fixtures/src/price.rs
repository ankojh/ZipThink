//! A small artificial price table. These are not any provider's prices.

use std::collections::BTreeMap;

use serde::Deserialize;
use zipthink_core::{Measure, Usage};

/// Microdollars per token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Rates {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

/// Rates by model name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct PriceCatalog(pub BTreeMap<String, Rates>);

impl PriceCatalog {
    /// The built-in table, `fixtures/provider/v1/prices.json`.
    pub fn artificial() -> Self {
        serde_json::from_str(include_str!("../../../fixtures/provider/v1/prices.json"))
            .expect("the committed price table parses")
    }

    /// The charge in microdollars. It is unknown, never zero, when the model
    /// has no price or a counter that applies is unknown.
    pub fn charge(&self, model: &str, usage: &Usage) -> Measure<u64> {
        let Some(rates) = self.0.get(model) else {
            return Measure::Unknown;
        };
        let parts = [
            (usage.input_tokens, rates.input),
            (usage.cache_read_tokens, rates.cache_read),
            (usage.cache_write_tokens, rates.cache_write),
            (usage.output_tokens, rates.output),
        ];
        let total = parts.iter().try_fold(0u64, |total, &(tokens, rate)| {
            let tokens = match tokens {
                Measure::Absent => 0,
                Measure::Unknown => return None,
                Measure::Estimated(n) | Measure::Measured(n) => n,
            };
            total.checked_add(tokens.checked_mul(rate)?)
        });
        total.map_or(Measure::Unknown, Measure::Estimated)
    }
}
