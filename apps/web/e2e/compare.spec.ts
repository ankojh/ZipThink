import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";

import { expect, test, type Locator, type Page } from "@playwright/test";

import { startGateway, type Gateway } from "./gateway";

const ROOT = resolve(import.meta.dirname, "../../..");
const SUITE = join(ROOT, "fixtures/suites/core");
const DIGEST = "sha256:4b2ce765d6016b54dfffd4a1454e1014a259e748177083cb4a2e4879f0f2b578";

/** An installation with the core suite approved and content capture on. */
let gateway: Gateway;
test.beforeAll(async () => {
  gateway = await startGateway(
    (config) =>
      config
        .replace("  # capture_key_env:", "  capture_key_env:")
        .replace("capture_content: false", "capture_content: true") +
      `evaluation:
  main_model: mock-small
  suites:
    - {path: ${JSON.stringify(SUITE)}, digest: "${DIGEST}"}
`,
    { ZIPTHINK_CAPTURE_KEY: "5a".repeat(32) },
  );
});
test.afterAll(async () => {
  await gateway?.stop();
});

/** Moves focus with Tab alone. */
async function tabTo(page: Page, target: Locator) {
  await expect(target).toBeVisible();
  for (let presses = 0; presses < 200; presses += 1) {
    if (await target.evaluate((element) => element === document.activeElement)) return;
    await page.keyboard.press("Tab");
  }
  throw new Error("not reachable with Tab");
}

const sideways = (page: Page) =>
  page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);

async function signIn(page: Page, path: string) {
  await page.goto(`${gateway.origin}${path}`);
  await page.getByLabel("Sign-in code").fill(await gateway.code());
  await page.keyboard.press("Enter");
}

/** The contract's example report, as a cheaper arm that loses quality. */
function cheaperButWorse() {
  const report = JSON.parse(
    readFileSync(join(ROOT, "contracts/v1/examples/report.json"), "utf8"),
  ) as { groups: Record<string, unknown>[] };
  const q = (numerator: number, denominator: number, decimal: string) => ({
    value: { numerator, denominator, decimal },
    reason: null,
  });
  report.groups = [
    {
      ...report.groups[0],
      savings_percent: q(3647, 100, "36.47"),
      success_change_points: q(-5, 1, "-5.00"),
      promotion: { eligible: false, reasons: ["quality_loss"] },
      // Stands for a field a later server might add.
      prompt: "planted prompt text",
    },
  ];
  return report;
}

test("test_h03_3: a cheaper arm that fails quality, and a blind review of a real job", async ({
  page,
}) => {
  await page.setViewportSize({ width: 360, height: 740 });
  await page.route("**/zipthink/v1/compare/job_d06", (route) =>
    route.fulfill({
      json: {
        job_id: "job_d06",
        state: "completed",
        mode: "paid",
        durable: true,
        repeats: 1,
        cap: "1",
        price_revision: "test-1",
        last_event_id: 9,
        cost: { settled_usd: "0.032", held_usd: "0", unresolved_usd: "0" },
        cells: [],
      },
    }),
  );
  await page.route("**/zipthink/v1/reports/job_d06", (route) =>
    route.fulfill({ json: cheaperButWorse() }),
  );
  await signIn(page, "/experiments/job_d06");
  await expect(page.getByRole("cell", { name: "36.47% lower cost" })).toBeVisible();
  await expect(page.getByRole("cell", { name: "5.00 points lower success" })).toBeVisible();
  await expect(page.getByText("Not eligible for promotion")).toBeVisible();
  await expect(page.getByText(/the quality check failed/)).toBeVisible();
  expect(await sideways(page)).toBeLessThanOrEqual(0);
  const saving = page.waitForEvent("download");
  await tabTo(page, page.getByRole("button", { name: "Export metadata (JSON)" }));
  await page.keyboard.press("Enter");
  const exported = readFileSync(await (await saving).path(), "utf8");
  expect(exported).toContain('"36.47"');
  expect(exported).not.toContain("planted");

  // A real offline job, by keyboard.
  await page.goto(`${gateway.origin}/experiments/new`);
  await expect(page.getByText(/= 44 cells/)).toBeVisible();
  await tabTo(page, page.getByRole("button", { name: "Start offline comparison" }));
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/experiments\/job_/);
  const job = new URL(page.url()).pathname.split("/").pop()!;
  await expect(page.getByRole("heading", { level: 1, name: "Experiment" })).toBeFocused();
  await expect(page.getByText("State: completed.")).toBeVisible({ timeout: 30_000 });
  await expect(page.getByText("This report measures no savings.")).toBeVisible();
  expect(await sideways(page)).toBeLessThanOrEqual(0);

  // Blind review: nothing names the arm, model, price or job.
  const answered = page.waitForResponse((r) => r.url().endsWith("/zipthink/v1/reviews"));
  await page.goto(`${gateway.origin}/review`);
  const queue = await (await answered).text();
  for (const hidden of [job, "brevity", '"direct"', "mock-small", "variant", "usd", "nano"]) {
    expect(queue).not.toContain(hidden);
  }
  const first = page.getByRole("region", { name: "Assignment 1", exact: true });
  await expect(first).toBeVisible();
  expect(await page.locator('a[href^="/experiments"]').count()).toBe(0);
  expect(await sideways(page)).toBeLessThanOrEqual(0);
  for (const group of await first.getByRole("group").all()) {
    await tabTo(page, group.getByRole("radio").first());
    await page.keyboard.press("Space");
  }
  await tabTo(page, first.getByRole("button", { name: "Submit review" }));
  await page.keyboard.press("Enter");
  await expect(first.getByText("Your review was recorded.")).toBeFocused();
});

test("test_i06_3: trace the first changed number and unsupported action", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 740 });
  await signIn(page, "/experiments/new");
  await page.getByLabel(/Compare repeated handoffs/).check();
  await expect(page.getByText(/= 6 cells/)).toBeVisible();
  const response = page.waitForResponse((r) => r.url().includes("/zipthink/v1/reports/"));
  await page.getByRole("button", { name: "Start offline comparison" }).click();
  const raw = await (await response).text();
  const report = page.getByRole("region", { name: "Repeated handoffs" });
  await expect(report.getByText("Matched with full prose at this depth.")).toHaveCount(3);
  for (const method of ["Full prose", "Compact"]) {
    const table = report.getByRole("region", { name: new RegExp(method + " · depth 5") });
    const rows = table.getByRole("row");
    await expect(rows.nth(2)).toContainText("Exactly 2750 ms · incorrect · first loss at hop 2");
    await expect(rows.nth(2)).toContainText("Unavailable");
    await expect(rows.nth(3)).toContainText(
      "Deployment unconfirmed · unsupported · first loss at hop 3",
    );
    await expect(rows.nth(4)).toContainText("No file edits · recovered · first loss at hop 3");
    await expect(rows.nth(5)).toContainText("Unavailable");
  }
  const compact = report.getByRole("region", { name: /Compact · depth 5/ });
  await tabTo(page, compact.getByText("Trace reasons for hop 3"));
  await page.keyboard.press("Enter");
  await expect(
    compact.getByText("Unsupported claim of completed deployment").first(),
  ).toBeVisible();
  expect(await sideways(page)).toBeLessThanOrEqual(0);
  const downloading = page.waitForEvent("download");
  await page.getByRole("button", { name: "Export metadata (JSON)" }).click();
  const exported = readFileSync(await (await downloading).path(), "utf8");
  expect(JSON.parse(exported).transfers).toHaveLength(6);
  for (const body of [raw, exported]) {
    expect(body).not.toMatch(/Do not edit files|Source reference|intact-after-five|The timeout is/);
  }
});
