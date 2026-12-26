import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";

import { expect, test, type Page } from "@playwright/test";

import { PROJECT_KEY, startGateway, type Gateway } from "./gateway";

const SUITE = resolve(import.meta.dirname, "../../../fixtures/suites/core");
const DIGEST = "sha256:4b2ce765d6016b54dfffd4a1454e1014a259e748177083cb4a2e4879f0f2b578";
const DRILLS = [
  "overload",
  "disconnect",
  "bounded_recovery",
  "bypass",
  "backup",
  "deletion",
  "isolation",
  "rollback",
  "compatibility",
];

// The log repeats, so the input strategy sends a much shorter request.
const LOG = "WARN retrying source map lookup\n".repeat(200);
const request = (stream: boolean) =>
  JSON.stringify({
    model: "mock-small",
    max_tokens: 64,
    stream,
    messages: [
      {
        role: "user",
        content: [
          { type: "document", source: { type: "text", media_type: "text/plain", data: LOG } },
          { type: "text", text: "Why did CI fail?" },
        ],
      },
    ],
  });

const event = (name: string, body: object) =>
  `event: ${name}\ndata: ${JSON.stringify({ type: name, ...body })}\n\n`;
const message = {
  id: "msg",
  type: "message",
  role: "assistant",
  model: "mock-small",
  usage: { input_tokens: 10, output_tokens: 2 },
};
const HEAD =
  event("message_start", { message: { ...message, content: [] } }) +
  event("content_block_start", { index: 0, content_block: { type: "text", text: "" } }) +
  event("content_block_delta", { index: 0, delta: { type: "text_delta", text: "Done." } });
const TAIL =
  event("content_block_stop", { index: 0 }) +
  event("message_delta", { delta: { stop_reason: "end_turn" }, usage: { output_tokens: 2 } }) +
  event("message_stop", {});

let mock: Server;
let gateway: Gateway;
/** Every body the provider received, in order. */
const received: string[] = [];
/** Finishes the stream the provider is holding open. */
let finish = () => {};

test.beforeAll(async () => {
  mock = createServer((incoming, response) => {
    let body = "";
    incoming.on("data", (chunk) => (body += chunk));
    incoming.on("end", () => {
      received.push(body);
      if ((JSON.parse(body) as { stream?: boolean }).stream) {
        response.writeHead(200, { "content-type": "text/event-stream" });
        response.write(HEAD);
        finish = () => response.end(TAIL);
        return;
      }
      response.writeHead(200, { "content-type": "application/json" });
      response.end(
        JSON.stringify({
          ...message,
          content: [{ type: "text", text: "Done." }],
          stop_reason: "end_turn",
        }),
      );
    });
  });
  await new Promise<void>((done) => mock.listen(0, "127.0.0.1", done));
  const { port } = mock.address() as AddressInfo;
  // A mock at an address is not the built-in one: it needs metered evidence.
  gateway = await startGateway(
    (config) =>
      config
        .replace("provider: mock\n", `provider: mock\n    base_url: http://127.0.0.1:${port}\n`)
        .replace("mode: observe", "mode: active")
        .replace('project_limit_usd: "0.00"', 'project_limit_usd: "1.00"')
        .replace('max_spend_usd: "0.00"', 'max_spend_usd: "1.00"') +
      `
evaluation:
  main_model: mock-small
  suites:
    - {path: ${JSON.stringify(SUITE)}, digest: "${DIGEST}"}
`,
  );
});
test.afterAll(async () => {
  await gateway?.stop();
  mock?.closeAllConnections();
  mock?.close();
});

/** A call as the signed-in browser makes it. */
async function api<T>(page: Page, path: string, body?: object): Promise<T> {
  const answer = await page.evaluate(
    async ([path, body]) => {
      const session = (await (await fetch("/zipthink/v1/session")).json()) as {
        csrf_token: string;
      };
      const reply = await fetch(`/zipthink/v1${path}`, {
        method: body ? "POST" : "GET",
        headers: { "content-type": "application/json", "x-zipthink-csrf": session.csrf_token },
        body,
      });
      return { status: reply.status, text: await reply.text() };
    },
    [path, body && JSON.stringify(body)] as const,
  );
  expect(answer.status, answer.text).toBe(200);
  return JSON.parse(answer.text) as T;
}

const send = (task: string, stream = false) =>
  fetch(`${gateway.origin}/v1/messages`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "x-api-key": PROJECT_KEY,
      "anthropic-version": "2023-06-01",
      "x-zipthink-policy": "build",
      "x-zipthink-task": task,
    },
    body: request(stream),
  });

/** A study that passes every limit, as a metered run of the plan would have to. */
const SIMULATED_STUDY = {
  evidence: "metered",
  held_out: true,
  families: 1000,
  critical_failures: 0,
  incomplete: [],
  success_change_points: { numerator: 0, denominator: 1, decimal: "0.00" },
  success_change_lower: -100,
  success_interval_degenerate: false,
  savings_percent: { numerator: 40, denominator: 1, decimal: "40.00" },
  savings_lower: 3000,
  p95_ratio: { numerator: 1, denominator: 1, decimal: "1.00" },
  p95_ratio_upper: 110,
  p95_ms: 100,
};

/**
 * SIMULATED EVIDENCE. No paid study runs in a test, so this writes the row that
 * attaching a metered job would write. The product has no way to do this.
 */
function simulateMeteredStudy(record: string) {
  const db = new DatabaseSync(join(gateway.directory, "data/zipthink.db"));
  db.exec("PRAGMA busy_timeout=5000");
  db.prepare(
    "INSERT INTO promotion_events(project_id,record_id,kind,body,actor,at_unix_ms) " +
      "SELECT project_id,record_id,'attached',?,'simulated',at_unix_ms FROM promotion_events " +
      "WHERE record_id=? AND kind='planned'",
  ).run(
    JSON.stringify({ job_id: "simulated", evidence: "metered", studies: [SIMULATED_STUDY] }),
    record,
  );
  db.close();
}

/** Saves a revision of `workload` that asks for the input strategy. */
async function save(page: Page, workload: string) {
  await page.goto(`${gateway.origin}/policies/${workload}`);
  await page.getByRole("checkbox", { name: "Set Strategy here" }).check();
  await page.getByRole("combobox", { name: "Strategy" }).selectOption("input");
  await page.getByRole("button", { name: "Check draft" }).click();
  await page.getByRole("button", { name: "Save revision" }).click();
  await expect(page.getByRole("main")).toContainText("Saved as a revision.");
}

test("test_j05_3: an approval fits one workload, and a critical event stops it", async ({
  page,
}) => {
  await page.goto(`${gateway.origin}/policies`);
  await page.getByLabel("Sign-in code").fill(await gateway.code());
  await page.keyboard.press("Enter");
  await expect(page.getByLabel(/New policy name/)).toBeVisible();

  await save(page, "build");
  const activate = page.getByRole("button", { name: "Activate saved revision" });
  await expect(activate).toBeDisabled();
  await expect(activate).toHaveAccessibleDescription(/needs a promotion approval/);

  const { revisions } = await api<{ revisions: { revision: string }[] }>(page, "/policies/build");
  const { id } = await api<{ id: string }>(page, "/promotions", {
    policy_id: "build",
    revision: revisions[0]!.revision,
    main_model: "mock-small",
    population: "diagnosis",
    suite_digest: DIGEST,
    variant: "candidate",
    pilot_discordance_basis_points: 500,
    p95_budget_ms: 60_000,
    expires_in_days: 30,
    cohort_basis_points: 10_000,
    window_ms: 3_600_000,
    cohort_runs: 100,
  });
  simulateMeteredStudy(id);
  let blockers: string[] = [];
  for (const drill of DRILLS) {
    ({ blockers } = await api<{ blockers: string[] }>(page, `/promotions/${id}/attestations`, {
      drill,
      reference: "simulated",
      date: "2026-12-26",
    }));
  }
  expect(blockers).toEqual([]);

  // On another workload the same record is refused, and says why.
  await save(page, "other");
  await page.getByRole("combobox", { name: "Promotion record" }).selectOption(id);
  await activate.click();
  await expect(page.getByRole("main")).toContainText("changed workload");
  await expect(page.getByRole("main")).not.toContainText("Activated.");

  await save(page, "build");
  await page.getByRole("combobox", { name: "Promotion record" }).selectOption(id);
  await activate.click();
  await expect(page.getByRole("main")).toContainText("Activated.");

  const canary = await send("task-canary");
  expect(canary.status, await canary.text()).toBe(200);
  expect(received.at(-1)!.length).toBeLessThan(request(false).length / 2);

  // A stream is under way when the critical event is reported.
  const streaming = await send("task-stream", true);
  expect(streaming.status).toBe(200);
  // The study's jobs sent no streams, so it does not cover one: it goes as it came.
  expect(received.at(-1)).toBe(request(true));

  const record = page.getByRole("article", { name: id });
  await record.getByRole("button", { name: "Report critical failure" }).click();
  await expect(page.getByRole("main")).toContainText("Reported.");
  await expect(record).toContainText("Blocked: critical_failure");

  const calls = received.length;
  finish();
  expect(await streaming.text()).toBe(HEAD + TAIL);
  expect(received.length).toBe(calls);

  // The next task of the same cohort goes direct, unchanged, and once.
  expect((await send("task-canary")).status).toBe(200);
  expect(received.length).toBe(calls + 1);
  expect(received.at(-1)).toBe(request(false));
});
