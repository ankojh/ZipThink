// The server's report as it is: nothing here adds, divides or ranks.

import { QueryStatus } from "../app/QueryStatus";
import { useSession } from "../app/SessionProvider";
import { useQuery } from "../app/query";
import { Facts } from "../traces/Facts";
import { millis, money } from "../traces/format";
import { HopTable } from "./handoffs/HopTable";
import { download } from "./export";
import { TraceLink } from "./TraceLink";
import type { Arm, Cell, Group, Interval, Quotient, Report, Spend } from "./types";
import { unavailable, why } from "./words";

const spent = (spend: Spend | null) => {
  if (!spend) return "Not billed per request";
  if (!spend.unknown_charges) return money(spend.known);
  return (
    `At least ${money(spend.known)}; ${spend.unknown_charges} charges unknown ` +
    `(bounded part up to ${money(spend.unresolved_bound)})`
  );
};

/** A signed decimal string said as a direction, such as `36.47% lower cost`. */
function direction(q: Quotient, unit: string, up: string, down: string): string {
  if (!q.value) return unavailable(q.reason);
  const { decimal, numerator } = q.value;
  if (numerator === 0) return "No difference";
  return `${decimal.replace("-", "")}${unit} ${numerator > 0 ? up : down}`;
}

const range = (i: Interval, unit: string) =>
  i.lower === null || i.upper === null ? unavailable(i.reason) : `${i.lower} to ${i.upper}${unit}`;

export function ReportView({ id, cells }: { id: string; cells: Cell[] }) {
  const { api } = useSession();
  const path = `/zipthink/v1/reports/${encodeURIComponent(id)}`;
  const result = useQuery<Report>(path, (signal) => api.getReport(id, { signal }), {
    fresh: true,
  });
  return (
    <section aria-labelledby="report">
      <h2 id="report">Report</h2>
      {result.data ? (
        <Body report={result.data} cells={cells} job={id} />
      ) : (
        <QueryStatus error={result.error} retry={result.reload} />
      )}
    </section>
  );
}

function Body({ report, cells, job }: { report: Report; cells: Cell[]; job: string }) {
  const c = report.completeness;
  const arms = [...report.arms, ...report.subscription, ...report.local];
  const failures = report.trials.filter(
    (trial) => trial.success === false || ["failed", "unresolved", "cancelled"].includes(trial.state),
  );
  const at = new Map(cells.map((cell) => [cell.cell, cell]));
  return (
    <>
      {report.label !== "metered" && (
        <p className="notice">
          <strong>This report {report.label}.</strong> It comes from {report.evidence} runs, which
          check the harness and say nothing about real cost.
        </p>
      )}
      {!c.complete && (
        <p className="notice error">
          <strong>Incomplete results:</strong> {c.completed} of {c.cells} cells completed, {c.failed}{" "}
          failed, {c.unresolved} unresolved, {c.cancelled} cancelled, {c.pending} pending. A missing
          result is not zero savings.
        </p>
      )}
      <Facts
        items={[
          ["Spent by the policies", spent(report.policy_spend)],
          ["Job overhead (judge)", spent(report.job_overhead)],
          ["Whole job bill", spent(report.job_bill)],
          ["Results without a score", String(c.missing_outcomes)],
        ]}
      />

      {report.transfers?.length ? (
        <HopTable report={report} cells={at} job={job} />
      ) : (
        <h3>Comparisons with direct</h3>
      )}
      {!report.transfers?.length && report.groups.length === 0 && (
        <p>There is nothing to compare with direct.</p>
      )}
      {report.groups.map((group) => (
        <Comparison
          key={`${group.workload} ${group.policy} ${group.model} ${group.cache_stratum}`}
          group={group}
          confidence={report.method.confidence_percent}
        />
      ))}

      <h3>All arms</h3>
      <div className="table" role="region" aria-label="All arms" tabIndex={0}>
        <table>
          <thead>
            <tr>
              <th scope="col">Policy</th>
              <th scope="col">Results</th>
              <th scope="col">Spend</th>
              <th scope="col">Cost per success</th>
              <th scope="col">p95 end to end</th>
            </tr>
          </thead>
          <tbody>
            {arms.map((arm) => (
              <tr key={`${arm.policy} ${arm.billing_basis}`}>
                <th scope="row">{arm.policy}</th>
                <td>{results(arm)}</td>
                <td>{spent(arm.spend)}</td>
                <td>
                  {arm.cost_per_success_usd.value
                    ? `$${arm.cost_per_success_usd.value.decimal}`
                    : unavailable(arm.cost_per_success_usd.reason)}
                </td>
                <td>{millis(arm.end_to_end.p95_ms)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      <h3>Failures</h3>
      {failures.length === 0 ? (
        <p>No cell is recorded as failed. Cells without a score are not counted as successes.</p>
      ) : (
        <div className="table scroll" role="region" aria-label="Failures" tabIndex={0}>
          <table>
            <thead>
              <tr>
                <th scope="col">Case</th>
                <th scope="col">Policy</th>
                <th scope="col">What failed</th>
                <th scope="col">Trace</th>
              </tr>
            </thead>
            <tbody>
              {failures.map((trial) => {
                const cell = at.get(trial.ordinal);
                return (
                  <tr key={trial.ordinal}>
                    <th scope="row">{trial.case_id}</th>
                    <td>{trial.policy}</td>
                    <td>
                      {trial.state === "completed" ? "A quality check failed" : trial.state}
                      {cell?.reason && <div className="hint">{why(cell.reason)}</div>}
                    </td>
                    <td>
                      <TraceLink job={job} trace={cell?.trace_id} />
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}

      <p>
        <button type="button" onClick={() => download(report)}>
          Export metadata (JSON)
        </button>
      </p>
      <p className="hint">The export holds no prompt, answer or reviewer data.</p>
    </>
  );
}

const results = (arm: Arm) =>
  `${arm.successes} succeeded, ${arm.failures} failed, ${arm.missing_outcomes} unscored ` +
  `of ${arm.tasks}${arm.critical_failures ? `; ${arm.critical_failures} critical` : ""}`;

function Comparison({ group, confidence }: { group: Group; confidence: number }) {
  const { direct, candidate, promotion, uncertainty } = group;
  const name = `${group.policy} on ${group.workload.replaceAll("_", " ")}`;
  const ratio = group.p95_end_to_end_ratio;
  return (
    <section aria-label={name} className="comparison">
      <h4>{name}</h4>
      {/* Eligibility comes first: a cheaper arm that is not eligible has not won. */}
      {promotion.eligible ? (
        <p>Eligible for promotion.</p>
      ) : (
        <div className="notice error">
          <p>
            <strong>Not eligible for promotion, whatever it costs:</strong>
          </p>
          <ul>
            {promotion.reasons.map((reason) => (
              <li key={reason}>{why(reason)}</li>
            ))}
          </ul>
        </div>
      )}
      <p className="hint">
        {group.comparison === "model_change" ? "Model change" : "Compression"}; model{" "}
        {group.baseline_model ?? "unknown"} to {group.model}; cache {group.cache_stratum}.
      </p>
      <div className="table" role="region" aria-label={`Measures of ${name}`} tabIndex={0}>
        <table>
          <thead>
            <tr>
              <th scope="col">Measure</th>
              <th scope="col">Change from direct</th>
              <th scope="col">{confidence}% interval</th>
              <th scope="col">direct</th>
              <th scope="col">{group.policy}</th>
            </tr>
          </thead>
          <tbody>
            <tr>
              <th scope="row">Matched cost</th>
              <td>{direction(group.savings_percent, "%", "lower cost", "higher cost")}</td>
              <td>{range(uncertainty.savings_percent, "% saved")}</td>
              <td>{direct ? spent(direct.spend) : "No baseline"}</td>
              <td>{spent(candidate.spend)}</td>
            </tr>
            <tr>
              <th scope="row">Success</th>
              <td>
                {direction(
                  group.success_change_points,
                  " points",
                  "higher success",
                  "lower success",
                )}
              </td>
              <td>{range(uncertainty.success_change_points, " points")}</td>
              <td>{direct ? results(direct) : "No baseline"}</td>
              <td>{results(candidate)}</td>
            </tr>
            <tr>
              <th scope="row">p95 end to end</th>
              <td>{ratio.value ? `${ratio.value.decimal} × direct` : unavailable(ratio.reason)}</td>
              <td>{range(uncertainty.p95_end_to_end_ratio, " × direct")}</td>
              <td>{direct ? millis(direct.end_to_end.p95_ms) : "No baseline"}</td>
              <td>{millis(candidate.end_to_end.p95_ms)}</td>
            </tr>
          </tbody>
        </table>
      </div>
      <p className="hint">
        {group.matched_pairs} matched pairs, {group.unmatched_pairs} unmatched,{" "}
        {group.independent_families} independent families. Excluded:{" "}
        {group.exclusions.length
          ? group.exclusions.map((e) => `${e.count} (${why(e.reason)})`).join(", ")
          : "none"}
        .
      </p>
    </section>
  );
}
