import type { RefObject } from "react";

import { SUCCESS, troubled } from "../traces/format";
import type { Run } from "../traces/types";
import { RunSummary } from "./RunSummary";
import type { Place } from "./useSessions";

/** The runs of one task that are on this page. */
export function TaskGroup({
  task,
  runs,
  open,
  toggle,
  place,
  restore,
}: {
  task: string;
  runs: Run[];
  open: boolean;
  toggle: () => void;
  place: Place;
  restore: RefObject<string | undefined>;
}) {
  const problems = runs.filter(troubled).length;
  return (
    <div className="task">
      <button type="button" aria-expanded={open} onClick={toggle}>
        <strong>Task {task}</strong>
        <span>
          {runs.length} {runs.length === 1 ? "run" : "runs"} here
          {problems > 0 && `, ${problems} not completed cleanly`}. Task success:{" "}
          {SUCCESS[runs[0]!.success]}
        </span>
      </button>
      {open && (
        <ul aria-label={`Runs of task ${task}`}>
          {runs.map((run) => (
            <RunSummary key={run.run_id} run={run} place={place} restore={restore} />
          ))}
        </ul>
      )}
    </div>
  );
}
