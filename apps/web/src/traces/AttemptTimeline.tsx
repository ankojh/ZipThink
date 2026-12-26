import { Facts } from "./Facts";
import { count, delivery, money, reason, millis } from "./format";
import type { Attempt, Step } from "./types";

/** Each attempt with its own events, both in the server's order. */
export function AttemptTimeline({
  attempts,
  timeline,
}: {
  attempts: Attempt[];
  timeline: Step[];
}) {
  const known = new Set(attempts.map((attempt) => attempt.attempt_id));
  const start = timeline[0]?.at_unix_ms ?? 0;
  const shared = timeline.filter((step) => !step.attempt_id || !known.has(step.attempt_id));
  return (
    <>
      <h2>Attempts</h2>
      {attempts.length === 0 && <p>No attempt is recorded for this run.</p>}
      {attempts.map((attempt) => (
        <section
          key={attempt.attempt_id}
          className="attempt"
          aria-label={`Attempt ${attempt.number}`}
        >
          <h3>
            Attempt {attempt.number} <code>{attempt.attempt_id}</code>
          </h3>
          <Facts
            items={[
              ["State", attempt.state],
              ["Charge", charge(attempt.cost)],
              ...(attempt.local
                ? ([
                    ["Local connection", attempt.local.connection],
                    ["Model digest", attempt.local.model_digest],
                    ["Elapsed time (waiting included)", millis(attempt.local.elapsed_ms)],
                  ] as [string, string][])
                : []),
              ["Uncached input tokens", count(attempt.usage?.input_tokens)],
              ["Cache read tokens", count(attempt.usage?.cache_read_tokens)],
              ["Cache write tokens", count(attempt.usage?.cache_write_tokens)],
              ["Output tokens", count(attempt.usage?.output_tokens)],
              ["Reasoning tokens (part of output)", count(attempt.usage?.reasoning_tokens)],
              ...(attempt.ledger_conflict
                ? [["Ledger", "A conflict awaits review"] as [string, string]]
                : []),
            ]}
          />
          <Steps
            steps={timeline.filter((step) => step.attempt_id === attempt.attempt_id)}
            start={start}
          />
        </section>
      ))}
      <h2>Run events</h2>
      <Steps steps={shared} start={start} />
    </>
  );
}

export function charge(cost: Attempt["cost"]): string {
  if (cost.status === "known" && cost.basis === "local") {
    return `${money(cost.amount_nanousd)}: a local runtime is not priced`;
  }
  if (cost.status === "known") {
    const basis = cost.basis === "receipt" ? "confirmed by the provider" : "priced from usage";
    return `${money(cost.amount_nanousd)} known, ${basis}`;
  }
  if (cost.status === "not_sent") return `${money(cost.amount_nanousd)}: never sent`;
  const estimate =
    cost.estimated_nanousd === null ? "" : `, estimated ${money(cost.estimated_nanousd)}`;
  const status = cost.status === "pending" ? "Pending" : "Unresolved";
  return `${status}: amount unknown, held up to ${money(cost.reserved_bound_nanousd)}${estimate}`;
}

function Steps({ steps, start }: { steps: Step[]; start: number }) {
  return (
    <ol className="steps">
      {steps.map((step, index) => (
        <li key={`${step.seq}-${index}`}>
          <span className="hint">+{step.at_unix_ms - start} ms </span>
          <StepText step={step} />
        </li>
      ))}
    </ol>
  );
}

const PHASES: Record<string, string> = {
  dispatch_intent: "Sending to the provider",
  first_upstream_event: "First event from the provider",
  first_content: "First useful response",
};

/** Codes for what the provider did. Every other error is the gateway's. */
const PROVIDER = new Set(["upstream_error", "stream_error", "incomplete_stream"]);

function StepText({ step }: { step: Step }) {
  switch (step.type) {
    case "route_choice":
      return <>Route chosen: {step.model}</>;
    case "attempt":
      return <>{PHASES[step.phase ?? ""] ?? step.phase}</>;
    case "usage":
      return <>Token usage reported</>;
    case "retry":
      return <>Retry: attempt {step.number} began</>;
    case "cancellation":
      return <>{reason(step.reason_code)}</>;
    case "terminal":
      if (!step.failed) {
        return (
          <>
            Ended: {reason(step.reason_code)}. {delivery(step.delivery)}
          </>
        );
      }
      return <Failure step={step} />;
    default:
      if (step.kind === "failed") return <Failure step={step} />;
      return <>{step.kind === "admitted" ? "Run admitted" : step.kind}</>;
  }
}

function Failure({ step }: { step: Step }) {
  const who = PROVIDER.has(step.reason_code ?? "") ? "Provider" : "Gateway";
  return (
    <details className="failure">
      <summary>
        {who} error: {step.reason_code ?? "no code"}
      </summary>
      <Facts
        items={[
          ["What happened", reason(step.reason_code)],
          ["Stage", step.stage],
          // A failed capture does not end the run, so it has no delivery.
          ...(step.type === "terminal"
            ? [["Delivery", delivery(step.delivery)] as [string, string]]
            : []),
        ]}
      />
    </details>
  );
}
