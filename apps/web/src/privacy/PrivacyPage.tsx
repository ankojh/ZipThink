// What is kept and how to change it. The settings come from the configuration
// file read at start, so this page shows the lines to edit and writes nothing.

import { useState } from "react";

import { QueryStatus } from "../app/QueryStatus";
import { useSession } from "../app/SessionProvider";
import { useQuery } from "../app/query";
import { Link } from "../app/router";
import { time } from "../traces/format";
import type { RunPage } from "../traces/types";
import { DeleteContent, type Privacy } from "./DeleteContent";

const CHOICES = [
  {
    name: "Metadata only",
    text: "Run records, costs and reasons. No prompts or answers.",
    config: "policy:\n  privacy:\n    storage: metadata\n    capture_content: false",
  },
  {
    name: "No storage",
    text: "Nothing is stored: no history, no traces.",
    config: "policy:\n  privacy:\n    storage: none\n    capture_content: false",
  },
  {
    name: "Capture content",
    text: "Also the request and answer text, encrypted, for a limited time.",
    config:
      "server:\n  capture_key_env: ZIPTHINK_CAPTURE_KEY\npolicy:\n  privacy:\n    storage: metadata\n    capture_content: true",
  },
];

const hours = (ms: number) => `${Math.round(ms / 360_000) / 10} hours`;

export function PrivacyPage() {
  const { api, state } = useSession();
  const privacy = useQuery<Privacy>(
    "/zipthink/v1/privacy",
    (signal) => api.request("/zipthink/v1/privacy", { signal }),
    { fresh: true },
  );
  const project = state.phase === "signed_in" ? state.project : "";
  const data = privacy.data;
  const used = data && (data.storage === "none" ? 1 : data.capture ? 2 : 0);
  return (
    <>
      <p className="actions">
        <Link href="/settings">Back to settings</Link>
      </p>
      <p>
        These settings apply to project <code>{project}</code>. They are read from the configuration
        file when zipthink serve starts: edit it and restart to change them.
      </p>
      {!data ? (
        <QueryStatus error={privacy.error} retry={privacy.reload} />
      ) : (
        <>
          {CHOICES.map((choice, at) => (
            <section key={choice.name} aria-labelledby={`choice-${at}`}>
              <h2 id={`choice-${at}`}>
                {choice.name}
                {used === at && " (in use)"}
              </h2>
              <p>{choice.text}</p>
              <pre>
                <code>{choice.config}</code>
              </pre>
            </section>
          ))}
          <p>
            To stop capture for one workload only, set Capture content to No in its{" "}
            <Link href="/policies">policy</Link>.
          </p>
          <h2>Retention</h2>
          <ul>
            <li>
              {data.content_ttl_ms === null
                ? "No content is being captured."
                : `New content expires ${hours(data.content_ttl_ms)} after capture and can then no longer be read.`}
            </li>
            <li>
              {data.cleanup_pending === 0
                ? "No removal of stored bytes is pending."
                : `Removal of stored bytes is pending for ${data.cleanup_pending} items.`}
            </li>
            <li>
              Deleting or expiry does not reach database backups. Remove old backups yourself.
            </li>
          </ul>
        </>
      )}
      <h2>Delete captured content</h2>
      {data && !data.can_delete && (
        <p>Content cannot be deleted from here: it is read-only for you, or nothing is stored.</p>
      )}
      <Selection canDelete={data?.can_delete === true} />
    </>
  );
}

function Selection({ canDelete }: { canDelete: boolean }) {
  const { api } = useSession();
  const runs = useQuery<RunPage>(
    "/zipthink/v1/traces",
    (signal) => api.request("/zipthink/v1/traces", { signal }),
    { fresh: true },
  );
  const [selected, setSelected] = useState<string[]>([]);
  return (
    <>
      {!runs.data ? (
        <QueryStatus error={runs.error} retry={runs.reload} />
      ) : (
        <>
          <ul className="plain">
            {runs.data.items.map((run) => (
              <li key={run.trace_id}>
                <label className="choice">
                  {canDelete && (
                    <input
                      type="checkbox"
                      checked={selected.includes(run.trace_id)}
                      onChange={(event) =>
                        setSelected(
                          event.target.checked
                            ? [...selected, run.trace_id]
                            : selected.filter((id) => id !== run.trace_id),
                        )
                      }
                    />
                  )}
                  <span>
                    <code>{run.trace_id}</code>, {time(run.created_at_unix_ms)}
                  </span>
                </label>
                <Link href={`/traces/${run.trace_id}`}>Open</Link>
              </li>
            ))}
          </ul>
          <p className="hint">Recent runs only. Older ones can be deleted from their trace view.</p>
        </>
      )}
      {/* Outside the list, so that the outcome stays while the list is read again. */}
      <DeleteContent ids={selected} offer={canDelete} />
    </>
  );
}
