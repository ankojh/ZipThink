import { useEffect, useRef, useState } from "react";

import { QueryStatus } from "../app/QueryStatus";
import { useSession } from "../app/SessionProvider";
import { Link, navigate } from "../app/router";
import { DELIVERY, SUCCESS } from "../traces/format";
import type { Run } from "../traces/types";
import { TaskGroup } from "./TaskGroup";
import { FILTERS, readPlace, sessionsUrl, useSessions, type Filters } from "./useSessions";

interface Session {
  id: string | null;
  tasks: Map<string, Run[]>;
}

/** By session, then task. Each appears where its first run does, in API order. */
function group(runs: Run[]): Session[] {
  const sessions = new Map<string | null, Session>();
  for (const run of runs) {
    let session = sessions.get(run.session_id);
    if (!session) {
      session = { id: run.session_id, tasks: new Map() };
      sessions.set(run.session_id, session);
    }
    const task = session.tasks.get(run.task_id);
    if (task) task.push(run);
    else session.tasks.set(run.task_id, [run]);
  }
  return [...sessions.values()];
}

export function SessionList() {
  const { state } = useSession();
  const { place, result } = useSessions();
  const [toggled, setToggled] = useState(() => new Map<string, boolean>());
  // Focus goes to the row last opened, once, when the list first shows.
  const restore = useRef(place.row);
  const status = useRef<HTMLParagraphElement>(null);
  const cursor = useRef(place.cursor);
  useEffect(() => {
    // The link that changed the page is gone, so focus goes to what replaced it.
    if (cursor.current !== place.cursor) status.current?.focus();
    cursor.current = place.cursor;
  }, [place.cursor]);

  const filtered = Object.keys(place.filters).length > 0;
  const runs = result.data?.items;
  let summary = "Loading…";
  if (result.status === "error") summary = "";
  else if (runs?.length === 0) {
    summary = filtered ? "No runs match these filters." : "No runs are recorded yet.";
  } else if (runs) {
    summary = `${runs.length} ${runs.length === 1 ? "run" : "runs"} on this page, newest first.`;
  }
  const staleCursor = result.error?.field === "cursor";

  return (
    <>
      <p className="hint">
        Project <code>{state.phase === "signed_in" && state.project}</code>. Times are UTC.
      </p>
      <FilterForm filters={place.filters} />
      <p>
        <button type="button" onClick={result.reload}>
          Reload
        </button>
      </p>
      <p ref={status} role="status" tabIndex={-1}>
        {summary}
      </p>
      {staleCursor ? (
        <div role="alert" className="notice error">
          <p>This page link is no longer valid. Cursors end when the gateway restarts.</p>
          <Link href={sessionsUrl({ filters: place.filters })}>Go to the first page</Link>
        </div>
      ) : (
        result.error && <QueryStatus error={result.error} retry={result.reload} />
      )}
      {runs &&
        group(runs).map((session) => (
          <section key={session.id ?? ""}>
            <h2>{session.id === null ? "No session" : `Session ${session.id}`}</h2>
            {[...session.tasks].map(([task, taskRuns]) => {
              const open =
                toggled.get(task) ?? taskRuns.some((run) => run.trace_id === place.row);
              return (
                <TaskGroup
                  key={task}
                  task={task}
                  runs={taskRuns}
                  open={open}
                  toggle={() => setToggled(new Map(toggled).set(task, !open))}
                  place={place}
                  restore={restore}
                />
              );
            })}
          </section>
        ))}
      {runs && (
        <nav aria-label="Pages" className="pages">
          {place.cursor && (
            <Link href={sessionsUrl({ filters: place.filters })}>First page</Link>
          )}
          {result.data?.next_cursor && (
            <Link
              href={sessionsUrl({ filters: place.filters, cursor: result.data.next_cursor })}
            >
              Older runs
            </Link>
          )}
        </nav>
      )}
    </>
  );
}

const CHOICES = [
  ["delivery", "Delivery", DELIVERY],
  ["outcome", "Task success", SUCCESS],
] as const;

const TIMES = [
  ["from", "From (UTC)"],
  ["to", "Before (UTC)"],
] as const;

/** UTC milliseconds as the value of a `datetime-local` field, and back. */
const toField = (ms: string) => {
  const date = new Date(Number(ms));
  return Number.isNaN(date.getTime()) ? "" : date.toISOString().slice(0, 16);
};
const fromField = (value: string) => {
  const ms = Date.parse(`${value}Z`);
  return ms >= 0 ? String(ms) : "";
};

function FilterForm({ filters }: { filters: Filters }) {
  const applied = sessionsUrl({ filters });
  const fields = () =>
    Object.fromEntries(
      FILTERS.map((name) => {
        const value = filters[name] ?? "";
        const time = name === "from" || name === "to";
        return [name, time && value ? toField(value) : value];
      }),
    ) as Record<(typeof FILTERS)[number], string>;
  const [draft, setDraft] = useState(() => ({ applied, values: fields() }));
  // Back and forward change the URL under the form.
  if (draft.applied !== applied) setDraft({ applied, values: fields() });
  const set = (name: keyof Filters, value: string) =>
    setDraft({ ...draft, values: { ...draft.values, [name]: value } });

  return (
    <form
      className="filters"
      aria-label="Filters"
      onSubmit={(event) => {
        event.preventDefault();
        const next = new URLSearchParams();
        for (const name of FILTERS) {
          const value = draft.values[name].trim();
          const time = name === "from" || name === "to";
          if (value) next.set(name, time ? fromField(value) : value);
        }
        // Checked the same way as a typed URL. The cursor belongs to the old filters.
        navigate(sessionsUrl({ filters: readPlace(next.toString()).filters }));
      }}
    >
      <label>
        Model
        <input
          value={draft.values.model}
          onChange={(event) => set("model", event.target.value)}
          pattern="\s*[A-Za-z0-9._:\/@\-]{1,200}\s*"
          title="An exact model name"
        />
      </label>
      <label>
        Policy revision
        <input
          value={draft.values.policy}
          onChange={(event) => set("policy", event.target.value)}
          pattern="\s*[A-Za-z0-9._:\-]{1,128}\s*"
          title="The full revision, as a trace shows it"
        />
      </label>
      {CHOICES.map(([name, label, words]) => (
        <label key={name}>
          {label}
          <select value={draft.values[name]} onChange={(event) => set(name, event.target.value)}>
            <option value="">Any</option>
            {Object.entries(words).map(([value, text]) => (
              <option key={value} value={value}>
                {text.split(":")[0]}
              </option>
            ))}
          </select>
        </label>
      ))}
      {TIMES.map(([name, label]) => (
        <label key={name}>
          {label}
          <input
            type="datetime-local"
            value={draft.values[name]}
            onChange={(event) => set(name, event.target.value)}
          />
        </label>
      ))}
      <div className="actions">
        <button type="submit">Apply filters</button>
        <button type="button" onClick={() => navigate("/sessions")}>
          Clear
        </button>
      </div>
    </form>
  );
}
