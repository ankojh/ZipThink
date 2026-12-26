//! What an operator watches: `GET /operations`, the optional `GET /metrics`
//! and the alerts.
//!
//! Counts come from the process's [`Meter`](zipthink_runtime::Meter), queue
//! figures from the scheduler, money from the ledger and the deletion backlog
//! from the content store. Nothing here counts an event a second time or sends
//! anything anywhere: an alert is one line in the server's own output.

use std::{
    collections::VecDeque,
    fmt::Write as _,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use axum::{Json, Router, extract::State, http::header, response::IntoResponse, routing::get};
use serde::Serialize;
use zipthink_accounting::Ledger;
use zipthink_core::{Clock, LimitScope, ProjectId, TraceId, policy::Usd};
use zipthink_engine::Controls;
use zipthink_runtime::{BUCKETS_MS, Counted, Counts, Latency, Metric, Scheduler};
use zipthink_store::{ContentStore, SqliteStore};

/// Where the figures are read from.
pub struct OperationsParts {
    pub project: ProjectId,
    pub scheduler: Scheduler,
    /// `None` without persistent storage: money and the backlog are then
    /// reported as unavailable, never as zero.
    pub store: Option<Arc<SqliteStore>>,
    pub ledger: Option<Ledger>,
    pub content: Option<Arc<ContentStore>>,
    pub controls: Arc<Controls>,
    pub clock: Arc<dyn Clock>,
    /// Whether the selected connection could be used at start.
    pub ready: bool,
    /// Whether `GET /metrics` may be served.
    pub export: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The figure has stayed at the threshold or above for a whole window.
    Level,
    /// The count grew by the threshold or more within one window.
    Increase,
}

struct Rule {
    name: &'static str,
    kind: Kind,
    threshold: u64,
    window: Duration,
    runbook: &'static str,
}

const fn rule(
    name: &'static str,
    kind: Kind,
    threshold: u64,
    seconds: u64,
    runbook: &'static str,
) -> Rule {
    Rule {
        name,
        kind,
        threshold,
        window: Duration::from_secs(seconds),
        runbook,
    }
}

/// The alerts, each with its runbook. The figures are read in this order.
const RULES: [Rule; 5] = [
    rule(
        "unknown_spend",
        Kind::Increase,
        3,
        600,
        "docs/runbooks/unknown-spend.md",
    ),
    rule(
        "throttling",
        Kind::Level,
        8,
        60,
        "docs/runbooks/throttling.md",
    ),
    rule(
        "stuck_cleanup",
        Kind::Level,
        1,
        900,
        "docs/runbooks/stuck-cleanup.md",
    ),
    rule(
        "database_pressure",
        Kind::Level,
        1,
        60,
        "docs/runbooks/database-pressure.md",
    ),
    rule(
        "policy_errors",
        Kind::Increase,
        10,
        600,
        "docs/runbooks/policy-errors.md",
    ),
];

#[derive(Debug, Default)]
struct Watch {
    /// When a level was first seen at its threshold.
    above_since: Option<Duration>,
    /// Earlier totals of an increase, oldest first.
    samples: VecDeque<(Duration, u64)>,
    value: Option<u64>,
    firing: bool,
}

/// One change of an alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlertChange {
    pub name: &'static str,
    pub firing: bool,
    pub value: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Alert {
    pub name: &'static str,
    /// `firing`, `ok`, or `unavailable` when its figure cannot be read.
    pub state: &'static str,
    pub value: Option<u64>,
    pub threshold: u64,
    pub window_seconds: u64,
    pub runbook: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct Window {
    /// Counts start here, with the process.
    pub since_unix_ms: u64,
    /// When these figures were read.
    pub at_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Readiness {
    /// The selected connection, as checked at start: `ready` or `not_ready`.
    pub connection: &'static str,
    /// `ok`, `pressure` or `unavailable` without persistent storage.
    pub storage: &'static str,
    /// What the last sends said: `unknown`, `answering` or `failing`.
    pub provider: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct Queue {
    pub running: usize,
    pub queued_live: usize,
    pub queued_jobs: usize,
    pub buffered_bytes: usize,
    /// Calls turned away because a queue or the buffer was full.
    pub overloaded: u64,
    /// Calls whose wait ran out.
    pub expired: u64,
    pub limit_global: usize,
    pub limit_project: usize,
    pub limit_provider: usize,
    /// Open connections as a share of the global limit.
    pub saturation_percent: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Attempts {
    pub runs_admitted: u64,
    pub runs_delivered: u64,
    pub runs_failed: u64,
    pub runs_client_gone: u64,
    /// Admitted runs per minute, averaged since the start.
    pub runs_per_minute: u64,
    pub dispatched: u64,
    pub settled: u64,
    pub unresolved: u64,
    pub retries: u64,
    pub retry_percent: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Failures {
    pub refusals: u64,
    pub rejected_transforms: u64,
    /// The newest failed runs, to open under Traces.
    pub recent_traces: Vec<TraceId>,
}

/// Settled charges.
#[derive(Debug, Clone, Serialize)]
pub struct Spend {
    pub confirmed_nanousd: Usd,
}

/// Exposure that is not confirmed cost.
#[derive(Debug, Clone, Serialize)]
pub struct Held {
    /// Bounds of attempts still in progress.
    pub in_progress_nanousd: Usd,
    /// Bounds of attempts that were sent and have no known cost.
    pub unknown_nanousd: Usd,
    pub unknown_attempts: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Fallback {
    pub attempts: u64,
    pub percent: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LatencyFigure {
    pub name: &'static str,
    pub protocol: &'static str,
    pub count: u64,
    pub mean_ms: u64,
    /// The edge of the bucket holding the 95th percentile, `None` above the last.
    pub p95_under_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CacheMix {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub unreported_runs: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BypassState {
    pub enabled: bool,
    pub revision: u64,
    pub changed_at_unix_ms: Option<u64>,
}

/// Everything the operations screen shows, as of `window.at_unix_ms`.
#[derive(Debug, Clone, Serialize)]
pub struct OperationSnapshot {
    pub window: Window,
    pub readiness: Readiness,
    pub queue: Queue,
    pub attempts: Attempts,
    pub failures: Failures,
    pub spend: Option<Spend>,
    pub held: Option<Held>,
    pub fallback: Fallback,
    pub purge_pending: Option<u64>,
    pub bypass: BypassState,
    pub latency: Vec<LatencyFigure>,
    pub cache: CacheMix,
    pub alerts: Vec<Alert>,
    /// Whether `GET /metrics` is served.
    pub export: bool,
}

/// Each histogram by stage of a run, in the order of [`Latency::ALL`].
fn latencies(counts: &Counts) -> Vec<LatencyFigure> {
    let mut figures = Vec::new();
    for latency in Latency::ALL {
        for ((measured, protocol), h) in &counts.latency {
            if *measured != latency {
                continue;
            }
            // The rank of the 95th percentile, rounded up.
            let rank = h.count - h.count / 20;
            let mut seen = 0;
            let bucket = h.buckets.iter().position(|n| {
                seen += n;
                seen >= rank
            });
            figures.push(LatencyFigure {
                name: latency.name(),
                protocol,
                count: h.count,
                mean_ms: h.sum_ms.checked_div(h.count).unwrap_or(0),
                p95_under_ms: bucket.and_then(|i| BUCKETS_MS.get(i).copied()),
            });
        }
    }
    figures
}

pub struct Operations {
    parts: OperationsParts,
    started_unix_ms: u64,
    started: Duration,
    watches: Mutex<[Watch; 5]>,
}

fn percent(part: u64, of: u64) -> u64 {
    part.saturating_mul(100).checked_div(of).unwrap_or(0)
}

fn ended(counts: &Counts, metric: Metric, outcome: Counted) -> u64 {
    counts.sum(|s| s.metric == metric && s.outcome == outcome.name())
}

fn unresolved(counts: &Counts) -> u64 {
    ended(counts, Metric::AttemptsFinished, Counted::Unresolved)
}

fn policy_refusals(counts: &Counts) -> u64 {
    counts.sum(|s| s.metric == Metric::Refusals && s.stage == "policy")
}

impl Operations {
    pub fn new(parts: OperationsParts) -> Arc<Self> {
        let now = parts.clock.now().ok();
        Arc::new(Self {
            started_unix_ms: now.map_or(0, |now| now.unix_ms),
            started: now.map_or(Duration::ZERO, |now| now.monotonic),
            watches: Mutex::default(),
            parts,
        })
    }

    fn watches(&self) -> MutexGuard<'_, [Watch; 5]> {
        self.watches.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn purge_pending(&self) -> Option<u64> {
        let content = self.parts.content.as_ref()?;
        content.cleanup_pending(&self.parts.project).await.ok()
    }

    /// Reads each alert's figure once and returns what changed. Call it at
    /// intervals; the injected clock measures the windows.
    pub async fn evaluate(&self) -> Vec<AlertChange> {
        let Ok(now) = self.parts.clock.now() else {
            return Vec::new();
        };
        let now = now.monotonic;
        let counts = self.parts.scheduler.meter().counts();
        let queue = self.parts.scheduler.snapshot();
        let store = self.parts.store.as_ref();
        let values = [
            Some(unresolved(&counts)),
            Some((queue.queued_live + queue.queued_jobs) as u64),
            self.purge_pending().await,
            store.map(|store| u64::from(!store.can_record())),
            Some(policy_refusals(&counts)),
        ];
        let mut changes = Vec::new();
        let mut watches = self.watches();
        for ((rule, watch), value) in RULES.iter().zip(watches.iter_mut()).zip(values) {
            // A figure that cannot be read changes nothing.
            let Some(value) = value else {
                watch.value = None;
                continue;
            };
            let (value, firing) = match rule.kind {
                Kind::Level => {
                    if value < rule.threshold {
                        watch.above_since = None;
                        (value, false)
                    } else {
                        let since = *watch.above_since.get_or_insert(now);
                        (value, now.saturating_sub(since) >= rule.window)
                    }
                }
                Kind::Increase => {
                    if watch.samples.is_empty() {
                        // The counts were zero when the process started.
                        watch.samples.push_back((self.started, 0));
                    }
                    let edge = now.saturating_sub(rule.window);
                    while watch.samples.get(1).is_some_and(|(at, _)| *at <= edge) {
                        watch.samples.pop_front();
                    }
                    let before = watch.samples.front().map_or(0, |(_, total)| *total);
                    watch.samples.push_back((now, value));
                    let grown = value.saturating_sub(before);
                    (grown, grown >= rule.threshold)
                }
            };
            watch.value = Some(value);
            if firing != watch.firing {
                watch.firing = firing;
                changes.push(AlertChange {
                    name: rule.name,
                    firing,
                    value,
                });
            }
        }
        changes
    }

    /// Evaluates every `interval` and writes each change to standard error.
    pub async fn watch(self: Arc<Self>, interval: Duration) {
        loop {
            for change in self.evaluate().await {
                let state = if change.firing { "firing" } else { "recovered" };
                // A closed standard error must not stop the gateway.
                let _ = std::io::Write::write_fmt(
                    &mut std::io::stderr(),
                    format_args!("alert {} {state} value {}\n", change.name, change.value),
                );
            }
            let Ok(now) = self.parts.clock.now() else {
                return;
            };
            let next = now.monotonic.saturating_add(interval);
            if self.parts.clock.sleep_until(next).await.is_err() {
                return;
            }
        }
    }

    fn alerts(&self) -> Vec<Alert> {
        let watches = self.watches();
        let alerts = RULES.iter().zip(watches.iter());
        alerts
            .map(|(rule, watch)| Alert {
                name: rule.name,
                state: match (watch.firing, watch.value) {
                    (true, _) => "firing",
                    (false, Some(_)) => "ok",
                    (false, None) => "unavailable",
                },
                value: watch.value,
                threshold: rule.threshold,
                window_seconds: rule.window.as_secs(),
                runbook: rule.runbook,
            })
            .collect()
    }

    /// The ledger's figures, or neither: a partial answer would read as zero.
    async fn money(&self) -> Option<(Spend, Held)> {
        let ledger = self.parts.ledger.as_ref()?;
        let project = self.parts.project.clone();
        let balance = ledger
            .balance(project.clone(), LimitScope::Project)
            .await
            .ok()?;
        let unknown_attempts = ledger.unresolved_attempts(project).await.ok()?;
        Some((
            Spend {
                confirmed_nanousd: balance.paid,
            },
            Held {
                in_progress_nanousd: balance.held,
                unknown_nanousd: balance.unresolved,
                unknown_attempts,
            },
        ))
    }

    pub async fn snapshot(&self) -> OperationSnapshot {
        let parts = &self.parts;
        let now = parts.clock.now().ok();
        let counts = parts.scheduler.meter().counts();
        let queue = parts.scheduler.snapshot();
        let limits = parts.scheduler.limits();
        let bypass = parts.controls.current().await;
        let (spend, held) = self.money().await.unzip();
        let admitted = counts.total(Metric::RunsAdmitted);
        let dispatched = counts.total(Metric::Attempts);
        let retries = counts.total(Metric::Retries);
        let fallbacks = counts.total(Metric::Fallbacks);
        let uptime = now.map_or(Duration::ZERO, |now| {
            now.monotonic.saturating_sub(self.started)
        });
        OperationSnapshot {
            window: Window {
                since_unix_ms: self.started_unix_ms,
                at_unix_ms: now.map_or(0, |now| now.unix_ms),
            },
            readiness: Readiness {
                connection: if parts.ready { "ready" } else { "not_ready" },
                storage: match &parts.store {
                    None => "unavailable",
                    Some(store) if store.can_record() => "ok",
                    Some(_) => "pressure",
                },
                provider: counts.provider().name(),
            },
            queue: Queue {
                running: queue.running,
                queued_live: queue.queued_live,
                queued_jobs: queue.queued_jobs,
                buffered_bytes: queue.buffered_bytes,
                overloaded: queue.overloaded,
                expired: queue.expired,
                limit_global: limits.global,
                limit_project: limits.project,
                limit_provider: limits.provider,
                saturation_percent: percent(queue.running as u64, limits.global as u64),
            },
            attempts: Attempts {
                runs_admitted: admitted,
                runs_delivered: ended(&counts, Metric::RunsFinished, Counted::Delivered),
                runs_failed: ended(&counts, Metric::RunsFinished, Counted::Failed),
                runs_client_gone: ended(&counts, Metric::RunsFinished, Counted::ClientGone),
                runs_per_minute: admitted.saturating_mul(60) / uptime.as_secs().max(60),
                dispatched,
                settled: ended(&counts, Metric::AttemptsFinished, Counted::Settled),
                unresolved: unresolved(&counts),
                retries,
                retry_percent: percent(retries, dispatched),
            },
            failures: Failures {
                refusals: counts.total(Metric::Refusals),
                rejected_transforms: counts.total(Metric::RejectedTransforms),
                recent_traces: counts.recent_failures.iter().rev().cloned().collect(),
            },
            spend,
            held,
            fallback: Fallback {
                attempts: fallbacks,
                percent: percent(fallbacks, dispatched),
            },
            purge_pending: self.purge_pending().await,
            bypass: BypassState {
                enabled: bypass.enabled,
                revision: bypass.revision,
                changed_at_unix_ms: bypass.changed_at_unix_ms,
            },
            latency: latencies(&counts),
            cache: CacheMix {
                input_tokens: counts.cache.input_tokens,
                cache_read_tokens: counts.cache.cache_read_tokens,
                cache_write_tokens: counts.cache.cache_write_tokens,
                unreported_runs: counts.cache.unreported,
            },
            alerts: self.alerts(),
            export: parts.export,
        }
    }

    /// The same figures in the Prometheus text format. Label values are the
    /// meter's fixed names.
    pub async fn exposition(&self) -> String {
        let counts = self.parts.scheduler.meter().counts();
        let snapshot = self.snapshot().await;
        let mut out = String::new();
        // Writing to a string cannot fail.
        for (series, count) in &counts.series {
            let _ = writeln!(
                out,
                "zipthink_{}_total{{protocol=\"{}\",strategy=\"{}\",stage=\"{}\",outcome=\"{}\"}} {count}",
                series.metric.name(),
                series.protocol,
                series.strategy,
                series.stage,
                series.outcome,
            );
        }
        for ((latency, protocol), histogram) in &counts.latency {
            let name = format!("zipthink_{}_ms", latency.name());
            let mut below = 0;
            let edges = BUCKETS_MS.iter().map(u64::to_string);
            let edges = edges.chain(std::iter::once("+Inf".to_string()));
            for (edge, count) in edges.zip(histogram.buckets) {
                below += count;
                let _ = writeln!(
                    out,
                    "{name}_bucket{{protocol=\"{protocol}\",le=\"{edge}\"}} {below}"
                );
            }
            let _ = writeln!(
                out,
                "{name}_sum{{protocol=\"{protocol}\"}} {}",
                histogram.sum_ms
            );
            let _ = writeln!(
                out,
                "{name}_count{{protocol=\"{protocol}\"}} {}",
                histogram.count
            );
        }
        let mut gauges = vec![
            ("running", snapshot.queue.running as u64),
            ("queued_live", snapshot.queue.queued_live as u64),
            ("queued_jobs", snapshot.queue.queued_jobs as u64),
            ("bypass_enabled", u64::from(snapshot.bypass.enabled)),
            ("bypass_revision", snapshot.bypass.revision),
            (
                "provider_failing",
                u64::from(snapshot.readiness.provider == "failing"),
            ),
        ];
        // Left out, not zero, when they cannot be read.
        if let (Some(spend), Some(held)) = (&snapshot.spend, &snapshot.held) {
            gauges.extend([
                ("spend_confirmed_nanousd", spend.confirmed_nanousd.into()),
                ("held_in_progress_nanousd", held.in_progress_nanousd.into()),
                ("held_unknown_nanousd", held.unknown_nanousd.into()),
                ("unknown_attempts", held.unknown_attempts),
            ]);
        }
        gauges.extend(snapshot.purge_pending.map(|n| ("purge_pending", n)));
        for (name, value) in gauges {
            let _ = writeln!(out, "zipthink_{name} {value}");
        }
        out
    }
}

/// `GET /operations`, for the control router's signed-in browser.
pub fn operations_routes(operations: Arc<Operations>) -> Router {
    Router::new()
        .route("/operations", get(read))
        .with_state(operations)
}

/// `GET /metrics`, for a local pull. Empty unless export is configured.
pub fn metrics_routes(operations: Arc<Operations>) -> Router {
    if !operations.parts.export {
        return Router::new();
    }
    Router::new()
        .route("/metrics", get(export))
        .with_state(operations)
}

async fn read(State(operations): State<Arc<Operations>>) -> Json<OperationSnapshot> {
    Json(operations.snapshot().await)
}

async fn export(State(operations): State<Arc<Operations>>) -> impl IntoResponse {
    let kind = "text/plain; version=0.0.4; charset=utf-8";
    (
        [(header::CONTENT_TYPE, kind)],
        operations.exposition().await,
    )
}
