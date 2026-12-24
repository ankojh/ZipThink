import { useEffect, useRef, useState } from "react";

import type { ApiError } from "../app/api";
import { QueryStatus } from "../app/QueryStatus";
import { useSession } from "../app/SessionProvider";
import { Link } from "../app/router";
import { Facts } from "../traces/Facts";
import { followJob, terminal } from "./follow";
import { ReportView } from "./ReportView";
import { TraceLink } from "./TraceLink";
import type { Status } from "./types";
import { usd, why } from "./words";

export function JobProgress({ id }: { id: string }) {
  const { api } = useSession();
  const [status, setStatus] = useState<Status>();
  const [error, setError] = useState<ApiError>();
  const [requested, setRequested] = useState(false);
  const [refused, setRefused] = useState(false);
  const follower = useRef<ReturnType<typeof followJob>>(null);

  useEffect(() => {
    const leave = new AbortController();
    follower.current = followJob(api, id, leave.signal, setStatus, setError);
    return () => leave.abort();
  }, [api, id]);

  const cancel = async () => {
    setRequested(true);
    setRefused(false);
    try {
      const path = `/zipthink/v1/compare/${encodeURIComponent(id)}/cancel`;
      follower.current?.offer(await api.request<Status>(path, { method: "POST" }));
    } catch {
      setRequested(false);
      setRefused(true);
    }
  };

  if (error?.kind === "not_found") {
    return (
      <p role="alert" className="notice error">
        This project has no job with this ID. A job of an installation that stores nothing is gone
        after a restart.
      </p>
    );
  }
  if (!status) return <QueryStatus error={error} />;

  const done = terminal(status.state);
  const finished = status.cells.filter((cell) =>
    ["completed", "failed", "unresolved", "cancelled"].includes(cell.state),
  ).length;
  const money: [string, string][] = [
    ["Settled", usd(status.cost.settled_usd)],
    ["Held for calls in flight", usd(status.cost.held_usd)],
    ["Unresolved exposure", usd(status.cost.unresolved_usd)],
  ];
  if (status.judge_cost) money.push(["Of it, judge settled", usd(status.judge_cost.settled_usd)]);

  return (
    <>
      <p>
        Job <code>{status.job_id}</code> · <Link href="/experiments/new">New comparison</Link>
      </p>
      {error && (
        <p role="alert" className="notice error">
          The connection was lost. What is shown may be old; trying again.
        </p>
      )}
      <p role="status">
        <strong>State: {status.state}.</strong> {finished} of {status.cells.length} cells finished.
      </p>
      <Facts
        items={[
          ["Mode", status.mode],
          ["Cap", status.cap ? `${usd(status.cap)} USD` : "None: offline"],
          ["Price revision", status.price_revision ?? "None: offline"],
          ...money,
        ]}
      />
      {!status.durable && (
        <p className="notice">Nothing is stored: this job will not survive a restart.</p>
      )}
      {!done && (
        <p>
          <button
            type="button"
            onClick={() => void cancel()}
            disabled={requested || status.state === "cancelling"}
          >
            {requested || status.state === "cancelling" ? "Cancellation requested" : "Cancel job"}
          </button>
        </p>
      )}
      {refused && (
        <p role="alert" className="notice error">
          The cancellation got no answer. Try again.
        </p>
      )}

      <h2>Cells</h2>
      <div className="table scroll" role="region" aria-label="Cells" tabIndex={0}>
        <table>
          <thead>
            <tr>
              <th scope="col">Cell</th>
              <th scope="col">Case</th>
              <th scope="col">Variant</th>
              <th scope="col">Repeat</th>
              <th scope="col">State</th>
              <th scope="col">Trace</th>
            </tr>
          </thead>
          <tbody>
            {status.cells.map((cell) => (
              <tr key={cell.cell}>
                <th scope="row">{cell.cell + 1}</th>
                <td>{cell.case_id}</td>
                <td>{cell.variant}</td>
                <td>{cell.repeat + 1}</td>
                <td>
                  {cell.state}
                  {cell.reason && <div className="hint">{why(cell.reason)}</div>}
                </td>
                <td>
                  <TraceLink job={id} trace={cell.trace_id} />
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      {done && <ReportView id={id} cells={status.cells} />}
    </>
  );
}
