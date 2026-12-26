import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";

import { expect, test, type Locator, type Page } from "@playwright/test";

import type { Trace } from "../src/traces/types";
import { PROJECT_KEY, startGateway, type Gateway } from "./gateway";

const PRIVATE = "private-log-marker";
const usage = { input_tokens: 10, output_tokens: 2 };

/** A provider that answers every request the same way. */
function provider(): Server {
  return createServer((request, response) => {
    request.resume();
    request.on("end", () => {
      response.writeHead(200, { "content-type": "application/json" });
      response.end(
        JSON.stringify({
          id: "msg",
          type: "message",
          role: "assistant",
          model: "mock-small",
          content: [{ type: "text", text: "The address was unset." }],
          stop_reason: "end_turn",
          usage,
        }),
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
  gateway = await startGateway(
    (config) =>
      config
        .replace("provider: mock\n", `provider: mock\n    base_url: http://127.0.0.1:${port}\n`)
        .replace("# capture_key_env:", "capture_key_env:")
        .replace("capture_content: false", "capture_content: true")
        .replace('project_limit_usd: "0.00"', 'project_limit_usd: "1.00"')
        .replace('max_spend_usd: "0.00"', 'max_spend_usd: "1.00"'),
    { ZIPTHINK_CAPTURE_KEY: "7a".repeat(32) },
  );
});
test.afterAll(async () => {
  await gateway?.stop();
  mock?.closeAllConnections();
  mock?.close();
});

/** Moves focus with Tab alone. */
async function tabTo(page: Page, target: Locator) {
  await expect(target).toBeVisible();
  for (let presses = 0; presses < 120; presses += 1) {
    if (await target.evaluate((element) => element === document.activeElement)) return;
    await page.keyboard.press("Tab");
  }
  throw new Error("not reachable with Tab");
}

const charged = (number: number, nanos: number) => ({
  attempt_id: `attempt_${number}`,
  number,
  state: "completed",
  created_at_unix_ms: 0,
  dispatched_at_unix_ms: 0,
  cost: {
    status: "known" as const,
    amount_nanousd: nanos,
    basis: "receipt" as const,
    estimated_nanousd: null,
    reserved_bound_nanousd: null,
  },
  usage: null,
  ledger_conflict: false,
});

/**
 * No route of `serve` checks a rendered answer yet, so a run that rejected one is
 * answered here, in the browser, in the shape the gateway uses.
 */
const REJECTED: Trace = {
  trace_id: "trc_rendered",
  run_id: "run_1",
  task_id: "task_1",
  session_id: null,
  caller_outcome: null,
  evaluator_result: null,
  endpoint: "v1.messages",
  created_at_unix_ms: 0,
  route: null,
  transport: { delivery: "completed", reason_code: "completed_transport" },
  success: "unknown",
  timing: { first_content_ms: null, total_ms: 40 },
  attempt_count: 2,
  cost: {
    known_nanousd: 9_000,
    estimated_nanousd: null,
    unresolved_attempts: 0,
    unresolved_bound_nanousd: null,
    pending_attempts: 0,
    ledger_conflicts: 0,
  },
  capture: { request: "captured", sent: "captured", decision: "not_captured", response: "captured" },
  changes: {
    sent: "original",
    reason: "not_optimized",
    notes: [],
    token_method: "bytes",
    original_size: 512,
    sent_size: 512,
    changes: [],
    decision: "accepted",
    answer: "checked_template",
    rejection: { stage: "rendering", checks: ["uncited"], attempt_id: "attempt_2" },
    attempt_id: "attempt_1",
  },
  attempts: [charged(1, 7_000), charged(2, 2_000)],
  timeline: [],
};

test("test_h04_3: access ends while content is on its way, and a rejected rendering", async ({
  page,
}) => {
  const answer = await fetch(`${gateway.origin}/v1/messages`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "x-api-key": PROJECT_KEY,
      "anthropic-version": "2023-06-01",
    },
    body: JSON.stringify({
      model: "mock-small",
      max_tokens: 16,
      messages: [{ role: "user", content: `Why did CI fail? ${PRIVATE}` }],
    }),
  });
  const trace = answer.headers.get("x-zipthink-trace-id")!;

  // The first read is answered by the gateway now and reaches the page later.
  let release = () => {};
  const held = new Promise<void>((done) => (release = done));
  let delivered: () => void;
  const late = new Promise<void>((done) => (delivered = done));
  let reads = 0;
  await page.route("**/content?stage=request*", async (route) => {
    if ((reads += 1) > 1) return route.continue();
    const response = await route.fetch();
    expect(await response.text()).toContain(PRIVATE);
    await held;
    await route.fulfill({ response }).catch(() => {});
    delivered();
  });
  await page.goto(`${gateway.origin}/traces/${trace}`);
  await page.getByLabel("Sign-in code").fill(await gateway.code());
  await page.keyboard.press("Enter");
  const original = page.getByRole("region", { name: "Original request" });
  await expect(page.getByRole("region", { name: "Sent context" })).toContainText("Sent as it came");
  expect(reads).toBe(0);
  await original.getByRole("button", { name: "Show content" }).click();
  await expect(original.getByRole("status")).toHaveText("Loading");

  const deleted = await page.evaluate(async (id) => {
    const session = await (await fetch("/zipthink/v1/session")).json();
    const response = await fetch(`/zipthink/v1/traces/${id}/content`, {
      method: "DELETE",
      headers: { "x-zipthink-csrf": (session as { csrf_token: string }).csrf_token },
    });
    return response.status;
  }, trace);
  expect(deleted).toBe(200);
  await expect(original.getByRole("alert")).toContainText("unavailable", { timeout: 10_000 });
  release();
  await late;
  await expect(original.getByRole("group")).toHaveCount(0);
  await expect(page.getByRole("main")).not.toContainText(PRIVATE);

  // A rendering that claimed too much was turned away for a checked template.
  await page.route("**/zipthink/v1/traces/trc_rendered", (route) =>
    route.fulfill({ json: REJECTED }),
  );
  // 1280 by 720 at 200% zoom.
  await page.setViewportSize({ width: 640, height: 360 });
  await page.goto(`${gateway.origin}/traces/trc_rendered`);
  const what = page.getByRole("region", { name: "What happened" });
  await expect(what).toContainText("Rejected at rendering: uncited");
  await expect(what).toContainText("A checked template, filled by the gateway");
  await expect(what).toContainText("Cost of the rejected attempt: $0.000002000 known");
  await expect(page.getByText("Known cost").locator("..")).toContainText("$0.000009000");
  await expect(page.getByRole("region", { name: "Validated decision" })).toContainText(
    "Not captured",
  );

  await page.route("**/trc_rendered/content?stage=response", (route) =>
    route.fulfill({
      json: {
        version: "1-9",
        text: `The service address was blank. ${"x".repeat(5_000)}`,
        ranges: [],
        unlocated: [],
        next_cursor: null,
        expires_at_unix_ms: Date.now() + 60_000,
      },
    }),
  );
  const delivery = page.getByRole("region", { name: "Delivered answer" });
  await tabTo(page, delivery.getByRole("button", { name: "Show content" }));
  await page.keyboard.press("Enter");
  await expect(delivery.getByRole("group")).toContainText("The service address was blank.");
  const sideways = () =>
    page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  expect(await sideways()).toBeLessThanOrEqual(0);
});
