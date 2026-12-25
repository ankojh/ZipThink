// What was stored and what was active. Rolling back shows the effective
// difference first and names the active revision it expects.

import { useState } from "react";

import { QueryStatus } from "../app/QueryStatus";
import { useSession } from "../app/SessionProvider";
import { useQuery } from "../app/query";
import { Link } from "../app/router";
import { DiffTable } from "./DiffTable";
import {
  exportPath,
  policyPath,
  problem,
  short,
  VERSION,
  type Checked,
  type Shown,
  type Sourced,
} from "./model";

interface Compared {
  revision: string;
  active: string;
  before: Sourced[];
  after: Sourced[];
}

export function Revisions({ id }: { id: string }) {
  const { api } = useSession();
  const result = useQuery<Shown>(policyPath(id), (signal) => api.request(policyPath(id), { signal }), {
    fresh: true,
  });
  const [compared, setCompared] = useState<Compared>();
  const [message, setMessage] = useState("");
  if (result.status !== "ok") return <QueryStatus error={result.error} retry={result.reload} />;
  const { active, revisions, history, version } = result.data;
  const writable = version === VERSION;
  const wasActive = new Set(history.map((event) => event.revision));

  const effective = async (revision: string) => {
    const document = await api.request(exportPath(id, revision));
    const path = `${policyPath(id)}/validate`;
    return (await api.request<Checked>(path, { method: "POST", body: document })).effective;
  };
  const compare = async (revision: string) => {
    if (!active) return;
    setMessage("");
    try {
      const [before, after] = await Promise.all([effective(active), effective(revision)]);
      setCompared({ revision, active, before, after });
    } catch (error) {
      setMessage(problem(error));
    }
  };
  const strategy = (values: Sourced[]) => values.find((v) => v.field === "strategy")?.value;
  const rollBack = async (chosen: Compared) => {
    setMessage("");
    try {
      await api.request(`${policyPath(id)}/rollback`, {
        method: "POST",
        body: { revision: chosen.revision, expected_active: chosen.active },
      });
      setMessage(
        `Rolled back. Strategy before: ${String(strategy(chosen.before))}. Strategy now: ${String(strategy(chosen.after))}.`,
      );
    } catch (error) {
      setMessage(problem(error));
    }
    setCompared(undefined);
    result.reload();
  };
  // A comparison with a revision that is no longer active is not shown.
  const shown = compared?.active === active ? compared : undefined;
  return (
    <>
      <p className="actions">
        <Link href={`/policies/${id}`}>Back to the editor</Link>
      </p>
      <p role="status">{message}</p>
      <div className="table">
        <table>
          <caption>Revisions, newest first</caption>
          <thead>
            <tr>
              <th scope="col">Revision</th>
              <th scope="col">Saved</th>
              <th scope="col">State</th>
              <th scope="col">Actions</th>
            </tr>
          </thead>
          <tbody>
            {revisions.map((item) => (
              <tr key={item.revision}>
                <th scope="row">
                  <code>{short(item.revision)}</code>
                </th>
                <td>
                  {new Date(item.created_at_unix_ms).toLocaleString()} by {item.actor} (
                  {item.reason_code})
                </td>
                <td>
                  {item.revision === active
                    ? "active"
                    : wasActive.has(item.revision)
                      ? "was active"
                      : "never active"}
                </td>
                <td>
                  <span className="actions">
                    <a href={exportPath(id, item.revision)} download={`${id}.json`}>
                      Export
                    </a>
                    <Link href={`/policies/${id}?revision=${encodeURIComponent(item.revision)}`}>
                      Edit from this
                    </Link>
                    {active && item.revision !== active && (
                      <button type="button" onClick={() => void compare(item.revision)}>
                        Compare with active
                      </button>
                    )}
                  </span>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {shown && (
        <>
          <DiffTable
            caption={`Effective settings: active and ${short(shown.revision)}`}
            heads={["Active now", "That revision"]}
            before={shown.before}
            after={shown.after}
          />
          {writable && wasActive.has(shown.revision) ? (
            <button type="button" onClick={() => void rollBack(shown)}>
              Roll back to {short(shown.revision)}
            </button>
          ) : (
            <p className="hint">Only a revision that was active can be rolled back to.</p>
          )}
        </>
      )}
    </>
  );
}
