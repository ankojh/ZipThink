import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";

import { App } from "../src/App";
import type { Run } from "../src/traces/types";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const CURSOR = `0a.${"b".repeat(64)}`;

/** Every run and session shares one time, as the API allows. */
function run(name: string, session: string, task: string, more: Partial<Run> = {}): Run {
  return {
    trace_id: `trc_${name}`,
    run_id: `run_${name}`,
    task_id: task,
    session_id: session,
    endpoint: "v1.responses",
    created_at_unix_ms: 1_000,
    route: {
      model: "mock-small",
      policy_revision: "sha256:aa",
      policy_mode: "observe",
      reason: "caller_requested",
      alternatives: [],
    },
    transport: { delivery: "completed", reason_code: "completed_transport" },
    success: "unknown",
    timing: { first_content_ms: null, total_ms: 12 },
    attempt_count: 1,
    cost: {
      known_nanousd: 3,
      estimated_nanousd: null,
      unresolved_attempts: 0,
      unresolved_bound_nanousd: null,
      pending_attempts: 0,
      ledger_conflicts: 0,
    },
    ...more,
  };
}

const reply = (status: number, body: unknown) => new Response(JSON.stringify(body), { status });

/** A signed-in gateway whose run list is `list`. */
function gateway(list: (query: URLSearchParams, project: string) => Response | Promise<Response>) {
  const state = { project: "project-p", asked: [] as string[] };
  vi.stubGlobal("fetch", async (path: string) => {
    const url = new URL(path, "http://gateway");
    if (url.pathname === "/zipthink/v1/session") {
      return reply(200, { project_id: state.project, csrf_token: "c", expires_in_seconds: 3600 });
    }
    expect(url.pathname).toBe("/zipthink/v1/traces");
    state.asked.push(`${state.project}${url.search}`);
    return list(url.searchParams, state.project);
  });
  return state;
}

const open = (url: string) => {
  window.history.replaceState(null, "", url);
  render(<App />);
};

test("test_h02_1: a late answer never shows, and Back restores the filters and cursor", async () => {
  let release = () => {};
  const late = new Promise<void>((done) => (release = done));
  const server = gateway(async (query, project) => {
    if (project === "project-p") {
      await late;
      return reply(200, { items: [run("p", "ses_p", "task_p")], next_cursor: null });
    }
    if (query.get("cursor")) {
      return reply(200, { items: [run("q_old", "ses_q", "task_old")], next_cursor: null });
    }
    const items = [run("q1", "ses_q1", "task_q1"), run("q2", "ses_q2", "task_q2")];
    return reply(200, { items, next_cursor: CURSOR });
  });

  open("/sessions?outcome=unknown");
  await waitFor(() => expect(server.asked).toEqual(["project-p?outcome=unknown"]));
  server.project = "project-q";
  act(() => void document.dispatchEvent(new Event("visibilitychange")));
  // Equal times keep two sessions.
  await screen.findByRole("heading", { name: "Session ses_q1" });
  screen.getByRole("heading", { name: "Session ses_q2" });
  await act(async () => {
    release();
    await new Promise((done) => setTimeout(done, 20));
  });
  expect(document.body.textContent).not.toMatch(/ses_p|task_p|project-p/);

  fireEvent.click(screen.getByRole("link", { name: "Older runs" }));
  await screen.findByRole("button", { name: /Task task_old/ });
  expect(window.location.search).toBe(`?outcome=unknown&cursor=${CURSOR}`);
  fireEvent.change(screen.getByLabelText("Delivery"), { target: { value: "incomplete" } });
  fireEvent.click(screen.getByRole("button", { name: "Apply filters" }));
  // A new filter starts at the first page.
  expect(window.location.search).toBe("?delivery=incomplete&outcome=unknown");

  act(() => window.history.back());
  await waitFor(() =>
    expect(window.location.search).toBe(`?outcome=unknown&cursor=${CURSOR}`),
  );
  await screen.findByRole("button", { name: /Task task_old/ });
  expect(screen.getByLabelText<HTMLSelectElement>("Delivery").value).toBe("");
  expect(server.asked.at(-1)).toBe(`project-q?outcome=unknown&cursor=${CURSOR}`);
});

test("test_h02_2: runs group under their task, and empty, off and failed differ", async () => {
  const failed = run("turn2", "ses_1", "task_two", {
    transport: { delivery: "incomplete", reason_code: "incomplete_stream" },
    cost: { ...run("x", "s", "t").cost, known_nanousd: null, unresolved_attempts: 1 },
  });
  const runs = [run("other", "ses_1", "task_other"), failed, run("turn1", "ses_1", "task_two")];
  let answer = () => undefined as Response | undefined;
  gateway((query) => {
    const wanted = query.get("delivery");
    const items = runs
      .filter((item) => !wanted || item.transport.delivery === wanted)
      .filter(() => query.get("model") !== "none");
    return answer() ?? reply(200, { items, next_cursor: null });
  });

  open("/sessions");
  const task = await screen.findByRole("button", { name: /Task task_two/ });
  expect(screen.queryByRole("listitem")).toBeNull();
  fireEvent.click(task);
  const rows = within(screen.getByRole("list", { name: "Runs of task task_two" }));
  expect(rows.getAllByRole("listitem")).toHaveLength(2);
  const [cut, whole] = rows.getAllByRole("listitem");
  expect(cut!.textContent).toContain("Incomplete: the response was cut off");
  expect(whole!.textContent).toContain("Completed: the whole response arrived");
  expect(whole!.textContent).toContain("First useful responseUnknown");
  expect(cut!.textContent).toContain("Known costUnknown");
  expect(cut!.textContent).toContain("Unresolved charges1 (held up to Unknown)");

  fireEvent.change(screen.getByLabelText("Delivery"), { target: { value: "incomplete" } });
  fireEvent.click(screen.getByRole("button", { name: "Apply filters" }));
  await screen.findByText("1 run on this page, newest first.");
  expect(screen.queryByRole("button", { name: /task_other/ })).toBeNull();
  expect(screen.getAllByRole("listitem")).toHaveLength(1);
  expect(screen.getByRole("listitem").textContent).toContain("incomplete_stream");

  fireEvent.change(screen.getByLabelText("Model"), { target: { value: "none" } });
  fireEvent.click(screen.getByRole("button", { name: "Apply filters" }));
  await screen.findByText("No runs match these filters.");
  expect(screen.queryByRole("alert")).toBeNull();

  const press = () => fireEvent.click(screen.getByRole("button", { name: "Reload" }));
  const refuse = (status: number, code: string, field?: string) => () =>
    reply(status, { error: { code, fields: field ? [{ field, reason: "x" }] : [] } });
  answer = refuse(422, "unsupported", "storage");
  press();
  await screen.findByText(/History is turned off/);
  expect(screen.queryByRole("alert")).toBeNull();
  answer = refuse(403, "denied");
  press();
  expect((await screen.findByRole("alert")).textContent).toContain("refused");
  answer = refuse(503, "store_unavailable");
  press();
  await screen.findByText("The gateway could not answer.");
  answer = refuse(400, "malformed_request", "cursor");
  press();
  await screen.findByRole("link", { name: "Go to the first page" });
});
