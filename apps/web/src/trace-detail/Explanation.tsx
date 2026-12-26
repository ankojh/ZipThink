// Why the answer is what it is, and what a retry cost, before any difference.

import { charge } from "../traces/AttemptTimeline";
import { reason, UNKNOWN } from "../traces/format";
import type { ChangeRecord, Trace } from "../traces/types";

const REASONS: Record<string, string> = {
  input_reduced: "The input was shortened before it was sent",
  not_optimized: "Sent as it came: no shortening was applied",
  no_repeats: "Sent as it came: nothing repeated was found",
  no_gain: "Sent as it came: shortening would have saved nothing",
  unsupported_request: "Sent as it came: this request cannot be shortened safely",
};

export const ANSWERS: Record<ChangeRecord["answer"], string> = {
  provider_reply: "The provider's reply, as it came",
  verified_candidate: "The model's candidate, after checks",
  checked_template: "A checked template, filled by the gateway",
  no_safe_output: "No safe output",
  not_received: "None: the call failed before an answer came back",
};

export function Explanation({ trace }: { trace: Trace }) {
  const { changes: record, attempts, timeline } = trace;
  const rejection = record?.rejection;
  const rejected = attempts.find((attempt) => attempt.attempt_id === rejection?.attempt_id);
  const failure = (id: string) =>
    timeline.find((step) => step.attempt_id === id && step.failed)?.reason_code;
  return (
    <section className="explanation" aria-label="What happened">
      {!record ? (
        <p className="reason">
          What was sent and why was not recorded for this run, so it is unknown.
        </p>
      ) : rejection ? (
        <>
          <p className="reason">
            Rejected at {rejection.stage}: {rejection.checks.join(", ") || UNKNOWN}
          </p>
          <p>Delivered instead: {ANSWERS[record.answer]}.</p>
          <p>
            Cost of the rejected attempt: {rejected ? charge(rejected.cost) : UNKNOWN}
          </p>
        </>
      ) : (
        <p className="reason">
          {REASONS[record.reason] ?? `Reason code: ${record.reason}`}
        </p>
      )}
      {attempts.map((attempt, index) => {
        const retried = timeline.some(
          (step) => step.type === "retry" && step.number === attempt.number,
        );
        const before = attempts[index - 1];
        if (!retried || !before) return null;
        return (
          <p key={attempt.attempt_id}>
            Retry, attempt {attempt.number}. Why:{" "}
            {rejection && before.attempt_id === rejection.attempt_id
              ? `the result was rejected at ${rejection.stage}`
              : reason(failure(before.attempt_id))}
            . Charge: {charge(attempt.cost)}
          </p>
        );
      })}
      {record && (
        <p className="hint">
          Request: {record.original_size} bytes. Sent: {record.sent_size} bytes. These are bytes, not
          provider tokens.
        </p>
      )}
    </section>
  );
}
