import { CAPTURE } from "../traces/format";
import type { CaptureState, SourceRange, Stage } from "../traces/types";
import { EvidenceRange } from "./EvidenceRange";
import { useContent } from "./useContent";

/** One stage of a run: what is known of it, and its content when asked for. */
export function StagePanel({
  traceId,
  stage,
  title,
  status,
  capture,
  wanted = [],
}: {
  traceId: string;
  stage: Stage;
  title: string;
  status: string;
  capture: CaptureState;
  wanted?: SourceRange[];
}) {
  const content = useContent(traceId, stage);
  const { pages, busy, unavailable } = content;
  const unlocated = new Set(pages[0]?.unlocated);
  const shown = new Set(pages.flatMap((page) => page.ranges.map((range) => range.source)));
  const lost = wanted.filter((source) => unlocated.has(source.id)).length;
  const later = wanted.filter((source) => !unlocated.has(source.id) && !shown.has(source.id));
  const more = pages.length === 0 || pages.at(-1)!.next_cursor !== null;
  return (
    <section className="stage" aria-label={title}>
      <h3>{title}</h3>
      <p>{status}</p>
      {capture !== "captured" ? (
        <p className="hint">Content: {CAPTURE[capture]}</p>
      ) : (
        <>
          {unavailable && (
            <p role="alert" className="notice error">
              The content is unavailable. It may have been deleted or expired, or you may no longer
              read it.
            </p>
          )}
          {pages.length > 0 && (
            <>
              <EvidenceRange pages={pages} wanted={wanted} label={`${title}, captured text`} />
              {lost > 0 && (
                <p className="hint">
                  {lost} of the selected places cannot be located in the captured text.
                </p>
              )}
              {later.length > 0 && more && (
                <p className="hint">{later.length} of the selected places are further on.</p>
              )}
            </>
          )}
          <p className="actions">
            {more && (
              <button type="button" disabled={busy} onClick={() => void content.load()}>
                {pages.length ? "Load more" : "Show content"}
              </button>
            )}
            {(busy || pages.length > 0) && (
              <button type="button" onClick={content.close}>
                Hide content
              </button>
            )}
            {busy && <span role="status">Loading</span>}
          </p>
        </>
      )}
    </section>
  );
}
