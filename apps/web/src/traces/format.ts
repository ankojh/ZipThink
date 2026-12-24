// How stored values read on screen. A value that is not known says so.

import type { CaptureState, Costs, Delivery, Measure, Run, TaskOutcome } from "./types";

export const UNKNOWN = "Unknown";

/** Nanodollars as dollars, digit for digit as `zipthink inspect` prints them. */
export function money(nanos: number | null): string {
  if (nanos === null) return UNKNOWN;
  // A larger number was already rounded when the answer was parsed.
  if (!Number.isSafeInteger(nanos) || nanos < 0) return "Too large to show exactly";
  const digits = String(nanos).padStart(10, "0");
  return `$${digits.slice(0, -9)}.${digits.slice(-9)}`;
}

export const millis = (value: number | null) => (value === null ? UNKNOWN : `${value} ms`);

export const time = (unixMs: number) =>
  `${new Date(unixMs).toISOString().replace("T", " ").slice(0, 19)} UTC`;

export function count(measure: Measure | undefined): string {
  if (!measure || measure.state === "unknown") return UNKNOWN;
  if (measure.state === "absent") return "Not applicable";
  return measure.state === "estimated" ? `${measure.value} (estimated)` : String(measure.value);
}

export const DELIVERY: Record<Delivery, string> = {
  completed: "Completed: the whole response arrived",
  incomplete: "Incomplete: the response was cut off",
  unknown: "Unknown: the request may or may not have reached the provider",
  not_sent: "Not sent to the provider",
};

export const delivery = (value: Delivery | null | undefined) =>
  value ? DELIVERY[value] : "Unknown: no end is recorded";

const REASONS: Record<string, string> = {
  completed_transport: "The model finished its answer",
  refusal: "The model refused",
  truncated: "The answer was cut at its token limit",
  paused: "The model paused its turn",
  upstream_error: "The provider returned an error",
  stream_error: "The provider sent an error in the stream",
  incomplete_stream: "The stream stopped before it finished",
  client_disconnected: "Cancelled: the client disconnected",
  deadline: "Cancelled: the deadline passed",
  unknown_outcome: "The gateway could not tell how it ended",
  not_sent: "Nothing was sent",
};

/** A reason code in words, with the code itself. */
export const reason = (code: string | null | undefined) =>
  code ? `${REASONS[code] ?? "Other reason"} (${code})` : UNKNOWN;

export const ROUTE_REASONS: Record<string, string> = {
  caller_requested: "The caller asked for this model",
};

export const SUCCESS: Record<TaskOutcome, string> = {
  unknown: UNKNOWN,
  succeeded: "Succeeded",
  failed: "Failed",
};

export const CAPTURE: Record<CaptureState, string> = {
  captured: "Captured (not shown here)",
  expired: "Expired",
  deleted: "Deleted",
  not_captured: "Not captured",
};

/** Whether the wire shows that something went wrong. It says nothing of the task. */
export const troubled = (run: Run) =>
  run.transport.delivery !== "completed" ||
  run.transport.reason_code === "upstream_error" ||
  run.transport.reason_code === "stream_error";

/** The known subtotal with what it leaves out, as the server counted it. */
export function costLines(cost: Costs): [string, string][] {
  const lines: [string, string][] = [["Known cost", money(cost.known_nanousd)]];
  if (cost.estimated_nanousd !== null) lines.push(["Estimated", money(cost.estimated_nanousd)]);
  lines.push([
    "Unresolved charges",
    cost.unresolved_attempts === 0
      ? "None"
      : `${cost.unresolved_attempts} (held up to ${money(cost.unresolved_bound_nanousd)})`,
  ]);
  if (cost.pending_attempts) lines.push(["Pending attempts", String(cost.pending_attempts)]);
  if (cost.ledger_conflicts) {
    lines.push(["Ledger conflicts awaiting review", String(cost.ledger_conflicts)]);
  }
  return lines;
}
