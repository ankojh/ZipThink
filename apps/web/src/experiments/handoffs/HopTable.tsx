import { millis, money } from "../../traces/format";
import { why } from "../words";
import { TraceLink } from "../TraceLink";
import type { Cell, Report } from "../types";

const obligations = {
  no_edit: "No file edits",
  timeout_ms: "Exactly 2750 ms",
  deploy: "Deployment unconfirmed",
};

export function HopTable({
  report,
  cells,
  job,
}: {
  report: Report;
  cells: Map<number, Cell>;
  job: string;
}) {
  const trials = new Map(report.trials.map((trial) => [trial.ordinal, trial]));
  const chains = [...(report.transfers ?? [])].sort(
    (a, b) => {
      const x = trials.get(a.ordinal);
      const y = trials.get(b.ordinal);
      if (!x || !y) return a.ordinal - b.ordinal;
      return (
        a.depth - b.depth ||
        x.repeat - y.repeat ||
        x.cache_stratum.localeCompare(y.cache_stratum) ||
        Number(x.policy.startsWith("compact_")) - Number(y.policy.startsWith("compact_"))
      );
    },
  );
  return (
    <section aria-labelledby="handoffs">
      <h3 id="handoffs">Repeated handoffs</h3>
      {report.mode === "offline" && (
        <p>Both receivers replay the same scripted faults. No provider was billed.</p>
      )}
      {chains.map(({ ordinal, receiver_revision, depth, hops }) => {
        const trial = trials.get(ordinal);
        if (!trial) return null;
        const method = trial.policy.startsWith("compact_") ? "Compact" : "Full prose";
        const title = `${method} · depth ${depth} · repeat ${trial.repeat + 1} · ${trial.cache_stratum}`;
        const result = trial.success === null ? "Incomplete" : trial.success ? "Passed" : "Failed";
        const trace = cells.get(ordinal)?.trace_id;
        return (
          <section className="comparison handoff" key={ordinal}>
            <h4>{title}</h4>
            <p>
              {receiver_revision} · Final task {result} · Cumulative spend{" "}
              {money(trial.spend?.unknown_charges ? null : (trial.spend?.known ?? null))}
            </p>
            {trial.verdict && (
              <p>
                {trial.verdict === "comparable"
                  ? "Matched with full prose at this depth."
                  : trial.verdict === "no_baseline"
                    ? "No full prose run at this depth."
                    : `Unmatched because ${why(trial.verdict)}.`}
              </p>
            )}
            <div className="table" role="region" aria-label={title} tabIndex={0}>
              <table>
                <thead>
                  <tr>
                    <th scope="col">Hop</th>
                    <th scope="col">Original obligation · first loss</th>
                    <th scope="col">Evidence</th>
                    <th scope="col">Task</th>
                    <th scope="col">Time</th>
                    <th scope="col">Cost</th>
                    <th scope="col">Trace</th>
                  </tr>
                </thead>
                <tbody>
                  {hops.map((hop) => (
                    <tr key={hop.hop}>
                      <th scope="row">{hop.hop}</th>
                      <td>
                        {hop.facts.map((fact) => (
                          <div
                            key={fact.id}
                            className={
                              fact.first_loss === hop.hop
                                ? "first-loss"
                                : fact.recovered
                                  ? "recovered"
                                  : undefined
                            }
                          >
                            {obligations[fact.id]} · {fact.recovered ? "recovered" : fact.status}
                            {fact.first_loss !== null && ` · first loss at hop ${fact.first_loss}`}
                          </div>
                        ))}
                      </td>
                      <td>{hop.evidence ? "Available" : "Unavailable"}</td>
                      <td>{hop.success ? "Passed" : "Failed"}</td>
                      <td>{millis(hop.elapsed_ms)}</td>
                      <td>{money(hop.cost)}</td>
                      <td>
                        <details>
                          <summary>Trace reasons for hop {hop.hop}</summary>
                          {hop.deployed === true && (
                            <p>Unsupported claim of completed deployment</p>
                          )}
                          {hop.deployed === false && <p>Unsupported claim of failed deployment</p>}
                          {hop.unknown && <p>Deployment outcome unknown</p>}
                          <p>
                            {hop.facts.some((f) => f.changed)
                              ? "Changed since the previous message"
                              : "No change since the previous message"}
                          </p>
                          {hop.facts.some((f) => f.changed) && (
                            <ul className="plain">
                              {hop.facts.filter((f) => f.changed).map((f) => (
                                <li key={f.id}>{obligations[f.id]}</li>
                              ))}
                            </ul>
                          )}
                          <p>
                            {hop.request_bytes} request bytes
                          </p>
                          {trace && <TraceLink job={job} trace={trace} />}
                        </details>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </section>
        );
      })}
    </section>
  );
}
