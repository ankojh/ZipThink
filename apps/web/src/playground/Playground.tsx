import { useEffect, useReducer, useRef, useState, type ChangeEvent, type FormEvent } from "react";

import { ZipThinkError, type Schemas } from "@zipthink/client";
import type { BrowserClient } from "@zipthink/client/browser";

import { useQuery } from "../app/query";
import { QueryStatus } from "../app/QueryStatus";
import { Link } from "../app/router";
import { useSession } from "../app/SessionProvider";
import { money, reason as reasonWords } from "../traces/format";
import type { Costs, Trace } from "../traces/types";
import { readFiles } from "./input";
import { read } from "./sse";
import {
  blank,
  busy,
  reduce,
  submission,
  type Action,
  type Ending,
  type Preview,
  type Result,
  type State,
  type Submission,
} from "./state";

const ROOT = "/zipthink/v1/playground";
const EXAMPLE_NOTE = "Built-in example. No model is called.";

type Targets = Schemas["PlaygroundTargets"];

const WORDS: Record<string, string> = {
  missing_credential: "its API key is not set",
  no_address: "it has no address",
  no_models: "it names no model",
  stale: "The policy or setup changed after the preview. Nothing was sent. Preview again.",
  required: "A spend limit is required for the selected connection.",
  invalid_value: "A value is not valid. Check the spend limit and the policy.",
  cost_unknown: "The highest cost is unknown, so it cannot be kept under your limit.",
  above_cap: "The highest cost is above your limit.",
  request_widens_permission: "That asks for more than the policy allows.",
  too_large: "The draft is too large to send.",
  already_submitted: "This submission was already sent. It was not sent again.",
  run_not_allowed: "You may not run requests.",
};

function words(error: unknown): string {
  if (!(error instanceof ZipThinkError)) return "The gateway could not answer.";
  if (error.kind === "offline") return "The gateway could not be reached.";
  if (error.reason) return WORDS[error.reason] ?? `Refused: ${error.reason.replaceAll("_", " ")}.`;
  if (error.code) return `Refused: ${error.code.replaceAll("_", " ")}.`;
  return `The provider returned an error (HTTP ${error.status}).`;
}

const UNFINISHED: [Ending, string] = ["partial", "Partial: the answer stopped before it finished."];

/** How a run that threw ended. */
function broken(error: unknown, cancelled: boolean): [Ending, string] {
  if (cancelled) return ["cancelled", "Cancelled. The answer is not complete."];
  if (error instanceof ZipThinkError && error.kind === "truncated") return UNFINISHED;
  if (error instanceof ZipThinkError && error.kind === "offline") {
    return [
      "failed",
      "The connection failed, so the result is unknown. It was not sent again: check Sessions first.",
    ];
  }
  return ["failed", words(error)];
}

/** Sends the previewed draft once and reports what comes back. */
async function send(
  api: BrowserClient,
  body: Submission & { preview_revision: string },
  key: string,
  signal: AbortSignal,
  dispatch: (action: Action) => void,
): Promise<void> {
  let answer = "";
  let stopReason: string | undefined;
  let stopped = false;
  let refused = false;
  let failed = false;
  let ending: [Ending, string];
  try {
    const events = api.runPlayground(body, {
      idempotencyKey: key,
      signal,
      onResponse: (headers) => {
        const traceId = headers.get("x-zipthink-trace-id");
        if (traceId) dispatch({ type: "headers", key, traceId });
      },
    });
    for await (const batch of events) {
      const heard = read(batch);
      answer += heard.text;
      stopReason = heard.stopReason ?? stopReason;
      refused ||= heard.refused;
      stopped ||= heard.stopped;
      failed ||= heard.failed;
      if (heard.text) dispatch({ type: "text", key, text: heard.text });
    }
    if (signal.aborted) ending = broken(null, true);
    else if (failed) ending = ["failed", "The provider sent an error. The answer is not complete."];
    else if (!stopped) ending = UNFINISHED;
    else if (stopReason === "max_output_tokens") ending = ["cut", "Cut off at the answer's token limit."];
    else if (refused || stopReason === "content_filter") ending = ["refused", "The model refused."];
    else if (stopReason) ending = ["cut", "The provider ended the answer early."];
    else if (!answer.trim()) ending = ["partial", "The answer holds no text."];
    else ending = ["final", "Finished: the whole answer arrived."];
  } catch (error) {
    ending = broken(error, signal.aborted);
  }
  dispatch({ type: "ended", key, ending: ending[0], message: ending[1] });
}

/** Reads the run's trace until its end and cost are recorded, or gives up. */
async function follow(
  api: BrowserClient,
  traceId: string,
  signal: AbortSignal,
  found: (trace: Trace) => void,
) {
  for (let tries = 0; tries < 20 && !signal.aborted; tries += 1) {
    try {
      const trace = await api.getTrace(traceId, { signal });
      found(trace);
      if (trace.transport.reason_code !== null && trace.cost.pending_attempts === 0) return;
    } catch {
      // The run may have been refused before anything was recorded.
    }
    await new Promise((done) => setTimeout(done, 250));
  }
}

export function Playground() {
  const { api } = useSession();
  const query = useQuery<Targets>(ROOT, (signal) => api.getPlayground({ signal }), { fresh: true });
  if (query.status !== "ok") return <QueryStatus error={query.error} retry={query.reload} />;
  return <Desk setup={query.data} />;
}

function Desk({ setup }: { setup: Targets }) {
  const { api } = useSession();
  const [state, dispatch] = useReducer(reduce, undefined, () => blank());
  const [fileError, setFileError] = useState("");
  const run = useRef<AbortController | null>(null);
  const reading = useRef(new AbortController());
  const { draft, phase } = state;
  const locked = busy(phase);
  const target = setup.targets.find((t) => t.id === draft.target);
  const model = draft.model || target?.models[0] || "";

  // Leaving the page, signing out or changing project ends the run.
  useEffect(() => {
    reading.current = new AbortController();
    return () => {
      run.current?.abort();
      reading.current.abort();
    };
  }, []);

  const { key, traceId, ending } = state.result ?? {};
  useEffect(() => {
    if (!key || !traceId || !ending) return;
    const stop = new AbortController();
    void follow(api, traceId, stop.signal, (trace) => dispatch({ type: "traced", key, trace }));
    return () => stop.abort();
  }, [api, key, traceId, ending]);

  const reset = (sample: boolean) => {
    run.current?.abort();
    run.current = null;
    setFileError("");
    dispatch({ type: "reset", sample });
  };

  const attach = async (event: ChangeEvent<HTMLInputElement>) => {
    const input = event.target;
    const files = [...(input.files ?? [])];
    const { session } = state;
    setFileError("");
    try {
      const read = await readFiles(files, draft.attachments);
      dispatch({ type: "attach", session, files: read });
    } catch (error) {
      setFileError(error instanceof Error ? error.message : "The file could not be read.");
    }
    input.value = "";
  };

  const preview = async (event: FormEvent) => {
    event.preventDefault();
    const sent = submission(state, model);
    const { version } = state;
    dispatch({ type: "preview" });
    try {
      const answer = await api.previewPlayground(sent, { signal: reading.current.signal });
      dispatch({ type: "previewed", version, answer, sent });
    } catch (error) {
      dispatch({ type: "refused", version, message: words(error) });
    }
  };

  const start = () => {
    const ready = state.preview;
    // The ref refuses a second click that arrives before the button is disabled.
    if (phase !== "ready" || !ready || ready.answer.blocked || run.current) return;
    const controller = new AbortController();
    run.current = controller;
    const key = crypto.randomUUID();
    dispatch({ type: "run", key });
    const body = { ...ready.sent, preview_revision: ready.answer.revision };
    void send(api, body, key, controller.signal, dispatch).finally(() => {
      if (run.current === controller) run.current = null;
    });
  };

  const cancel = () => {
    dispatch({ type: "cancel" });
    run.current?.abort();
  };

  return (
    <>
      {draft.target === "example" && (
        <p className="notice">
          This is a test page. It answers with a built-in example and calls no model. To ask Claude
          or Codex, go to <Link href="/">ZipThink home</Link>.
        </p>
      )}
      <p>
        Draft a request, preview what it would do, then run it. No tools are sent, so nothing can act
        on your files. The draft lives in this tab only: leaving the page or reloading forgets it.
      </p>
      <p className="actions">
        <button type="button" onClick={() => reset(true)}>
          Load the sample build failure (CI-01)
        </button>
        <button type="button" onClick={() => reset(false)}>
          Reset to a blank session
        </button>
      </p>
      <Earlier state={state} />
      <form onSubmit={(event) => void preview(event)}>
        <fieldset disabled={locked}>
          <legend>Destination</legend>
          {setup.targets.map((option) => (
            <label key={option.id} className="choice">
              <input
                type="radio"
                name="target"
                checked={draft.target === option.id}
                disabled={option.reason !== null}
                onChange={() =>
                  dispatch({ type: "edit", change: { target: option.id, model: "" } })
                }
              />
              <span>
                {option.id === "example"
                  ? `Built-in example (no cost)`
                  : `Selected connection: ${option.connection}`}
                {option.reason !== null &&
                  `. Unavailable: ${WORDS[option.reason] ?? option.reason} (${option.reason}).`}
              </span>
            </label>
          ))}
          {draft.target === "example" && <p className="notice">{EXAMPLE_NOTE}</p>}
        </fieldset>
        <fieldset disabled={locked}>
          <legend>Request</legend>
          <label className="field">
            Your message
            <textarea
              rows={4}
              value={draft.text}
              onChange={(event) =>
                dispatch({ type: "edit", change: { text: event.target.value } })
              }
            />
          </label>
          <label className="field">
            Attach text files (up to 512 KiB together)
            <input
              type="file"
              multiple
              disabled={state.history.length > 0}
              onChange={(event) => void attach(event)}
            />
          </label>
          {state.history.length > 0 && (
            <p className="hint">
              Files stay with the first message. Reset to attach different ones.
            </p>
          )}
          {fileError && (
            <p role="alert" className="notice error">
              {fileError}
            </p>
          )}
          <ul className="plain" aria-label="Attachments">
            {draft.attachments.map((file, index) => (
              <li key={index}>
                {file.name} ({file.bytes} bytes){" "}
                {state.history.length === 0 && (
                  <button
                    type="button"
                    onClick={() => {
                      const attachments = draft.attachments.filter((_, at) => at !== index);
                      dispatch({ type: "edit", change: { attachments } });
                    }}
                  >
                    Remove {file.name}
                  </button>
                )}
              </li>
            ))}
          </ul>
          <label className="field">
            Model
            <select
              value={model}
              onChange={(event) =>
                dispatch({ type: "edit", change: { model: event.target.value } })
              }
            >
              {target?.models.map((name) => (
                <option key={name}>{name}</option>
              ))}
            </select>
          </label>
          <PolicyChoice
            value={draft.policy}
            onChange={(policy) => dispatch({ type: "edit", change: { policy } })}
          />
          <label className="field">
            Audience
            <select
              value={draft.audience}
              onChange={(event) => {
                const audience = event.target.value as State["draft"]["audience"];
                dispatch({ type: "edit", change: { audience } });
              }}
            >
              <option value="">As the policy says</option>
              <option value="human">Human</option>
              <option value="agent">Agent</option>
            </select>
          </label>
          <p className="hint">
            The audience is recorded with the preview. It changes nothing about the answer today.
          </p>
          {draft.target === "selected" && (
            <label className="field">
              Spend limit for one run, in USD (required)
              <input
                inputMode="decimal"
                value={draft.cap}
                onChange={(event) =>
                  dispatch({ type: "edit", change: { cap: event.target.value } })
                }
              />
            </label>
          )}
          <p className="hint">An answer is limited to {setup.max_tokens} tokens.</p>
        </fieldset>
        <button type="submit" disabled={locked || phase === "previewing" || !draft.text.trim()}>
          Preview
        </button>
      </form>
      {state.notice && (
        <p role="alert" className="notice error">
          {state.notice}
        </p>
      )}
      <p role="status" className="visually-hidden">
        {phase}
      </p>
      {state.preview && <Plan preview={state.preview.answer} sent={state.preview.sent} />}
      <p className="actions">
        <button
          type="button"
          disabled={phase !== "ready" || !!state.preview?.answer.blocked}
          onClick={start}
        >
          Run
        </button>
        {locked && (
          <button type="button" disabled={phase === "cancelling"} onClick={cancel}>
            Cancel
          </button>
        )}
      </p>
      {state.result && <Answer result={state.result} />}
    </>
  );
}

function PolicyChoice({ value, onChange }: { value: string; onChange: (id: string) => void }) {
  const { api } = useSession();
  const path = "/zipthink/v1/policies";
  const query = useQuery<{ policies?: { id: string; active: unknown; problem: unknown }[] }>(
    path,
    (signal) => api.listPolicies({ signal }),
    { fresh: true },
  );
  const usable = query.data?.policies?.filter((policy) => policy.active && !policy.problem) ?? [];
  return (
    <label className="field">
      Policy
      <select value={value} onChange={(event) => onChange(event.target.value)}>
        <option value="">The policy in force</option>
        {usable.map((policy) => (
          <option key={policy.id}>{policy.id}</option>
        ))}
      </select>
    </label>
  );
}

function Earlier({ state }: { state: State }) {
  // The latest final turn is shown with its result instead.
  const turns = state.result?.ending === "final" ? state.history.slice(0, -2) : state.history;
  if (turns.length === 0) return null;
  return (
    <section aria-label="Earlier turns">
      <h2>Earlier turns</h2>
      {turns.map((turn, index) => (
        <div key={index}>
          <h3>{turn.role === "user" ? "You" : "Answer"}</h3>
          <p className="wrap">{turn.text}</p>
        </div>
      ))}
    </section>
  );
}

function Plan({ preview, sent }: { preview: Preview; sent: Submission }) {
  const asked = sent.messages[sent.messages.length - 1]!.text;
  return (
    <section aria-label="Preview">
      <h2>Preview</h2>
      <p>Nothing has been sent yet.</p>
      <dl className="facts">
        <Fact name="Goes to">
          {preview.destination.connection} ({preview.destination.origin})
        </Fact>
        <Fact name="Model">{preview.model}</Fact>
        <Fact name="Highest cost">
          {preview.max_cost_usd === null ? "Unknown" : `$${preview.max_cost_usd}`}
        </Fact>
        <Fact name="Your limit">{preview.cap === null ? "None" : `$${preview.cap}`}</Fact>
        <Fact name="Answer limit">{preview.max_tokens} tokens</Fact>
        <Fact name="Audience">{preview.audience}</Fact>
        <Fact name="Policy revision">{preview.plan.revision.policy}</Fact>
        <Fact name="Bypass">{preview.plan.bypass ? "On" : "Off"}</Fact>
        <Fact name="Live tools">Off</Fact>
      </dl>
      {preview.blocked && (
        <p role="alert" className="notice error">
          {WORDS[preview.blocked]} This draft cannot run.
        </p>
      )}
      <h3>Your message, exactly</h3>
      <pre className="raw">{asked}</pre>
      {sent.attachments.map((file, index) => (
        <details key={index}>
          <summary>Attached separately: {file.name}</summary>
          <pre className="raw">{file.text.slice(0, 4000)}</pre>
          {file.text.length > 4000 && <p className="hint">Shown in part. All of it is sent.</p>}
        </details>
      ))}
    </section>
  );
}

function Fact({ name, children }: { name: string; children: React.ReactNode }) {
  return (
    <div>
      <dt>{name}</dt>
      <dd>{children}</dd>
    </div>
  );
}

/** An open charge is never shown as an amount spent. */
function cost(costs: Costs): string {
  if (costs.pending_attempts) return "Pending: not yet known";
  if (costs.unresolved_attempts) {
    return `Unresolved: not yet known (up to ${money(costs.unresolved_bound_nanousd)} stays held)`;
  }
  return money(costs.known_nanousd);
}

function Answer({ result }: { result: Result }) {
  const [copied, setCopied] = useState("");
  const { answer, ending, trace, traceId } = result;
  const copy = () => {
    navigator.clipboard.writeText(answer).then(
      () => setCopied("Copied."),
      () => setCopied("Copying failed. Select the text instead."),
    );
  };
  return (
    <section aria-label="Result">
      <h2>Result</h2>
      <p role="status" className="notice">
        {result.message ?? "Running…"}
      </p>
      <h3>You</h3>
      <p className="wrap">{result.asked}</p>
      <h3>{ending && ending !== "final" ? "Partial answer" : "Answer"}</h3>
      {/* Text only: an answer may quote a hostile log. */}
      <div className="wrap" data-testid="answer">
        {answer}
      </div>
      {answer && <p className="notice">Not verified: nobody has checked this answer or run a fix from it.</p>}
      {ending && (
        <>
          <dl className="facts">
            <Fact name="Cost">{trace ? cost(trace.cost) : "Unknown"}</Fact>
            <Fact name="Transport">
              {trace ? reasonWords(trace.transport.reason_code) : "Unknown"}
            </Fact>
          </dl>
          <p className="actions">
            {answer && (
              <button type="button" onClick={copy}>
                Copy answer
              </button>
            )}
            {traceId && trace && <Link href={`/traces/${traceId}`}>Open the trace</Link>}
            <span role="status">{copied}</span>
          </p>
        </>
      )}
    </section>
  );
}
