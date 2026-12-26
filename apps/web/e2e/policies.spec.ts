import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";

import { expect, test, type Locator, type Page } from "@playwright/test";

import { PROJECT_KEY, startGateway, type Gateway } from "./gateway";

const PRIVATE = "private-h06-marker";

let mock: Server;
let gateway: Gateway;
let calls = 0;
test.beforeAll(async () => {
  mock = createServer((request, response) => {
    request.resume();
    request.on("end", () => {
      calls += 1;
      response.writeHead(200, { "content-type": "application/json" });
      response.end(
        JSON.stringify({
          id: "msg",
          type: "message",
          role: "assistant",
          model: "mock-small",
          content: [{ type: "text", text: "Done." }],
          stop_reason: "end_turn",
          usage: { input_tokens: 10, output_tokens: 2 },
        }),
      );
    });
  });
  await new Promise<void>((done) => mock.listen(0, "127.0.0.1", done));
  const { port } = mock.address() as AddressInfo;
  gateway = await startGateway(
    (config) =>
      config
        .replace("provider: mock\n", `provider: mock\n    base_url: http://127.0.0.1:${port}\n`)
        .replace("# capture_key_env:", "capture_key_env:")
        .replace("capture_content: false", "capture_content: true")
        // Active mode, so that a workload can ask for what needs an approval.
        .replace("mode: observe", "mode: active")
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

async function run(): Promise<string> {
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
  return answer.headers.get("x-zipthink-trace-id")!;
}

/** Moves focus with Tab alone. */
async function tabTo(page: Page, target: Locator) {
  await expect(target).toBeEnabled();
  for (let presses = 0; presses < 200; presses += 1) {
    if (await target.evaluate((element) => element === document.activeElement)) return;
    await page.keyboard.press("Tab");
  }
  throw new Error("not reachable with Tab");
}

async function press(page: Page, target: Locator, key = "Enter") {
  await tabTo(page, target);
  await page.keyboard.press(key);
}

test("test_h06_3: deletion clears both views and never claims more than happened", async ({
  context,
}) => {
  const [first, second] = [await run(), await run()];
  const page = await context.newPage();
  await page.goto(`${gateway.origin}/traces/${first}`);
  await page.getByLabel("Sign-in code").fill(await gateway.code());
  await page.keyboard.press("Enter");
  await expect(page.getByRole("button", { name: "Delete captured content…" })).toBeVisible();
  const other = await context.newPage();
  await other.goto(`${gateway.origin}/traces/${first}`);
  const shown = other.getByRole("region", { name: "Original request" });
  await shown.getByRole("button", { name: "Show content" }).click();
  await expect(shown).toContainText(PRIVATE);

  // Confirmed once, by keyboard: Cancel has the focus and Escape closes.
  const open = page.getByRole("button", { name: "Delete captured content…" });
  const dialog = page.getByRole("dialog", { name: "Delete captured content?" });
  await press(page, open);
  await expect(dialog.getByRole("button", { name: "Cancel" })).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await expect(open).toBeFocused();
  await page.keyboard.press("Enter");
  await press(page, dialog.getByRole("button", { name: "Delete content" }));
  await expect(page.getByRole("main")).toContainText("Access is removed.");
  // The other tab drops it at once, well before its own five-second check.
  await expect(other.getByRole("main")).not.toContainText(PRIVATE, { timeout: 2_000 });
  await expect(page.getByRole("main")).not.toContainText(PRIVATE);

  // Removal that is still pending stays visible, as the gateway reports it.
  await page.route("**/zipthink/v1/privacy", async (route) => {
    const response = await route.fetch();
    await route.fulfill({ json: { ...(await response.json()), cleanup_pending: 2 } });
  });
  await page.route("**/traces/*/content", (route) =>
    route.fulfill({ json: { access: "denied", cleanup_pending: 2, backups: "not_purged" } }),
  );
  await page.goto(`${gateway.origin}/settings/privacy`);
  await expect(page.getByRole("heading", { name: "Capture content (in use)" })).toBeVisible();
  await page.getByRole("checkbox", { name: new RegExp(second) }).check();
  await open.click();
  await dialog.getByRole("button", { name: "Delete content" }).click();
  await expect(page.getByRole("main")).toContainText("Removal of stored bytes is still pending.");
  await expect(page.getByRole("main")).toContainText("pending for 2 items");

  // A refusal is shown as one.
  await page.unroute("**/traces/*/content");
  await page.route("**/traces/*/content", (route) => route.fulfill({ status: 403, json: {} }));
  await open.click();
  await dialog.getByRole("button", { name: "Delete content" }).click();
  await expect(page.getByRole("alert")).toContainText("Not deleted");
  await expect(page.getByRole("main")).not.toContainText("Access is removed");

  // A viewer is offered nothing that changes retention.
  await page.unroute("**/zipthink/v1/privacy");
  await page.route("**/zipthink/v1/privacy", async (route) => {
    const response = await route.fetch();
    await route.fulfill({ json: { ...(await response.json()), can_delete: false } });
  });
  await page.reload();
  await expect(page.getByRole("main")).toContainText("cannot be deleted from here");
  await expect(page.getByRole("link", { name: "Open" }).first()).toBeVisible();
  await expect(page.getByRole("main").getByRole("checkbox")).toHaveCount(0);
  await expect(open).toHaveCount(0);
  await page.unroute("**/zipthink/v1/privacy");

  // Keyboard only: the emergency bypass, shown on every page.
  await page.goto(`${gateway.origin}/policies`);
  const line = page.getByText(/^Emergency bypass: /);
  await expect(line).toHaveText("Emergency bypass: off.");
  await press(page, page.getByRole("button", { name: "Turn bypass on" }));
  await expect(line).toContainText("Emergency bypass: ON");
  await page.goto(`${gateway.origin}/review`);
  await expect(line).toContainText("Emergency bypass: ON");
  await page.goto(`${gateway.origin}/policies`);
  await press(page, page.getByRole("button", { name: "Turn bypass off" }));
  await expect(line).toHaveText("Emergency bypass: off.");

  // Keyboard only: a blocked activation, on a 360 pixel screen.
  await page.setViewportSize({ width: 360, height: 700 });
  await tabTo(page, page.getByLabel(/New policy name/));
  await page.keyboard.type("build");
  await page.keyboard.press("Enter");
  await press(page, page.getByRole("checkbox", { name: "Set Strategy here" }), "Space");
  await tabTo(page, page.getByRole("combobox", { name: "Strategy" }));
  await page.keyboard.type("input");
  await press(page, page.getByRole("button", { name: "Check draft" }));
  await expect(page.getByRole("table", { name: "Effective settings" })).toBeVisible();
  const before = calls;
  await press(page, page.getByRole("button", { name: "Save revision" }));
  await press(page, page.getByRole("button", { name: "Preview saved revision" }));
  await expect(page.getByRole("main")).toContainText(/Would use strategy|Nothing could run/);
  expect(calls).toBe(before);
  const activate = page.getByRole("button", { name: "Activate saved revision" });
  await expect(activate).toBeDisabled();
  await expect(activate).toHaveAccessibleDescription(/needs a promotion approval/);
  const sideways = () =>
    page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  expect(await sideways()).toBeLessThanOrEqual(0);

  // Against the real gateway: a YAML import, its error path, then two revisions
  // and a rollback that shows the old and new strategy.
  const file = page.getByLabel("Import a JSON or YAML file into the draft");
  const yaml = (text: string) => ({
    name: "p.yaml",
    mimeType: "application/yaml",
    buffer: Buffer.from(text),
  });
  await file.setInputFiles(yaml("version: 1\nlimits:\n  max_spend_usd: lots\n"));
  await expect(page.getByRole("checkbox", { name: /Set Spending cap/ })).toBeFocused();
  await expect(page.getByRole("combobox", { name: "Strategy" })).toHaveValue("input");
  for (const strategy of ["direct", "adaptive"]) {
    await file.setInputFiles(yaml(`version: 1\nmode: observe\nstrategy: ${strategy}\n`));
    await expect(page.getByRole("combobox", { name: "Strategy" })).toHaveValue(strategy);
    await page.getByRole("button", { name: "Check draft" }).click();
    await page.getByRole("button", { name: "Save revision" }).click();
    await activate.click();
    await expect(page.getByRole("main")).toContainText("Activated.");
  }
  await page.getByRole("link", { name: "Revisions and rollback" }).click();
  const download = page.waitForEvent("download");
  await page.getByRole("link", { name: "Export" }).first().click();
  expect((await (await download).failure())).toBeNull();
  const wasActive = page.getByRole("row").filter({ hasText: "was active" });
  await wasActive.getByRole("button", { name: "Compare with active" }).click();
  await page.getByRole("button", { name: /^Roll back to/ }).click();
  await expect(page.getByRole("main")).toContainText(
    "Strategy before: adaptive. Strategy now: direct.",
  );
  expect(await sideways()).toBeLessThanOrEqual(0);
});
