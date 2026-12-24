// The shapes of `GET /zipthink/v1/traces` and `/traces/{id}`. Amounts are whole
// nanodollars, and `null` means not known, never zero.

export type Delivery = "not_sent" | "unknown" | "incomplete" | "completed";
export type TaskOutcome = "unknown" | "succeeded" | "failed";

export interface Costs {
  known_nanousd: number | null;
  estimated_nanousd: number | null;
  unresolved_attempts: number;
  unresolved_bound_nanousd: number | null;
  pending_attempts: number;
  ledger_conflicts: number;
}

export interface Run {
  trace_id: string;
  run_id: string;
  task_id: string;
  session_id: string | null;
  endpoint: string;
  created_at_unix_ms: number;
  route: {
    model: string;
    policy_revision: string;
    policy_mode: string;
    reason: string;
  } | null;
  transport: { delivery: Delivery | null; reason_code: string | null };
  success: TaskOutcome;
  timing: { first_content_ms: number | null; total_ms: number | null };
  attempt_count: number;
  cost: Costs;
}

export interface RunPage {
  items: Run[];
  next_cursor: string | null;
}

export type Measure =
  | { state: "absent" }
  | { state: "unknown" }
  | { state: "estimated"; value: number }
  | { state: "measured"; value: number };

export interface Usage {
  input_tokens: Measure;
  cache_read_tokens: Measure;
  cache_write_tokens: Measure;
  output_tokens: Measure;
  reasoning_tokens: Measure;
}

export interface Attempt {
  attempt_id: string;
  number: number;
  state: string;
  created_at_unix_ms: number;
  dispatched_at_unix_ms: number | null;
  cost: {
    status: "known" | "unresolved" | "pending" | "not_sent";
    amount_nanousd: number | null;
    basis: "receipt" | "usage" | null;
    estimated_nanousd: number | null;
    reserved_bound_nanousd: number | null;
  };
  usage: Usage | null;
  ledger_conflict: boolean;
}

export interface Step {
  seq: number;
  at_unix_ms: number;
  stage: string;
  attempt_id?: string;
  type: "route_choice" | "attempt" | "usage" | "retry" | "cancellation" | "terminal" | "stage";
  phase?: string;
  kind?: string;
  number?: number;
  model?: string;
  reason_code?: string | null;
  failed?: boolean;
  delivery?: Delivery | null;
}

export type CaptureState = "captured" | "expired" | "deleted" | "not_captured";

export interface Trace extends Run {
  capture: { request: CaptureState; response: CaptureState };
  attempts: Attempt[];
  timeline: Step[];
}
