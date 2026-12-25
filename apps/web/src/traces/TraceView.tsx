import { QueryStatus } from "../app/QueryStatus";
import { useSession } from "../app/SessionProvider";
import { useQuery } from "../app/query";
import { DeleteContent, type Privacy } from "../privacy/DeleteContent";
import { Link, localPath, useSearch } from "../app/router";
import { TraceDetail } from "../trace-detail/TraceDetail";
import { AttemptTimeline } from "./AttemptTimeline";
import { Facts } from "./Facts";
import {
  costLines,
  delivery,
  millis,
  reason,
  ROUTE_REASONS,
  SUCCESS,
  time,
  UNKNOWN,
} from "./format";
import type { Trace } from "./types";

/** The view this trace was opened from: the session list or an experiment. */
function returnTarget(search: string): string {
  const target = localPath(new URLSearchParams(search).get("return") ?? "/sessions");
  const known = /^\/sessions($|\?)|^\/experiments\/[A-Za-z0-9._:-]+$/.test(target);
  return known ? target : "/sessions";
}

/** One run. Content is read only when the person asks, stage by stage. */
export function TraceView({ id }: { id: string }) {
  const { api } = useSession();
  const path = `/zipthink/v1/traces/${encodeURIComponent(id)}`;
  const result = useQuery<Trace>(path, (signal) => api.request(path, { signal }), {
    fresh: true,
  });
  const back = returnTarget(useSearch());
  const trace = result.data;
  const privacy = useQuery<Privacy>(
    "/zipthink/v1/privacy",
    (signal) => api.request("/zipthink/v1/privacy", { signal }),
    { fresh: true },
  );
  const captured = trace && Object.values(trace.capture).includes("captured");
  return (
    <>
      <p className="pages">
        <Link href={back}>
          {back.startsWith("/experiments/") ? "Back to the experiment" : "Back to sessions"}
        </Link>
        <button type="button" onClick={result.reload}>
          Reload
        </button>
      </p>
      {result.error?.kind === "not_found" ? (
        <p role="alert" className="notice error">
          This project has no trace with this ID.
        </p>
      ) : (
        // A failed reload is said even while the last answer stays up.
        (!trace || result.error) && <QueryStatus error={result.error} retry={result.reload} />
      )}
      {/* Outside the trace, so that the outcome stays while the trace is read again. */}
      <DeleteContent ids={[id]} offer={Boolean(captured) && privacy.data?.can_delete === true} />
      {trace && (
        <>
          <p className={`reason run ${trace.transport.delivery ?? "unrecorded"}`}>
            {reason(trace.transport.reason_code)}
          </p>
          <Facts
            items={[
              ["Delivery", delivery(trace.transport.delivery)],
              ["Task success", SUCCESS[trace.success]],
              ["Model", trace.route?.model ?? UNKNOWN],
              [
                "Route reason",
                trace.route ? (ROUTE_REASONS[trace.route.reason] ?? trace.route.reason) : UNKNOWN,
              ],
              ["Policy mode", trace.route?.policy_mode ?? UNKNOWN],
              ["Policy revision", trace.route?.policy_revision ?? UNKNOWN],
              ["Started", time(trace.created_at_unix_ms)],
              ["First useful response", millis(trace.timing.first_content_ms)],
              ["Total duration", millis(trace.timing.total_ms)],
              ...costLines(trace.cost),
              ["Trace", trace.trace_id],
              ["Run", trace.run_id],
              ["Task", trace.task_id],
              ["Session", trace.session_id ?? "None"],
            ]}
          />
          <TraceDetail trace={trace} />
          <AttemptTimeline attempts={trace.attempts} timeline={trace.timeline} />
        </>
      )}
    </>
  );
}
