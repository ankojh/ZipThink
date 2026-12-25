import { useState } from "react";

import { useSession } from "../app/SessionProvider";
import { problem } from "./model";

interface Plan {
  /** `null` if nothing could run the sample. */
  selected: { strategy: string } | null;
  primary_reason: string;
  candidates: { strategy: string; reasons: string[] }[];
}

// Synthetic, and kept in memory only: never in browser storage or the address.
const SAMPLE = JSON.stringify(
  {
    model: "mock-small",
    max_tokens: 64,
    messages: [{ role: "user", content: "Summarize: error: API_BASE_URL is not set" }],
  },
  null,
  2,
);

/** What the planner would choose. It calls no provider. */
export function Preview({ id, revision }: { id: string; revision: string | null }) {
  const { api } = useSession();
  const [sample, setSample] = useState(SAMPLE);
  const [result, setResult] = useState<{ for: string; plan?: Plan; problem?: string }>();
  const asked = `${revision} ${sample}`;
  const run = async () => {
    let request: unknown;
    try {
      request = JSON.parse(sample);
    } catch {
      setResult({ for: asked, problem: "The sample is not valid JSON." });
      return;
    }
    try {
      const plan = await api.request<Plan>("/zipthink/v1/preview", {
        method: "POST",
        body: { request, options: { policy: id, policy_revision: revision } },
      });
      setResult({ for: asked, plan });
    } catch (error) {
      setResult({ for: asked, problem: problem(error) });
    }
  };
  const shown = result?.for === asked ? result : undefined;
  return (
    <section aria-labelledby="preview-title">
      <h2 id="preview-title">Preview</h2>
      <label className="field">
        Sample request (use made-up text)
        <textarea rows={8} value={sample} onChange={(event) => setSample(event.target.value)} />
      </label>
      <p className="actions">
        <button type="button" disabled={!revision} onClick={() => void run()}>
          Preview saved revision
        </button>
        <span className="hint">
          A preview calls no provider and costs nothing.
          {!revision && " Save this draft first."}
        </span>
      </p>
      {shown?.problem && (
        <p role="alert" className="notice error">
          {shown.problem}
        </p>
      )}
      {shown?.plan && (
        <div role="status" className="notice">
          <p>
            {shown.plan.selected ? (
              <>
                Would use strategy <strong>{shown.plan.selected.strategy}</strong>
              </>
            ) : (
              "Nothing could run this sample"
            )}{" "}
            ({shown.plan.primary_reason}).
          </p>
          <ul>
            {shown.plan.candidates.map((candidate, at) => (
              <li key={at}>
                {candidate.strategy}: {candidate.reasons.join(", ") || "possible"}
              </li>
            ))}
          </ul>
        </div>
      )}
    </section>
  );
}
