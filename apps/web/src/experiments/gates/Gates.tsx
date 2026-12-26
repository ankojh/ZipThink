// The promotion records of one workload. Every verdict and reason is the
// gateway's own, as `zipthink policy promotions` prints it.

import { useState } from "react";
import type { Schemas } from "@zipthink/client";

import { useSession } from "../../app/SessionProvider";
import { problem, short } from "../../policies/model";

export function Gates({
  workload,
  records,
  reload,
}: {
  workload: string;
  records: Schemas["PromotionList"] | undefined;
  reload: () => void;
}) {
  const { api } = useSession();
  const [message, setMessage] = useState("");
  const mine = records?.promotions.filter((record) => record.policy_id === workload) ?? [];
  if (mine.length === 0) return null;

  const report = async (id: string) => {
    setMessage("");
    try {
      await api.reportCriticalEvent(id, {});
      setMessage("Reported. No new request of this workload is optimized under this record.");
    } catch (error) {
      setMessage(problem(error));
    }
    reload();
  };

  return (
    <section aria-labelledby="gates-title">
      <h2 id="gates-title">Promotion records</h2>
      <p role="status">{message}</p>
      {mine.map((record) => (
        <article key={record.id} aria-label={record.id}>
          <h3>
            <code>{record.id}</code>
          </h3>
          <p>
            Revision <code>{short(record.revision)}</code>. Evidence: {record.evidence ?? "none"}.
            Decision: {record.decision?.verdict ?? "no study"}.{record.active ? " Active." : ""}
          </p>
          <ul>
            {record.decision?.checks
              .filter((check) => check.verdict !== "pass")
              .map((check) => (
                <li key={check.name}>
                  Check <code>{check.name}</code>: {check.verdict} <code>{check.reason}</code>
                </li>
              ))}
            {record.blockers.map((blocker) => (
              <li key={blocker}>
                Blocked: <code>{blocker}</code>
              </li>
            ))}
          </ul>
          {record.cohort && (
            <p>
              Cohort: {record.cohort.basis_points / 100}% of tasks, {record.cohort.runs} optimized
              runs counted.
              {record.cohort.paused ? ` Paused: ${record.cohort.paused}.` : ""}
            </p>
          )}
          {!record.invalidated && (
            <button type="button" onClick={() => void report(record.id)}>
              Report critical failure
            </button>
          )}
        </article>
      ))}
    </section>
  );
}
