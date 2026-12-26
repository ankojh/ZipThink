import { useEffect, useRef, type RefObject } from "react";

import { Link, navigate } from "../app/router";
import { Facts } from "../traces/Facts";
import { costLines, delivery, millis, reason, ROUTE_REASONS, time, UNKNOWN } from "../traces/format";
import type { Run } from "../traces/types";
import { sessionsUrl, type Place } from "./useSessions";

export function RunSummary({
  run,
  place,
  restore,
}: {
  run: Run;
  place: Place;
  restore: RefObject<string | undefined>;
}) {
  const link = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (restore.current !== run.trace_id) return;
    restore.current = undefined;
    link.current?.querySelector("a")?.focus();
  }, [restore, run.trace_id]);
  const here = sessionsUrl({ ...place, row: run.trace_id });
  return (
    <li
      className={`run ${run.transport.delivery ?? "unrecorded"}`}
      aria-current={place.row === run.trace_id ? "true" : undefined}
    >
      <p className="reason">{reason(run.transport.reason_code)}</p>
      <Facts
        items={[
          ["Delivery", delivery(run.transport.delivery)],
          [
            "Route reason",
            run.route ? (ROUTE_REASONS[run.route.reason] ?? run.route.reason) : UNKNOWN,
          ],
          ["Policy mode", run.route?.policy_mode ?? UNKNOWN],
          ["Model", run.route?.model ?? UNKNOWN],
          ["First useful response", millis(run.timing.first_content_ms)],
          ["Total duration", millis(run.timing.total_ms)],
          ["Attempts", String(run.attempt_count)],
          ...costLines(run.cost),
        ]}
      />
      <div ref={link}>
        <Link
          href={`/traces/${encodeURIComponent(run.trace_id)}?return=${encodeURIComponent(here)}`}
          // So that the browser's Back button finds this row too.
          onClick={() => navigate(here, { replace: true })}
        >
          Trace of {time(run.created_at_unix_ms)}
          <span className="hint"> {run.trace_id}</span>
        </Link>
      </div>
    </li>
  );
}
