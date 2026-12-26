import { createServer } from "node:http";
import type { AddressInfo } from "node:net";

import { expect, test, type Page } from "@playwright/test";

import { startGateway, type Gateway } from "./gateway";

let gateway: Gateway;

test.beforeAll(async () => {
  gateway = await startGateway();
});

test.afterAll(async () => {
  await gateway.stop();
});

/** Saves a picture of the page into `ZIPTHINK_SCREENSHOTS`, if that is set. */
async function picture(page: Page, name: string) {
  const directory = process.env.ZIPTHINK_SCREENSHOTS;
  if (directory) await page.screenshot({ path: `${directory}/${name}.png`, fullPage: true });
}

async function signIn(page: Page, to = gateway) {
  await page.getByLabel("Sign-in code").fill(await to.code());
  await page.getByLabel("Sign-in code").press("Enter");
}

async function runs(page: Page): Promise<number> {
  const listed = await page.request.get(`${gateway.origin}/zipthink/v1/traces`);
  return ((await listed.json()) as { items: unknown[] }).items.length;
}

test("test_h07_3 run the sample, open its trace, cancel another and keep nothing", async ({
  page,
}) => {
  await page.goto(`${gateway.origin}/setup`);
  await signIn(page);
  await page.getByRole("link", { name: "Try the built-in example in the playground" }).click();

  const message = page.getByLabel("Your message");
  const run = page.getByRole("button", { name: "Run", exact: true });
  const result = page.getByRole("region", { name: "Result" });
  const answer = result.getByTestId("answer");
  const prepare = async () => {
    await page.getByRole("button", { name: /CI-01/ }).click();
    await page.getByRole("button", { name: "Preview" }).click();
    await expect(run).toBeEnabled();
  };

  await prepare();
  await expect(page.getByText("Built-in example. No model is called.")).toBeVisible();
  expect(await runs(page)).toBe(0);
  await picture(page, "h07-ready");

  await run.dblclick();
  await expect(result.getByText("Finished: the whole answer arrived.")).toBeVisible();
  await expect(answer).toContainText("The fix is not confirmed.");
  await expect(result.getByText("Not verified: nobody has checked this answer or run a fix from it.")).toBeVisible();
  await expect(result.getByText("$0.000000000", { exact: true })).toBeVisible();
  expect(await runs(page)).toBe(1);
  await picture(page, "h07-finished");

  const link = result.getByRole("link", { name: "Open the trace" });
  const href = await link.getAttribute("href");
  await link.click();
  await expect(page).toHaveURL(`${gateway.origin}${href}`);
  await expect(page.getByText("built-in-example").first()).toBeVisible();

  await page.getByRole("link", { name: "Playground" }).click();
  await expect(message).toHaveValue("");
  await prepare();
  await run.click();
  await expect(answer).toContainText("API_BASE_URL");
  await page.getByRole("button", { name: "Cancel" }).click();
  await expect(result.getByText("Cancelled. The answer is not complete.")).toBeVisible();
  await expect(result.getByRole("heading", { name: "Partial answer" })).toBeVisible();
  await expect(result.getByText(/Unresolved: not yet known/)).toBeVisible();
  await expect(result.getByText(/client_disconnected/)).toBeVisible();
  const partial = (await answer.textContent()) ?? "";
  expect(partial.match(/Built-in example/g)).toHaveLength(1);
  expect(partial).not.toContain("The fix is not confirmed.");
  await picture(page, "h07-cancelled");

  await page.getByRole("button", { name: "Reset to a blank session" }).click();
  await expect(result).toHaveCount(0);
  await expect(message).toHaveValue("");

  await page.getByRole("button", { name: /CI-01/ }).click();
  await page.reload();
  await expect(message).toHaveValue("");

  // A new sign-in starts the signed-in views afresh, as a project change does.
  await page.getByRole("button", { name: /CI-01/ }).click();
  await page.getByRole("button", { name: "Sign out" }).click();
  // The code shares the terminal with the request log: let that line finish first.
  await expect.poll(() => gateway.output()).toContain("DELETE /zipthink/v1/session 204");
  await signIn(page);
  await page.getByRole("link", { name: "Playground" }).click();
  await expect(message).toHaveValue("");
  const stored = await page.evaluate(() => localStorage.length + sessionStorage.length);
  expect(stored).toBe(0);
});

test("the selected connection needs a limit, and a broken stream has no settled cost", async ({
  page,
}) => {
  let calls = 0;
  const event = (data: { type: string; [field: string]: unknown }) =>
    `event: ${data.type}\ndata: ${JSON.stringify(data)}\n\n`;
  // Starts an answer and hangs up before its end.
  const provider = createServer((request, response) => {
    request.resume();
    request.on("end", () => {
      calls += 1;
      const usage = { input_tokens: 10, output_tokens: 1 };
      const message = { id: "msg", type: "message", role: "assistant", model: "mock-small" };
      response.writeHead(200, { "content-type": "text/event-stream" });
      response.write(
        event({ type: "message_start", message: { ...message, content: [], usage } }) +
          event({
            type: "content_block_delta",
            index: 0,
            delta: { type: "text_delta", text: "Half an ans" },
          }),
      );
      setTimeout(() => response.destroy(), 300);
    });
  });
  await new Promise<void>((done) => provider.listen(0, "127.0.0.1", done));
  const { port } = provider.address() as AddressInfo;
  const priced = await startGateway((config) =>
    config
      .replace("provider: mock\n", `provider: mock\n    base_url: http://127.0.0.1:${port}\n`)
      .replace('project_limit_usd: "0.00"', 'project_limit_usd: "1.00"')
      .replace('max_spend_usd: "0.00"', 'max_spend_usd: "1.00"'),
  );
  try {
    await page.goto(`${priced.origin}/playground`);
    await signIn(page, priced);
    await page.getByLabel("Your message").fill("Why did CI fail?");
    await page.getByRole("radio", { name: /Selected connection/ }).check();
    const preview = page.getByRole("button", { name: "Preview" });
    const run = page.getByRole("button", { name: "Run", exact: true });
    const limit = page.getByLabel(/Spend limit/);

    await preview.click();
    await expect(page.getByText("A spend limit is required")).toBeVisible();
    await limit.fill("0.000001");
    await preview.click();
    await expect(page.getByText("The highest cost is above your limit.")).toBeVisible();
    await expect(run).toBeDisabled();
    expect(calls).toBe(0);

    await limit.fill("0.50");
    await preview.click();
    await run.click();
    const result = page.getByRole("region", { name: "Result" });
    await expect(result.getByRole("heading", { name: "Partial answer" })).toBeVisible();
    await expect(result.getByTestId("answer")).toHaveText("Half an ans");
    await expect(result.getByText(/Unresolved: not yet known \(up to \$0\.0*[1-9]/)).toBeVisible();
    expect(calls).toBe(1);
  } finally {
    await priced.stop();
    provider.closeAllConnections();
    provider.close();
  }
});
