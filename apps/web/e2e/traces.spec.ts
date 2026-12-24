import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";

import { expect, test, type Locator, type Page } from "@playwright/test";

import { PROJECT_KEY, startGateway, type Gateway } from "./gateway";

const usage = { input_tokens: 10, output_tokens: 2 };
const started = `event: message_start\ndata: ${JSON.stringify({
  type: "message_start",
  message: { id: "msg", type: "message", role: "assistant", model: "mock-small", content: [], usage },
})}\n\n`;

/** A provider whose answer the prompt names: ok, fail, cut or hang. */
function provider(): Server {
  return createServer((request, response) => {
    let body = "";
    request.on("data", (chunk: Buffer) => (body += chunk.toString()));
    request.on("end", () => {
      const { content } = (JSON.parse(body) as { messages: { content: string }[] }).messages[0]!;
      if (content === "cut" || content === "hang") {
        response.writeHead(200, { "content-type": "text/event-stream" });
        response.write(started, () => {
          // Ends the body early, without message_stop.
          if (content === "cut") response.end();
        });
        return;
      }
      const ok = content === "ok";
      response.writeHead(ok ? 200 : 500, { "content-type": "application/json" });
      response.end(
        JSON.stringify(
          ok
            ? { id: "msg", type: "message", role: "assistant", model: "mock-small", content: [], stop_reason: "end_turn", usage }
            : { type: "error", error: { type: "api_error", message: "synthetic" } },
        ),
      );
    });
  });
}

let mock: Server;
let gateway: Gateway;
test.beforeAll(async () => {
  mock = provider();
  await new Promise<void>((done) => mock.listen(0, "127.0.0.1", done));
  const { port } = mock.address() as AddressInfo;
  gateway = await startGateway((config) =>
    config
      .replace("provider: mock\n", `provider: mock\n    base_url: http://127.0.0.1:${port}\n`)
      .replace('project_limit_usd: "0.00"', 'project_limit_usd: "1.00"')
      .replace('max_spend_usd: "0.00"', 'max_spend_usd: "1.00"'),
  );
});
test.afterAll(async () => {
  await gateway?.stop();
  mock?.closeAllConnections();
  mock?.close();
});

/** Sends one request as a client of the gateway would, and returns its trace ID. */
async function send(content: "ok" | "fail" | "cut" | "hang", task?: string): Promise<string> {
  const cancel = new AbortController();
  const response = await fetch(`${gateway.origin}/v1/messages`, {
    method: "POST",
    signal: cancel.signal,
    headers: {
      "content-type": "application/json",
      "x-api-key": PROJECT_KEY,
      "anthropic-version": "2023-06-01",
      ...(task && { "x-zipthink-session": "morning", "x-zipthink-task": task }),
    },
    body: JSON.stringify({
      model: "mock-small",
      max_tokens: 16,
      stream: content === "cut" || content === "hang",
      messages: [{ role: "user", content }],
    }),
  });
  const trace = response.headers.get("x-zipthink-trace-id")!;
  if (content === "hang") {
    await response.body!.getReader().read();
    cancel.abort();
  } else {
    await response.text().catch(() => "");
  }
  return trace;
}

/** Moves focus with Tab alone. */
async function tabTo(page: Page, target: Locator) {
  await expect(target).toBeVisible();
  for (let presses = 0; presses < 120; presses += 1) {
    if (await target.evaluate((element) => element === document.activeElement)) return;
    await page.keyboard.press("Tab");
  }
  throw new Error("not reachable with Tab");
}

async function expectNoSidewaysScroll(page: Page) {
  const overflow = () =>
    page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  expect(await overflow()).toBeLessThanOrEqual(0);
}

interface Inspected {
  cost: { known_nanousd: number | null; unresolved_attempts: number; unresolved_bound_nanousd: number };
  transport: { delivery: string; reason_code: string };
}

const dollars = (nanos: number) => `$0.${String(nanos).padStart(9, "0")}`;

/** C05's two attempts: one settled at 3 and failed, one whose charge is unknown. */
const C05 = (() => {
  const attempt = (number: number, amount: number | null) => ({
    attempt_id: `attempt_${number}`,
    number,
    state: amount === null ? "unresolved" : "completed",
    created_at_unix_ms: 0,
    dispatched_at_unix_ms: 0,
    cost: {
      status: amount === null ? "unresolved" : "known",
      amount_nanousd: amount,
      basis: amount === null ? null : "receipt",
      estimated_nanousd: null,
      reserved_bound_nanousd: amount === null ? 10 : null,
    },
    usage: null,
    ledger_conflict: false,
  });
  const step = (seq: number, number: number, failed: boolean) => ({
    seq,
    at_unix_ms: 40,
    stage: "delivery",
    attempt_id: `attempt_${number}`,
    type: "terminal",
    failed,
    delivery: failed ? "incomplete" : "completed",
    reason_code: failed ? "incomplete_stream" : null,
  });
  return {
    trace_id: "trc_c05",
    run_id: "run_1",
    task_id: "task_1",
    session_id: "ses_1",
    endpoint: "v1.messages",
    created_at_unix_ms: 0,
    route: null,
    transport: { delivery: "completed", reason_code: null },
    success: "unknown",
    timing: { first_content_ms: null, total_ms: 40 },
    attempt_count: 2,
    cost: {
      known_nanousd: 3,
      estimated_nanousd: null,
      unresolved_attempts: 1,
      unresolved_bound_nanousd: 10,
      pending_attempts: 0,
      ledger_conflicts: 0,
    },
    capture: { request: "expired", response: "not_captured" },
    attempts: [attempt(1, 3), attempt(2, null)],
    timeline: [step(1, 1, true), { ...step(2, 2, false), type: "retry", number: 2 }, step(3, 2, false)],
  };
})();

test("test_h02_3: a failed turn's attempts by keyboard, with the CLI's totals", async ({
  page,
}) => {
  // The oldest runs, then a page of newer ones in front of them.
  const whole = await send("ok", "fix-login");
  const cut = await send("cut", "fix-login");
  const failed = await send("fail", "other");
  const cancelled = await send("hang", "cancelled");
  for (let n = 0; n < 25; n += 1) await send("ok");

  const requested: string[] = [];
  page.on("request", (request) => requested.push(new URL(request.url()).pathname));
  await page.setViewportSize({ width: 360, height: 740 });
  await page.goto(`${gateway.origin}/sessions?model=mock-small`);
  await page.getByLabel("Sign-in code").fill(await gateway.code());
  await page.keyboard.press("Enter");

  await tabTo(page, page.getByRole("link", { name: "Older runs" }));
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/cursor=/);
  const listed = new URL(page.url()).searchParams;
  const task = page.getByRole("button", { name: /Task fix-login/ });
  await tabTo(page, task);
  await page.keyboard.press("Enter");
  const link = page.getByRole("link", { name: new RegExp(cut) });
  await tabTo(page, link);
  await expectNoSidewaysScroll(page);
  await page.keyboard.press("Enter");

  await expect(page.getByRole("heading", { level: 1, name: "Trace" })).toBeFocused();
  const attempt = page.getByRole("region", { name: "Attempt 1" });
  const failure = attempt.getByText("Provider error: incomplete_stream");
  await tabTo(page, failure);
  await page.keyboard.press("Enter");
  await expect(attempt.getByText("The stream stopped before it finished")).toBeVisible();
  await expect(page.getByRole("main")).toContainText("Incomplete: the response was cut off");
  const inspected = gateway.inspect(cut) as Inspected;
  expect(inspected.transport).toEqual({ delivery: "incomplete", reason_code: "incomplete_stream" });
  expect(inspected.cost).toMatchObject({ known_nanousd: null, unresolved_attempts: 1 });
  const held = `1 (held up to ${dollars(inspected.cost.unresolved_bound_nanousd)})`;
  await expect(page.getByText(held)).toBeVisible();
  await expect(page.getByText("Known cost").locator("..")).toContainText("Unknown");
  await expectNoSidewaysScroll(page);

  const returned = async () => {
    await expect(link).toBeFocused();
    const now = new URL(page.url()).searchParams;
    expect(now.get("cursor")).toBe(listed.get("cursor"));
    expect(now.get("model")).toBe("mock-small");
  };
  await tabTo(page, page.getByRole("link", { name: "Back to sessions" }));
  await page.keyboard.press("Enter");
  await returned();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("heading", { level: 1, name: "Trace" })).toBeFocused();
  await page.goBack();
  await returned();

  // A settled charge reads as the CLI totals it.
  await page.goto(`${gateway.origin}/traces/${whole}`);
  const known = (gateway.inspect(whole) as Inspected).cost.known_nanousd!;
  expect(known).toBeGreaterThan(0);
  await expect(page.getByText("Known cost").locator("..")).toContainText(dollars(known));

  await page.goto(`${gateway.origin}/traces/${cancelled}`);
  await expect(page.getByRole("main")).toContainText("Cancelled: the client disconnected");
  await expect(page.getByRole("main")).toContainText("Incomplete: the response was cut off");

  await page.goto(`${gateway.origin}/traces/${failed}`);
  await expect(page.getByRole("main")).toContainText("Provider error: upstream_error");

  await page.route("**/zipthink/v1/traces/trc_c05", (route) => route.fulfill({ json: C05 }));
  await page.goto(`${gateway.origin}/traces/trc_c05`);
  await expect(page.getByText("Known cost").locator("..")).toContainText("$0.000000003");
  await expect(page.getByText("1 (held up to $0.000000010)")).toBeVisible();
  await expect(page.getByRole("region", { name: "Attempt 2" })).toContainText("amount unknown");
  await expect(page.getByRole("main")).toContainText("Retry: attempt 2 began");

  expect(requested.filter((path) => path.includes("content"))).toEqual([]);
});
