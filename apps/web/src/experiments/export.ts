// The metadata export. Every field is named here, so that nothing the server
// adds later is exported without a decision. No prompt, answer or reviewer.

import type { Arm, Group, Interval, Latency, Quotient, Report, Spend, Trial } from "./types";

const spend = (s: Spend | null) =>
  s && {
    known: s.known,
    confirmed: s.confirmed,
    estimated: s.estimated,
    unresolved_bound: s.unresolved_bound,
    unknown_charges: s.unknown_charges,
  };

const quotient = (q: Quotient) => ({
  value: q.value && {
    numerator: q.value.numerator,
    denominator: q.value.denominator,
    decimal: q.value.decimal,
  },
  reason: q.reason,
});

const latency = (l: Latency) => ({
  known: l.known,
  unknown: l.unknown,
  median_ms: l.median_ms && l.median_ms.decimal,
  p95_ms: l.p95_ms,
});

const interval = (i: Interval) => ({
  lower: i.lower,
  upper: i.upper,
  valid_draws: i.valid_draws,
  invalid_draws: i.invalid_draws,
  reason: i.reason,
});

const arm = (a: Arm) => ({
  policy: a.policy,
  comparison: a.comparison,
  billing_basis: a.billing_basis,
  tasks: a.tasks,
  successes: a.successes,
  failures: a.failures,
  missing_outcomes: a.missing_outcomes,
  critical_failures: a.critical_failures,
  spend: spend(a.spend),
  cost_per_success_usd: quotient(a.cost_per_success_usd),
  first_useful: latency(a.first_useful),
  end_to_end: latency(a.end_to_end),
});

const group = (g: Group) => ({
  workload: g.workload,
  comparison: g.comparison,
  policy: g.policy,
  baseline_model: g.baseline_model,
  model: g.model,
  cache_stratum: g.cache_stratum,
  matched_pairs: g.matched_pairs,
  unmatched_pairs: g.unmatched_pairs,
  independent_families: g.independent_families,
  exclusions: g.exclusions.map((e) => ({ reason: e.reason, count: e.count })),
  direct: g.direct && arm(g.direct),
  candidate: arm(g.candidate),
  savings_percent: quotient(g.savings_percent),
  success_change_points: quotient(g.success_change_points),
  p95_end_to_end_ratio: quotient(g.p95_end_to_end_ratio),
  uncertainty: {
    savings_percent: interval(g.uncertainty.savings_percent),
    success_change_points: interval(g.uncertainty.success_change_points),
    p95_end_to_end_ratio: interval(g.uncertainty.p95_end_to_end_ratio),
  },
  promotion: { eligible: g.promotion.eligible, reasons: [...g.promotion.reasons] },
});

const trial = (t: Trial) => ({
  ordinal: t.ordinal,
  case_id: t.case_id,
  workload: t.workload,
  policy: t.policy,
  repeat: t.repeat,
  cache_stratum: t.cache_stratum,
  observed_cache: t.observed_cache,
  state: t.state,
  verdict: t.verdict,
  spend: spend(t.spend),
  success: t.success,
  first_useful_ms: t.first_useful_ms,
  end_to_end_ms: t.end_to_end_ms,
});

export function metadata(r: Report) {
  const c = r.completeness;
  return {
    version: r.version,
    report_id: r.report_id,
    job_state: r.job_state,
    mode: r.mode,
    evidence: r.evidence,
    label: r.label,
    currency: r.currency,
    money_unit: "nanodollars",
    suite_digest: r.suite_digest,
    seed: r.seed,
    repeats: r.repeats,
    price_revision: r.price_revision,
    method: {
      bootstrap: r.method.bootstrap,
      seed: r.method.seed,
      draws: r.method.draws,
      confidence_percent: r.method.confidence_percent,
      min_families: r.method.min_families,
    },
    inputs: {
      trials: r.inputs.trials,
      outcomes: r.inputs.outcomes,
      settlements: r.inputs.settlements,
      times: r.inputs.times,
    },
    completeness: {
      complete: c.complete,
      cells: c.cells,
      completed: c.completed,
      failed: c.failed,
      unresolved: c.unresolved,
      cancelled: c.cancelled,
      pending: c.pending,
      unknown_charges: c.unknown_charges,
      missing_outcomes: c.missing_outcomes,
      unknown_first_useful: c.unknown_first_useful,
      unknown_end_to_end: c.unknown_end_to_end,
    },
    policy_spend: spend(r.policy_spend),
    job_overhead: spend(r.job_overhead),
    job_bill: spend(r.job_bill),
    arms: r.arms.map(arm),
    subscription: r.subscription.map(arm),
    local: r.local.map(arm),
    groups: r.groups.map(group),
    trials: r.trials.map(trial),
    transfers: r.transfers?.map(({ ordinal, depth, receiver_revision, hops }) => ({
      ordinal,
      depth,
      receiver_revision,
      hops: hops.map(
        ({
          hop,
          facts,
          evidence,
          deployed,
          unknown,
          success,
          elapsed_ms,
          request_bytes,
          cost,
          tokens,
        }) => ({
          hop,
          evidence,
          deployed,
          unknown,
          success,
          elapsed_ms,
          request_bytes,
          cost,
          tokens: tokens && {
            input: tokens.input,
            output: tokens.output,
            cache_read: tokens.cache_read,
            cache_write: tokens.cache_write,
          },
          facts: facts.map(({ id, status, changed, first_loss, recovered }) => ({
            id,
            status,
            changed,
            first_loss,
            recovered,
          })),
        }),
      ),
    })),
  };
}

/** Saves the export as a file, without any request. */
export function download(report: Report): void {
  const text = JSON.stringify(metadata(report), null, 2);
  const url = URL.createObjectURL(new Blob([text], { type: "application/json" }));
  const link = document.createElement("a");
  link.href = url;
  link.download = `zipthink-report-${report.report_id.replace(/[^A-Za-z0-9._-]/g, "_")}.json`;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 0);
}
