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
    basis: "receipt" | "usage" | "local" | null;
    estimated_nanousd: number | null;
    reserved_bound_nanousd: number | null;
  };
  usage: Usage | null;
  ledger_conflict: boolean;
  /** Set for an attempt on a local connection. */
  local?: { connection: string; model_digest: string; elapsed_ms: number | null };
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

/** One range of one block of the original request. */
export interface SourceRange {
  id: string;
  role: "replaced" | "kept" | "evidence";
  block: string;
  start: number;
  end: number;
}

export interface Change {
  id: string;
  operation: "repeat" | "omission" | "brief";
  restored: boolean;
  sources: SourceRange[];
}

/** What was done to the run: positions and codes, never content. */
export interface ChangeRecord {
  sent: "original" | "reduced";
  reason: string;
  notes: string[];
  token_method: string;
  original_size: number;
  sent_size: number;
  changes: Change[];
  decision: "not_made" | "accepted" | "rejected";
  answer: "provider_reply" | "verified_candidate" | "checked_template" | "no_safe_output" | "not_received";
  rejection: {
    stage: "decision" | "rendering";
    checks: string[];
    attempt_id: string | null;
  } | null;
  attempt_id: string | null;
}

export type Stage = "request" | "sent" | "decision" | "response";

/** A page of `GET /traces/{id}/content`. Ranges are UTF-8 bytes of `text`. */
export interface ContentPage {
  version: string;
  text: string;
  ranges: { source: string; start: number; end: number }[];
  unlocated: string[];
  next_cursor: string | null;
  expires_at_unix_ms: number;
}

export interface Trace extends Run {
  capture: Record<Stage, CaptureState>;
  changes: ChangeRecord | null;
  attempts: Attempt[];
  timeline: Step[];
}
