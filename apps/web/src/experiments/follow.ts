// Follows one job: the stored status first, then its events after that cursor.
// Each sequence number counts once; a gap reads the status again.

import { ApiError, type ApiClient } from "../app/api";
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

/** Whole `data:` payloads of the server-sent frames read so far. */
function frames(): (text: string) => JobEvent[] {
  let buffer = "";
  return (text) => {
    buffer += text;
    const blocks = buffer.split("\n\n");
    buffer = blocks.pop()!;
    return blocks.flatMap((block) => {
      const data = block.split("\n").find((line) => line.startsWith("data: "));
      return data ? [JSON.parse(data.slice(6)) as JobEvent] : [];
    });
  };
}

const pause = (signal: AbortSignal) =>
  new Promise<void>((done) => {
    const timer = setTimeout(done, RETRY_MS);
    signal.addEventListener("abort", () => (clearTimeout(timer), done()), { once: true });
  });

export function followJob(
  api: ApiClient,
  id: string,
  signal: AbortSignal,
  show: (status: Status) => void,
  fail: (error: ApiError | undefined) => void,
): { offer(status: Status): void } {
  const path = `/zipthink/v1/compare/${encodeURIComponent(id)}`;
  let view: Status | undefined;
  // Only a stored status ends the following: it holds the final amounts.
  let ended = false;
  const offer = (status: Status) => {
    if (signal.aborted || (view && status.last_event_id < view.last_event_id)) return;
    view = status;
    ended = terminal(status.state);
    show(status);
  };
  const read = async () => offer(await api.request<Status>(path, { signal }));
  const run = async () => {
    while (!signal.aborted) {
      try {
        await read();
        fail(undefined);
        if (ended) return;
        const parse = frames();
        await api.stream(`${path}/events?after=${view!.last_event_id}`, signal, async (text) => {
          let fresh = false;
          for (const event of parse(text)) {
            if (event.seq <= view!.last_event_id) continue;
            // A gap: leave the stream and start again from the status.
            if (event.seq > view!.last_event_id + 1) return false;
            view = apply(view!, event);
            fresh = true;
            show(view);
          }
          // Totals and reasons are only in the status.
          if (fresh) await read();
          return !ended;
        });
      } catch (error) {
        if (signal.aborted) return;
        const known = error instanceof ApiError ? error : new ApiError("failed");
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
