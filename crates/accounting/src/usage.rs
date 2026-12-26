//! Provider counters, mapped to the nonoverlapping [`Usage`] of the core.
//!
//! Each mapping takes the JSON bytes of one provider `usage` object. Only the
//! recognized numbers are kept. Anything that might be billed and is not
//! recognized becomes a [`Problem`], which makes the cost unknown.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zipthink_core::{AttemptId, Measure, Usage};

/// How the provider counts input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// Input excludes cache reads and writes (Anthropic).
    Separate,
    /// Input includes cache reads and writes (OpenAI).
    Inclusive,
    /// A local estimate, counted like [`Basis::Separate`]. Not a provider report.
    Estimate,
}

/// Why the counters cannot be trusted as a complete account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    /// Not a JSON object, or a counter is not a whole non-negative number.
    Malformed,
    /// A counter, tier or mode this mapping does not know.
    Unrecognized,
    /// The counters disagree, such as more cached tokens than all input.
    Contradictory,
}

/// A tool that the provider may charge for apart from tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    WebSearch,
    WebFetch,
    CodeExecution,
    /// Any other paid tool. It never has a rate.
    Other,
}

/// The provider's numbers as reported. `None` was not reported.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counters {
    /// Input as the provider counts it; see [`Basis`].
    pub input: Option<u64>,
    pub cache_read: Option<u64>,
    /// All cache writes, of any lifetime.
    pub cache_write: Option<u64>,
    pub cache_write_5m: Option<u64>,
    pub cache_write_1h: Option<u64>,
    /// All output, including reasoning.
    pub output: Option<u64>,
    /// Already counted in `output`.
    pub reasoning: Option<u64>,
    /// The provider's own sum of input and output.
    pub total: Option<u64>,
    pub web_search: Option<u64>,
    pub web_fetch: Option<u64>,
    pub code_execution: Option<u64>,
}

/// The usage of one provider call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Measurement {
    pub basis: Basis,
    pub counters: Counters,
    /// `standard`, `batch` or `priority`, if reported.
    pub service_tier: Option<String>,
    /// `standard` or `fast`, if reported.
    pub speed: Option<String>,
    /// `global` or `us`, if reported.
    pub inference_geo: Option<String>,
    problems: BTreeSet<Problem>,
    /// `false` while a stream may still add output.
    finished: bool,
}

/// Where each counter lives in a provider's object.
type Fields = &'static [(&'static str, fn(&mut Counters) -> &mut Option<u64>)];

impl Measurement {
    fn empty(basis: Basis) -> Self {
        Self {
            basis,
            counters: Counters::default(),
            service_tier: None,
            speed: None,
            inference_geo: None,
            problems: BTreeSet::new(),
            finished: true,
        }
    }

    /// A call that reported nothing, such as a cancelled one. Its input and
    /// output are unknown.
    pub fn missing(basis: Basis) -> Self {
        Self::empty(basis)
    }

    /// Predicted counts, with input counted apart from cache reads and writes.
    pub fn estimate(counters: Counters) -> Self {
        Self {
            counters,
            ..Self::empty(Basis::Estimate)
        }
    }

    /// The `usage` object of an Anthropic Messages response, `message_start`
    /// or `message_delta`.
    pub fn anthropic_messages(usage: &[u8]) -> Self {
        let mut m = Self::empty(Basis::Separate);
        let Some(mut object) = m.object(usage) else {
            return m;
        };
        m.take(
            &mut object,
            &[
                ("input_tokens", |c| &mut c.input),
                ("cache_read_input_tokens", |c| &mut c.cache_read),
                ("cache_creation_input_tokens", |c| &mut c.cache_write),
                ("output_tokens", |c| &mut c.output),
            ],
        );
        m.nested(
            &mut object,
            "cache_creation",
            &[
                ("ephemeral_5m_input_tokens", |c| &mut c.cache_write_5m),
                ("ephemeral_1h_input_tokens", |c| &mut c.cache_write_1h),
            ],
        );
        m.nested(
            &mut object,
            "output_tokens_details",
            &[("thinking_tokens", |c| &mut c.reasoning)],
        );
        m.nested(
            &mut object,
            "server_tool_use",
            &[
                ("web_search_requests", |c| &mut c.web_search),
                ("web_fetch_requests", |c| &mut c.web_fetch),
                ("code_execution_requests", |c| &mut c.code_execution),
            ],
        );
        m.service_tier = m.word(
            &mut object,
            "service_tier",
            &["standard", "batch", "priority"],
        );
        m.speed = m.word(&mut object, "speed", &["standard", "fast"]);
        // Models without data residency report `not_available`.
        m.inference_geo = m
            .word(
                &mut object,
                "inference_geo",
                &["global", "us", "not_available"],
            )
            .filter(|geo| geo != "not_available");
        if let Some(iterations) = object.remove("iterations")
            && !plain_iterations(&iterations, &m.counters)
        {
            m.problems.insert(Problem::Unrecognized);
        }
        m.leftover(&object);
        m
    }

    /// The `usage` object of an OpenAI Chat Completions response.
    pub fn openai_chat(usage: &[u8]) -> Self {
        Self::openai(
            usage,
            ["prompt_tokens", "completion_tokens"],
            ["prompt_tokens_details", "completion_tokens_details"],
        )
    }

    /// The `usage` object of an OpenAI Responses response.
    pub fn openai_responses(usage: &[u8]) -> Self {
        Self::openai(
            usage,
            ["input_tokens", "output_tokens"],
            ["input_tokens_details", "output_tokens_details"],
        )
    }

    fn openai(usage: &[u8], [input, output]: [&str; 2], details: [&str; 2]) -> Self {
        let mut m = Self::empty(Basis::Inclusive);
        let Some(mut object) = m.object(usage) else {
            return m;
        };
        m.counters.input = m.count(&mut object, input);
        m.counters.output = m.count(&mut object, output);
        m.counters.total = m.count(&mut object, "total_tokens");
        // Writes by lifetime repeat `cache_write_tokens`. Only the 30-minute
        // lifetime has the rate that is applied to them.
        if let Some(Value::Object(details)) = object.get_mut(details[0])
            && let Some(Value::Object(lifetimes)) = details.get_mut("cache_write_tokens_details")
        {
            lifetimes.remove("ttl_30m_tokens");
        }
        // Audio tokens are priced apart, so a nonzero count stays unrecognized.
        m.nested(
            &mut object,
            details[0],
            &[
                ("cached_tokens", |c| &mut c.cache_read),
                ("cache_write_tokens", |c| &mut c.cache_write),
            ],
        );
        if let Some(Value::Object(out)) = object.get_mut(details[1]) {
            // Both are already part of the output total.
            out.remove("accepted_prediction_tokens");
            out.remove("rejected_prediction_tokens");
        }
        m.nested(
            &mut object,
            details[1],
            &[("reasoning_tokens", |c| &mut c.reasoning)],
        );
        m.leftover(&object);
        m
    }

    fn object(&mut self, bytes: &[u8]) -> Option<Map<String, Value>> {
        let object = serde_json::from_slice(bytes).ok();
        if object.is_none() {
            self.problems.insert(Problem::Malformed);
        }
        object
    }

    fn count(&mut self, object: &mut Map<String, Value>, key: &str) -> Option<u64> {
        let value = object.remove(key).filter(|v| !v.is_null())?;
        let count = value.as_u64();
        if count.is_none() {
            self.problems.insert(Problem::Malformed);
        }
        count
    }

    fn take(&mut self, object: &mut Map<String, Value>, fields: Fields) {
        for (key, field) in fields {
            let value = self.count(object, key);
            *field(&mut self.counters) = value;
        }
    }

    fn nested(&mut self, object: &mut Map<String, Value>, key: &str, fields: Fields) {
        match object.remove(key) {
            None | Some(Value::Null) => {}
            Some(Value::Object(mut inner)) => {
                self.take(&mut inner, fields);
                self.leftover(&inner);
            }
            Some(_) => {
                self.problems.insert(Problem::Malformed);
            }
        }
    }

    fn word(
        &mut self,
        object: &mut Map<String, Value>,
        key: &str,
        known: &[&str],
    ) -> Option<String> {
        let value = object.remove(key).filter(|v| !v.is_null())?;
        let word = value.as_str().filter(|word| known.contains(word));
        if word.is_none() {
            self.problems.insert(Problem::Unrecognized);
        }
        word.map(str::to_owned)
    }

    /// Whatever no mapping took. Null and zero cannot be billed.
    fn leftover(&mut self, object: &Map<String, Value>) {
        if !object.values().all(is_empty) {
            self.problems.insert(Problem::Unrecognized);
        }
    }

    /// Marks the report as partial, as for `message_start`: its output is not
    /// final, so it stays unknown until a later report.
    pub fn interim(mut self) -> Self {
        self.finished = false;
        self
    }

    /// Applies a later report of the same call. Totals are cumulative, so each
    /// one replaces the earlier value and is never added. Counters only grow,
    /// so a repeated or reordered report cannot lower one.
    pub fn update(&mut self, later: Measurement) {
        if self.basis != later.basis {
            self.problems.insert(Problem::Contradictory);
            return;
        }
        let (now, new) = (&mut self.counters, later.counters);
        for (now, new) in [
            (&mut now.input, new.input),
            (&mut now.cache_read, new.cache_read),
            (&mut now.cache_write, new.cache_write),
            (&mut now.cache_write_5m, new.cache_write_5m),
            (&mut now.cache_write_1h, new.cache_write_1h),
            (&mut now.output, new.output),
            (&mut now.reasoning, new.reasoning),
            (&mut now.total, new.total),
            (&mut now.web_search, new.web_search),
            (&mut now.web_fetch, new.web_fetch),
            (&mut now.code_execution, new.code_execution),
        ] {
            *now = (*now).max(new);
        }
        self.service_tier = later.service_tier.or(self.service_tier.take());
        self.speed = later.speed.or(self.speed.take());
        self.inference_geo = later.inference_geo.or(self.inference_geo.take());
        self.problems.extend(later.problems);
        self.finished |= later.finished;
    }

    /// Everything wrong with the counters.
    pub fn problems(&self) -> BTreeSet<Problem> {
        let mut problems = self.problems.clone();
        if !self.consistent() {
            problems.insert(Problem::Contradictory);
        }
        problems
    }

    fn consistent(&self) -> bool {
        let c = &self.counters;
        let lifetimes = c
            .cache_write_5m
            .unwrap_or(0)
            .checked_add(c.cache_write_1h.unwrap_or(0));
        let Some(lifetimes) = lifetimes else {
            return false;
        };
        let writes = c.cache_write.unwrap_or(lifetimes);
        let cached = c.cache_read.unwrap_or(0).checked_add(writes);
        let inclusive = self.basis == Basis::Inclusive;
        lifetimes <= writes
            && cached.is_some()
            && !(inclusive && c.input.is_some() && c.input < cached)
            && !(c.output.is_some() && c.reasoning > c.output)
            && match (c.input, c.output, c.total) {
                (Some(input), Some(output), Some(total)) => {
                    input.checked_add(output) == Some(total)
                }
                _ => true,
            }
    }

    /// The nonoverlapping counts. All are unknown when the counters are
    /// malformed or contradictory.
    pub fn usage(&self) -> Usage {
        let problems = self.problems();
        if problems.contains(&Problem::Malformed) || problems.contains(&Problem::Contradictory) {
            return Usage::default();
        }
        let c = &self.counters;
        let known = |n| match self.basis {
            Basis::Estimate => Measure::Estimated(n),
            _ => Measure::Measured(n),
        };
        let or_absent = |n: Option<u64>| n.map_or(Measure::Absent, known);
        let write = c.cache_write.or_else(|| {
            (c.cache_write_5m.is_some() || c.cache_write_1h.is_some())
                .then(|| c.cache_write_5m.unwrap_or(0) + c.cache_write_1h.unwrap_or(0))
        });
        // `consistent` has ruled out underflow.
        let input = c.input.map(|input| match self.basis {
            Basis::Inclusive => input - c.cache_read.unwrap_or(0) - write.unwrap_or(0),
            _ => input,
        });
        Usage {
            input_tokens: input.map_or(Measure::Unknown, known),
            cache_read_tokens: or_absent(c.cache_read),
            cache_write_tokens: or_absent(write),
            output_tokens: c
                .output
                .filter(|_| self.finished)
                .map_or(Measure::Unknown, known),
            reasoning_tokens: or_absent(c.reasoning),
        }
    }
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Number(n) => n.as_u64() == Some(0),
        Value::Array(items) => items.iter().all(is_empty),
        Value::Object(map) => map.values().all(is_empty),
        _ => false,
    }
}

/// Whether `iterations` only repeats the top-level counts. Other iteration
/// types, such as compaction, are billed apart from them.
fn plain_iterations(iterations: &Value, top: &Counters) -> bool {
    let Some(items) = iterations.as_array() else {
        return iterations.is_null();
    };
    if items.is_empty() {
        return true;
    }
    let sum = |key: &str| {
        items.iter().try_fold(0u64, |sum, item| {
            sum.checked_add(item.get(key).and_then(Value::as_u64).unwrap_or(0))
        })
    };
    items
        .iter()
        .all(|item| item.get("type").and_then(Value::as_str) == Some("message"))
        && [
            ("input_tokens", top.input),
            ("output_tokens", top.output),
            ("cache_read_input_tokens", top.cache_read),
            ("cache_creation_input_tokens", top.cache_write),
        ]
        .into_iter()
        .all(|(key, total)| sum(key).is_some_and(|sum| sum <= total.unwrap_or(0)))
}

/// One measurement per attempt, however many reports arrive for it.
#[derive(Debug, Clone, Default)]
pub struct Attempts(BTreeMap<AttemptId, Measurement>);

impl Attempts {
    pub fn record(&mut self, attempt: &AttemptId, report: Measurement) {
        match self.0.get_mut(attempt) {
            Some(current) => current.update(report),
            None => {
                self.0.insert(attempt.clone(), report);
            }
        }
    }

    pub fn get(&self, attempt: &AttemptId) -> Option<&Measurement> {
        self.0.get(attempt)
    }
}
