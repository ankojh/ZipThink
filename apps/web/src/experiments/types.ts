// The comparison API: `crates/server/src/compare.rs` and `contracts/v1/report.schema.json`.

export type Mode = "offline" | "paid";

export interface Suite {
  digest: string;
  suite_id: string;
  revision: number;
  case_count: number;
}

export interface VariantInfo {
  id: string;
  modes: Mode[];
  group: "compression" | "model_change";
  /** The model it asks for, if one is configured. */
  model: string | null;
  /** Whether the current price sheet covers that model. */
  priced: boolean;
  /** Why a paid job cannot use this arm's helper. */
  unavailable?: string | null;
}

export interface Catalog {
  suites: Suite[];
  variants: VariantInfo[];
  price_revision: string | null;
  max_repeats: number;
  max_cells: number;
}

export type JobState = "queued" | "running" | "cancelling" | "completed" | "cancelled";
export type CellState =
  | "queued"
  | "leased"
  | "sent"
  | "completed"
  | "failed"
  | "unresolved"
  | "cancelled";

export interface Cell {
  cell: number;
  case_id: string;
  variant: string;
  repeat: number;
  cache_stratum: string;
  state: CellState;
  reason: string | null;
  /** Present only for a cell with a stored trace. */
  trace_id?: string;
}

/** Dollars as the server wrote them. */
export interface Exposure {
  settled_usd: string;
  held_usd: string;
  unresolved_usd: string;
}

export interface Status {
  job_id: string;
  state: JobState;
  mode: Mode;
  durable: boolean;
  repeats: number;
  cap: string | null;
  price_revision: string | null;
  last_event_id: number;
  cost: Exposure;
  judge_cost?: Exposure;
  cells: Cell[];
}

export interface JobEvent {
  seq: number;
  kind: string;
  cell?: number;
}

export interface Spend {
  known: number;
  confirmed: number;
  estimated: number;
  unresolved_bound: number;
  unknown_charges: number;
}

export interface Exact {
  numerator: number;
  denominator: number;
  decimal: string;
}

export interface Quotient {
  value: Exact | null;
  reason: string | null;
}

export interface Latency {
  known: number;
  unknown: number;
  median_ms: Exact | null;
  p95_ms: number | null;
}

export interface Arm {
  policy: string;
  comparison: string;
  billing_basis: string;
  tasks: number;
  successes: number;
  failures: number;
  missing_outcomes: number;
  critical_failures: number;
  spend: Spend | null;
  cost_per_success_usd: Quotient;
  first_useful: Latency;
  end_to_end: Latency;
}

export interface Interval {
  lower: string | null;
  upper: string | null;
  valid_draws: number;
  invalid_draws: number;
  reason: string | null;
}

export interface Group {
  workload: string;
  comparison: string;
  policy: string;
  baseline_model: string | null;
  model: string;
  cache_stratum: string;
  matched_pairs: number;
  unmatched_pairs: number;
  independent_families: number;
  exclusions: { reason: string; count: number }[];
  direct: Arm | null;
  candidate: Arm;
  savings_percent: Quotient;
  success_change_points: Quotient;
  p95_end_to_end_ratio: Quotient;
  uncertainty: {
    savings_percent: Interval;
    success_change_points: Interval;
    p95_end_to_end_ratio: Interval;
  };
  promotion: { eligible: boolean; reasons: string[] };
}

export interface Trial {
  ordinal: number;
  case_id: string;
  workload: string;
  policy: string;
  repeat: number;
  cache_stratum: string;
  observed_cache: string;
  state: CellState;
  verdict: string | null;
  spend: Spend | null;
  success: boolean | null;
  first_useful_ms: number | null;
  end_to_end_ms: number | null;
}

export interface Report {
  version: string;
  report_id: string;
  job_state: JobState;
  mode: Mode;
  evidence: string;
  label: string;
  currency: string;
  suite_digest: string;
  seed: number;
  repeats: number;
  price_revision: string | null;
  method: {
    bootstrap: string;
    seed: number;
    draws: number;
    confidence_percent: number;
    min_families: number;
  };
  inputs: { trials: string; outcomes: string; settlements: string; times: string };
  completeness: {
    complete: boolean;
    cells: number;
    completed: number;
    failed: number;
    unresolved: number;
    cancelled: number;
    pending: number;
    unknown_charges: number;
    missing_outcomes: number;
    unknown_first_useful: number;
    unknown_end_to_end: number;
  };
  policy_spend: Spend;
  job_overhead: Spend;
  job_bill: Spend;
  arms: Arm[];
  subscription: Arm[];
  local: Arm[];
  groups: Group[];
  trials: Trial[];
}
