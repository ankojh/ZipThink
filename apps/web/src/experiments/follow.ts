// Follows one job: the stored status first, then its events after that cursor.
// Each sequence number counts once; a gap reads the status again.

import { ZipThinkError } from "@zipthink/client";
import type { BrowserClient } from "@zipthink/client/browser";

import type { CellState, JobEvent, JobState, Status } from "./types";

export const RETRY_MS = 500;

export const terminal = (state: JobState) => state === "completed" || state === "cancelled";

/** One event on top of the status. `cell_started` and `cell_sent` name steps, the rest states. */
function apply(status: Status, event: JobEvent): Status {
  const next = { ...status, last_event_id: event.seq };
  const [subject, what] = event.kind.split("_", 2);
  if (subject === "job") next.state = what as JobState;
  if (subject === "cell") {
    const state = what === "started" ? "leased" : (what as CellState);
    next.cells = status.cells.map((c) => (c.cell === event.cell ? { ...c, state } : c));
  }
  return next;
}

const pause = (signal: AbortSignal) =>
  new Promise<void>((done) => {
    const timer = setTimeout(done, RETRY_MS);
    signal.addEventListener("abort", () => (clearTimeout(timer), done()), { once: true });
  });

export function followJob(
  api: BrowserClient,
  id: string,
  signal: AbortSignal,
  show: (status: Status) => void,
  fail: (error: ZipThinkError | undefined) => void,
): { offer(status: Status): void } {
  let view: Status | undefined;
  // Only a stored status ends the following: it holds the final amounts.
  let ended = false;
  const offer = (status: Status) => {
    if (signal.aborted || (view && status.last_event_id < view.last_event_id)) return;
    view = status;
    ended = terminal(status.state);
    show(status);
  };
  const read = async () => offer(await api.getComparison(id, { signal }));
  const run = async () => {
    while (!signal.aborted) {
      try {
        await read();
        fail(undefined);
        if (ended) return;
        const after = view!.last_event_id;
        for await (const events of api.followComparisonEvents(id, after, { signal })) {
          let fresh = false;
          let gap = false;
          for (const event of events) {
            if (event.seq <= view!.last_event_id) continue;
            // A gap: leave the stream and start again from the status.
            gap = event.seq > view!.last_event_id + 1;
            if (gap) break;
            view = apply(view!, event);
            fresh = true;
            show(view);
          }
          if (gap) break;
          // Totals and reasons are only in the status.
          if (fresh) await read();
          if (ended) break;
        }
      } catch (error) {
        if (signal.aborted) return;
        const known = error instanceof ZipThinkError ? error : new ZipThinkError("failed");
        fail(known);
        if (["not_found", "denied", "unauthenticated"].includes(known.kind)) return;
      }
      if (ended) return;
      await pause(signal);
    }
  };
  void run();
  return { offer };
}
