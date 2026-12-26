import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";

import report from "../../../contracts/v1/examples/report.json";
import { App } from "../src/App";
import type { CellState, Status } from "../src/experiments/types";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const reply = (status: number, body: unknown) => new Response(JSON.stringify(body), { status });

type Route = (url: URL, init: RequestInit) => Response | Promise<Response>;

/** A signed-in gateway; `route` answers everything but the session. */
function gateway(route: Route) {
  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    const url = new URL(path, "http://gateway");
    return url.pathname === "/zipthink/v1/session"
      ? reply(200, { project_id: "p", csrf_token: "c", expires_in_seconds: 3600 })
      : route(url, init);
  });
}

const open = (url: string) => {
  window.history.replaceState(null, "", url);
  render(<App />);
};

const variant = (id: string) => ({
  id,
  modes: ["offline", "paid"],
  group: "compression",
  model: "mock-small",
  priced: true,
});

test("test_h03_1: the grid size, one job for a double click, a cap for paid, a named field", async () => {
  const posts: { key: string; body: Record<string, unknown> }[] = [];
  let release = () => {};
  const slow = new Promise<void>((done) => (release = done));
  gateway(async (url, init) => {
    if (url.pathname === "/zipthink/v1/suites") {
      return reply(200, {
        suites: [{ digest: "sha256:aa", suite_id: "two", revision: 1, case_count: 2 }],
        variants: ["direct", "brevity", "structural"].map(variant),
        price_revision: "test-1",
        max_repeats: 20,
        max_cells: 100,
      });
    }
    if (url.pathname === "/zipthink/v1/capabilities") {
      return reply(200, { protocols: [{ protocol: "anthropic_messages", status: "ready" }] });
    }
    const headers = init.headers as Record<string, string>;
    posts.push({ key: headers["idempotency-key"]!, body: JSON.parse(init.body as string) });
    await slow;
    const fields = [{ field: "repeats", reason: "too_many_cells" }];
    return reply(400, { error: { code: "unsupported", fields } });
  });
  open("/experiments/new");

  fireEvent.click(await screen.findByRole("checkbox", { name: "structural" }));
  fireEvent.change(screen.getByLabelText(/^Repeats/), { target: { value: "2" } });
  screen.getByText("12 cells");

  // Paid needs a cap and the named price revision.
  fireEvent.click(screen.getByRole("radio", { name: /^Paid/ }));
  const paid = screen.getByRole<HTMLButtonElement>("button", { name: "Start paid comparison" });
  const cap = screen.getByLabelText("Spending cap (USD)");
  fireEvent.change(cap, { target: { value: "1.50" } });
  expect(paid.disabled).toBe(true);
  fireEvent.click(screen.getByRole("checkbox", { name: /price revision test-1/ }));
  expect(paid.disabled).toBe(false);
  fireEvent.change(cap, { target: { value: "" } });
  expect(paid.disabled).toBe(true);

  fireEvent.click(screen.getByRole("radio", { name: /^Offline/ }));
  const start = screen.getByRole("button", { name: "Start offline comparison" });
  fireEvent.click(start);
  fireEvent.click(start);
  release();
  const problem = await screen.findByRole("alert");
  expect(problem.textContent).toBe("repeats: The job has too many cells.");
  const repeats = screen.getByLabelText(/^Repeats/);
  expect(repeats.getAttribute("aria-invalid")).toBe("true");
  expect(document.activeElement).toBe(repeats);
  expect(posts).toHaveLength(1);
  expect(posts[0]!.body).not.toHaveProperty("cap");

  // The same frozen form is the same submission; a changed one is not.
  const submit = () => screen.getByRole<HTMLButtonElement>("button", { name: /^Start/ });
  await waitFor(() => expect(submit().disabled).toBe(false));
  fireEvent.click(submit());
  await waitFor(() => expect(posts).toHaveLength(2));
  expect(posts[1]!.key).toBe(posts[0]!.key);
  fireEvent.change(repeats, { target: { value: "1" } });
  await waitFor(() => expect(submit().disabled).toBe(false));
  fireEvent.click(submit());
  await waitFor(() => expect(posts).toHaveLength(3));
  expect(posts[2]!.key).not.toBe(posts[0]!.key);
});

function status(seq: number, state: Status["state"], cells: CellState[], settled: string): Status {
  return {
    job_id: "job_1",
    state,
    mode: "paid",
    durable: true,
    suite_digest: "sha256:aa",
    seed: 0,
    repeats: 1,
    cap: "1",
    price_revision: "test-1",
    last_event_id: seq,
    cost: { settled_usd: settled, held_usd: "0", unresolved_usd: "0" },
    counts: {
      total: cells.length,
      queued: 0,
      leased: 0,
      sent: 0,
      completed: 0,
      failed: 0,
      unresolved: 0,
      cancelled: 0,
    },
    cells: cells.map((cell_state, cell) => ({
      cell,
      case_id: `case_${cell}`,
      variant: "direct",
      repeat: 0,
      cache_stratum: "cold",
      state: cell_state,
      reason: null,
      attempts: [],
    })),
  };
}

const frame = (seq: number, kind: string, cell: number) =>
  `id: ${seq}\nevent: ${kind}\ndata: ${JSON.stringify({ seq, kind, cell, at_unix_ms: 0 })}\n\n`;

test("test_h03_2: a reconnect with a repeat and a gap, and a reload after cancelling", async () => {
  // What the server has stored; the report of the same job settles 0.032 dollars.
  let stored = status(1, "running", ["queued", "queued"], "0");
  const asked: string[] = [];
  gateway((url) => {
    const path = url.pathname.replace("/zipthink/v1/", "");
    asked.push(`${path}${url.search}`);
    if (path === "compare/job_1") return reply(200, stored);
    if (path === "compare/job_1/cancel") {
      stored = status(6, "cancelled", ["completed", "cancelled"], "0.032");
      return reply(200, stored);
    }
    if (path === "reports/job_1") return reply(200, report);
    expect(path).toBe("compare/job_1/events");
    const after = url.searchParams.get("after");
    if (after === "1") {
      // The stream ends after sequence 3.
      stored = status(3, "running", ["sent", "queued"], "0");
      return new Response(frame(2, "cell_started", 0) + frame(3, "cell_sent", 0));
    }
    if (after === "3") {
      // It repeats 3 and skips 4.
      stored = status(5, "running", ["completed", "leased"], "0.032");
      return new Response(frame(3, "cell_sent", 0) + frame(5, "cell_started", 1));
    }
    return new Response(new ReadableStream());
  });
  open("/experiments/job_1");

  const rows = async () => {
    const table = await screen.findByRole("region", { name: "Cells" });
    return within(table)
      .getAllByRole("row")
      .slice(1)
      .map((row) => within(row).getAllByRole("cell")[3]!.textContent);
  };
  await waitFor(() => expect(asked).toContain("compare/job_1/events?after=5"), { timeout: 4000 });
  expect(await rows()).toEqual(["completed", "leased"]);
  screen.getByText(/1 of 2 cells finished/);

  fireEvent.click(screen.getByRole("button", { name: "Cancel job" }));
  await screen.findByText("State: cancelled.");
  cleanup();

  asked.length = 0;
  open("/experiments/job_1");
  await screen.findByText("State: cancelled.");
  expect(await rows()).toEqual(["completed", "cancelled"]);
  const fact = (name: string) => screen.getByText(name).nextElementSibling!.textContent;
  expect(fact("Settled")).toBe("$0.032000000");
  await screen.findByText("Whole job bill");
  expect(fact("Whole job bill")).toBe(fact("Settled"));
  // A finished job is read, not followed.
  expect(asked.filter((path) => path.includes("events"))).toEqual([]);
});
