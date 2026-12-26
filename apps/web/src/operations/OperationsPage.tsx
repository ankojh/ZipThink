import type { Schemas } from "@zipthink/client";

import { api } from "../api";
import { QueryStatus } from "../app/QueryStatus";
import { useQuery } from "../app/query";
import { Link } from "../app/router";
import { millis, money, time, UNKNOWN } from "../traces/format";

type Snapshot = Schemas["OperationSnapshot"];

const UNAVAILABLE = "Unavailable: nothing is stored";

const ALERTS: Record<Snapshot["alerts"][number]["name"], string> = {
  unknown_spend: "Unknown spend rising",
  throttling: "Calls waiting",
  stuck_cleanup: "Deletion not finishing",
  database_pressure: "Database pressure",
  policy_errors: "Policy errors",
};

const read = (signal: AbortSignal) => api.getOperations({ signal });

export function OperationsPage() {
  // Read again on each visit, and never kept once the gateway refuses.
  const query = useQuery("operations", read, { fresh: true });
  return (
    <>
      <p>
        <button type="button" onClick={query.reload}>
          Refresh
        </button>
      </p>
      {query.status === "ok" ? (
        <Figures data={query.data} />
      ) : (
        <QueryStatus error={query.error} retry={query.reload} />
      )}
    </>
  );
}

function Facts({ title, rows }: { title: string; rows: [string, string | number][] }) {
  return (
    <section aria-label={title}>
      <h2>{title}</h2>
      <dl className="facts">
        {rows.map(([label, value]) => (
          <div key={label}>
            <dt>{label}</dt>
            <dd>{value}</dd>
          </div>
        ))}
      </dl>
    </section>
  );
}

function Figures({ data }: { data: Snapshot }) {
  const { readiness, queue, attempts, failures, spend, held, fallback, bypass, cache } = data;
  const changed =
    bypass.changed_at_unix_ms === null ? "never changed" : time(bypass.changed_at_unix_ms);
  return (
    <>
      <p role="status">
        As of {time(data.window.at_unix_ms)}. Counts are since {time(data.window.since_unix_ms)};
        money is all the ledger holds.
      </p>
      <Facts
        title="Readiness"
        rows={[
          ["Connection", readiness.connection === "ready" ? "Ready" : "Not ready"],
          ["Storage", readiness.storage],
          ["Provider", readiness.provider],
          [
            "Bypass",
            `${bypass.enabled ? "On" : "Off"}, revision ${bypass.revision}, ${changed}`,
          ],
        ]}
      />
      <section aria-label="Alerts">
        <h2>Alerts</h2>
        <table>
          <thead>
            <tr>
              <th>Alert</th>
              <th>State</th>
              <th>Now / threshold</th>
              <th>Runbook</th>
            </tr>
          </thead>
          <tbody>
            {data.alerts.map((alert) => (
              <tr key={alert.name}>
                <td>{ALERTS[alert.name]}</td>
                <td>{alert.state === "firing" ? <strong>firing</strong> : alert.state}</td>
                <td>
                  {alert.value ?? UNKNOWN} / {alert.threshold} over {alert.window_seconds} s
                </td>
                <td>
                  <code>{alert.runbook}</code>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </section>
      <Facts
        title="Cost"
        rows={[
          ["Confirmed spend", spend ? money(spend.confirmed_nanousd) : UNAVAILABLE],
          ["Held for calls in progress", held ? money(held.in_progress_nanousd) : UNAVAILABLE],
          ["Unknown exposure", held ? money(held.unknown_nanousd) : UNAVAILABLE],
          ["Attempts with unknown cost", held ? held.unknown_attempts : UNAVAILABLE],
        ]}
      />
      <Facts
        title="Queue"
        rows={[
          ["Open connections", `${queue.running} of ${queue.limit_global}`],
          ["Saturation", `${queue.saturation_percent}%`],
          ["Waiting live calls", queue.queued_live],
          ["Waiting job calls", queue.queued_jobs],
          ["Turned away", queue.overloaded],
          ["Waited too long", queue.expired],
        ]}
      />
      <Facts
        title="Requests"
        rows={[
          ["Runs admitted", attempts.runs_admitted],
          ["Runs per minute", attempts.runs_per_minute],
          ["Delivered", attempts.runs_delivered],
          ["Failed", attempts.runs_failed],
          ["Caller left", attempts.runs_client_gone],
          ["Attempts sent", attempts.dispatched],
          ["Retries", `${attempts.retries} (${attempts.retry_percent}% of attempts)`],
          ["Fallbacks", `${fallback.attempts} (${fallback.percent}% of attempts)`],
          ["Refused", failures.refusals],
          ["Rejected transforms", failures.rejected_transforms],
          ["Deletion backlog", data.purge_pending ?? UNAVAILABLE],
          [
            "Cache reads",
            `${cache.cache_read_tokens} read, ${cache.cache_write_tokens} written, ${cache.input_tokens} uncached input tokens; ${cache.unreported_runs} runs unreported`,
          ],
        ]}
      />
      <Facts
        title="Latency"
        rows={data.latency.map((figure) => [
          `${figure.name.replaceAll("_", " ")} (${figure.protocol.replaceAll("_", " ")})`,
          `mean ${millis(figure.mean_ms)}, 95% under ${millis(figure.p95_under_ms)}, ${figure.count} measured`,
        ])}
      />
      {failures.recent_traces.length > 0 && (
        <section aria-label="Recent failures">
          <h2>Recent failures</h2>
          <ul>
            {failures.recent_traces.map((id) => (
              <li key={id}>
                <Link href={`/traces/${id}`}>{id}</Link>
              </li>
            ))}
          </ul>
        </section>
      )}
      <p>
        {data.export
          ? "Metrics can be pulled from /zipthink/v1/metrics."
          : "Metrics export is off."}
      </p>
    </>
  );
}
