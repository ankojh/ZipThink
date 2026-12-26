import { Link } from "../app/router";

/** A link only where the API names a stored trace. */
export function TraceLink({ job, trace }: { job: string; trace?: string }) {
  if (!trace) return <>Not available</>;
  const back = encodeURIComponent(`/experiments/${job}`);
  return (
    <Link href={`/traces/${encodeURIComponent(trace)}?return=${back}`}>
      Open trace<span className="visually-hidden"> {trace}</span>
    </Link>
  );
}
