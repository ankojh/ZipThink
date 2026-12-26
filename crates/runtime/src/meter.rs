//! The process's counters, taken once where the event happens.
//!
//! A series is named by a metric and four closed labels: protocol, strategy,
//! stage and outcome. Every label value comes from an enum, so no trace,
//! request, project, principal or route ID, and no content, can become one.
//! Counts live in memory and start again with the process; money is never
//! counted here, it is read from the ledger.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use zipthink_core::{Clock, Measure, Protocol, Stage, TraceId, Usage, policy::Strategy};

/// Upper edges of the histogram buckets, in milliseconds. One more holds the rest.
pub const BUCKETS_MS: [u64; 8] = [10, 50, 100, 500, 1_000, 5_000, 15_000, 60_000];
/// Failing runs kept for a person to open. They are never labels.
const RECENT: usize = 10;
/// Upstream failures in a row before the provider is reported as failing.
const FAILING_AFTER: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Metric {
    RunsAdmitted,
    /// Runs finalized, by outcome.
    RunsFinished,
    /// Attempts marked for dispatch.
    Attempts,
    /// Those attempts again, by how their cost ended.
    AttemptsFinished,
    Retries,
    Fallbacks,
    /// Calls and requests refused before anything was sent, by stage.
    Refusals,
    /// Input transformations that were planned and not used.
    RejectedTransforms,
}

impl Metric {
    pub fn name(self) -> &'static str {
        match self {
            Self::RunsAdmitted => "runs_admitted",
            Self::RunsFinished => "runs_finished",
            Self::Attempts => "attempts",
            Self::AttemptsFinished => "attempts_finished",
            Self::Retries => "retries",
            Self::Fallbacks => "fallbacks",
            Self::Refusals => "refusals",
            Self::RejectedTransforms => "rejected_transforms",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Outcome {
    /// Nothing has ended yet.
    None,
    Delivered,
    Failed,
    ClientGone,
    Settled,
    /// Sent, and its cost is unknown.
    Unresolved,
    /// Provably not sent.
    Released,
}

impl Outcome {
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::ClientGone => "client_gone",
            Self::Settled => "settled",
            Self::Unresolved => "unresolved",
            Self::Released => "released",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Latency {
    /// Waiting for a connection permit.
    Queue,
    /// From admission to the first content the caller can use.
    FirstUseful,
    /// From admission to finalization.
    EndToEnd,
}

impl Latency {
    pub const ALL: [Self; 3] = [Self::Queue, Self::FirstUseful, Self::EndToEnd];

    pub fn name(self) -> &'static str {
        match self {
            Self::Queue => "queue",
            Self::FirstUseful => "first_useful",
            Self::EndToEnd => "end_to_end",
        }
    }
}

/// What a series is about. `None` where a metric has no such label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Labels {
    pub protocol: Protocol,
    pub strategy: Strategy,
}

/// One counter and its labels, as their fixed names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Series {
    pub metric: Metric,
    pub protocol: &'static str,
    pub strategy: &'static str,
    pub stage: &'static str,
    pub outcome: &'static str,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Histogram {
    /// Per bucket of [`BUCKETS_MS`], not cumulative.
    pub buckets: [u64; BUCKETS_MS.len() + 1],
    pub count: u64,
    pub sum_ms: u64,
}

/// Input tokens as providers reported them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cache {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// Runs whose provider did not report its cache use.
    pub unreported: u64,
}

/// What the last upstream sends said. It is not a probe: nothing is sent to
/// find out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    /// Nothing has been sent since the start.
    Unknown,
    Answering,
    Failing,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Answering => "answering",
            Self::Failing => "failing",
        }
    }
}

/// Everything counted so far.
#[derive(Debug, Clone, Default)]
pub struct Counts {
    pub series: BTreeMap<Series, u64>,
    pub latency: BTreeMap<(Latency, &'static str), Histogram>,
    pub cache: Cache,
    /// Runs that failed, newest last.
    pub recent_failures: VecDeque<TraceId>,
    failures_in_a_row: u32,
    sent: bool,
}

impl Counts {
    pub fn total(&self, metric: Metric) -> u64 {
        self.sum(|s| s.metric == metric)
    }

    pub fn sum(&self, keep: impl Fn(&Series) -> bool) -> u64 {
        let kept = self.series.iter().filter(|(series, _)| keep(series));
        kept.map(|(_, count)| count).sum()
    }

    pub fn provider(&self) -> Provider {
        match (self.sent, self.failures_in_a_row >= FAILING_AFTER) {
            (false, _) => Provider::Unknown,
            (true, false) => Provider::Answering,
            (true, true) => Provider::Failing,
        }
    }
}

fn stage_name(stage: Stage) -> &'static str {
    match stage {
        Stage::Authentication => "authentication",
        Stage::Validation => "validation",
        Stage::Policy => "policy",
        Stage::Budget => "budget",
        Stage::Dispatch => "dispatch",
        Stage::Upstream => "upstream",
        Stage::Delivery => "delivery",
        Stage::Storage => "storage",
        Stage::Internal => "internal",
    }
}

fn protocol_name(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::AnthropicMessages => "anthropic_messages",
        Protocol::OpenaiChatCompletions => "openai_chat_completions",
        Protocol::OpenaiResponses => "openai_responses",
        _ => "other",
    }
}

/// Clones share the counts.
#[derive(Debug, Clone, Default)]
pub struct Meter(Arc<Mutex<Counts>>);

impl Meter {
    fn state(&self) -> MutexGuard<'_, Counts> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn counts(&self) -> Counts {
        self.state().clone()
    }

    pub fn count(&self, metric: Metric, labels: Labels, stage: Option<Stage>, outcome: Outcome) {
        let series = Series {
            metric,
            protocol: protocol_name(labels.protocol),
            strategy: labels.strategy.as_str(),
            stage: stage.map_or("none", stage_name),
            outcome: outcome.name(),
        };
        *self.state().series.entry(series).or_default() += 1;
    }

    pub fn observe(&self, latency: Latency, protocol: Protocol, took: Duration) {
        let ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
        let bucket = BUCKETS_MS.iter().position(|edge| ms <= *edge);
        let mut state = self.state();
        let key = (latency, protocol_name(protocol));
        let histogram = state.latency.entry(key).or_default();
        histogram.buckets[bucket.unwrap_or(BUCKETS_MS.len())] += 1;
        histogram.count += 1;
        histogram.sum_ms = histogram.sum_ms.saturating_add(ms);
    }

    /// Whether the provider answered one send.
    pub(crate) fn upstream(&self, answered: bool) {
        let mut state = self.state();
        state.sent = true;
        state.failures_in_a_row = match answered {
            true => 0,
            false => state.failures_in_a_row.saturating_add(1),
        };
    }

    pub fn usage(&self, usage: Option<&Usage>) {
        let mut state = self.state();
        let cache = &mut state.cache;
        let known = |measure: Measure<u64>| match measure {
            Measure::Measured(n) => Some(n),
            _ => None,
        };
        let counters = usage.and_then(|u| {
            let read = known(u.cache_read_tokens)?;
            let write = known(u.cache_write_tokens)?;
            Some((known(u.input_tokens)?, read, write))
        });
        match counters {
            Some((input, read, write)) => {
                cache.input_tokens = cache.input_tokens.saturating_add(input);
                cache.cache_read_tokens = cache.cache_read_tokens.saturating_add(read);
                cache.cache_write_tokens = cache.cache_write_tokens.saturating_add(write);
            }
            None => cache.unreported += 1,
        }
    }

    /// Counts an admitted run. Dropping what is returned finalizes it, as
    /// failed unless [`RunMeter::finished`] says otherwise.
    pub fn run(&self, labels: Labels, trace: TraceId, clock: Arc<dyn Clock>) -> RunMeter {
        self.count(Metric::RunsAdmitted, labels, None, Outcome::None);
        let started = clock.now().ok().map(|now| now.monotonic);
        RunMeter {
            meter: self.clone(),
            labels,
            trace,
            clock,
            started,
            outcome: Outcome::Failed,
        }
    }
}

/// One run from admission to finalization.
pub struct RunMeter {
    meter: Meter,
    labels: Labels,
    trace: TraceId,
    clock: Arc<dyn Clock>,
    started: Option<Duration>,
    outcome: Outcome,
}

impl RunMeter {
    fn elapsed(&self) -> Option<Duration> {
        let now = self.clock.now().ok()?.monotonic;
        Some(now.saturating_sub(self.started?))
    }

    /// The caller has, or is being handed, content it can use.
    pub fn first_useful(&self) {
        if let Some(took) = self.elapsed() {
            let protocol = self.labels.protocol;
            self.meter.observe(Latency::FirstUseful, protocol, took);
        }
    }

    pub fn finished(&mut self, outcome: Outcome) {
        self.outcome = outcome;
    }
}

impl Drop for RunMeter {
    fn drop(&mut self) {
        let outcome = self.outcome;
        self.meter
            .count(Metric::RunsFinished, self.labels, None, outcome);
        if let Some(took) = self.elapsed() {
            let protocol = self.labels.protocol;
            self.meter.observe(Latency::EndToEnd, protocol, took);
        }
        if outcome == Outcome::Failed {
            let mut state = self.meter.state();
            if state.recent_failures.len() == RECENT {
                state.recent_failures.pop_front();
            }
            state.recent_failures.push_back(self.trace.clone());
        }
    }
}
