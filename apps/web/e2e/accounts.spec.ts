import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

import { expect, test, type BrowserContext, type Page } from "@playwright/test";

import { startGateway, type Gateway } from "./gateway";

const ROOT = resolve(import.meta.dirname, "../../..");
const FAKE_CLAUDE = join(ROOT, "target/debug/examples/fake_claude");
const FAKE_CODEX = join(ROOT, "target/debug/examples/fake_codex");
const SHOTS = "/home/kit/.traycer/worktrees/ankojh__zipthink/shots-ticket2";

function requireFakeBinaries() {
  for (const [name, bin] of [
    ["fake_claude", FAKE_CLAUDE],
    ["fake_codex", FAKE_CODEX],
  ] as const) {
    if (!existsSync(bin)) {
      throw new Error(
        `Missing ${name} at ${bin}. Run \`cargo build --locked -p zipthink-accounts --examples\`.`,
      );
    }
  }
}

function writeFakeConfig(gateway: Gateway, provider: "claude" | "codex", value: object) {
  const dir = join(gateway.directory, "data/accounts", provider);
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  writeFileSync(join(dir, "fake.json"), JSON.stringify(value), { mode: 0o600 });
}

async function printed(gateway: Gateway) {
  const code = await gateway.code();
  const pattern = new RegExp(`open: (http://127\\.0\\.0\\.1:\\d+/#code=${code})`);
  await expect.poll(() => pattern.exec(gateway.output())?.[1]).toBeTruthy();
  return pattern.exec(gateway.output())![1]!;
}

async function mockProviderPages(context: BrowserContext) {
  await context.route(/^https:\/\/(platform\.claude\.com|auth\.openai\.com)\//, (route) =>
    route.fulfill({
      status: 200,
      contentType: "text/html",
      body: "<!doctype html><title>Mock Provider</title><p>Mock provider sign-in page</p>",
    }),
  );
}

async function signIn(gateway: Gateway, page: Page) {
  await page.goto(await printed(gateway));
  await expect(
    page.getByRole("heading", { level: 1, name: "Connect a model to start" }),
  ).toBeVisible();
}

test.describe("Ticket 2 accounts UI with fake CLIs", () => {
  let gateway: Gateway;

  test.beforeAll(async () => {
    requireFakeBinaries();
    mkdirSync(SHOTS, { recursive: true });
    gateway = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    writeFakeConfig(gateway, "claude", {
      logged_in: false,
      email: "claire@example.test",
      expected_code: "GOOD-CODE-1234",
      pid_file: true,
    });
    writeFakeConfig(gateway, "codex", {
      logged_in: false,
      email: "cody@example.test",
      verification_url: "https://auth.openai.com/codex/device",
      user_code: "WXYZ-5678",
      auto_complete_ms: 2500,
      pid_file: true,
    });
  });

  test.afterAll(async () => {
    await gateway?.stop();
  });

  test("connect screen captures light, dark, and 360px with keyboard focus and no overflow", async ({
    browser,
  }) => {
    const lightCtx = await browser.newContext({
      viewport: { width: 1280, height: 720 },
      colorScheme: "light",
    });
    try {
      const page = await lightCtx.newPage();
      await signIn(gateway, page);
      await expect(page.getByRole("button", { name: "Connect Claude" })).toBeVisible();
      await expect(page.getByRole("button", { name: "Connect Codex" })).toBeVisible();
      await page.screenshot({ path: join(SHOTS, "connect.png"), fullPage: true });

      await page.setViewportSize({ width: 360, height: 740 });
      const headingOutline = await page
        .getByRole("heading", { level: 1, name: "Connect a model to start" })
        .evaluate((el) => getComputedStyle(el).outlineStyle);
      expect(headingOutline).toBe("none");

      const stops = await page.evaluate(() => document.querySelectorAll("a, button, input").length);
      expect(stops).toBeGreaterThan(0);
      for (let press = 0; press < stops; press += 1) {
        await page.keyboard.press("Tab");
        const visible = await page.evaluate(() => {
          const element = document.activeElement;
          if (!element || element === document.body) return true;
          const style = getComputedStyle(element);
          return style.outlineStyle !== "none" || style.boxShadow !== "none";
        });
        expect(visible).toBe(true);
      }
      expect(
        await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth),
      ).toBeLessThanOrEqual(0);
      await page.screenshot({ path: join(SHOTS, "connect-360.png"), fullPage: true });
    } finally {
      await lightCtx.close();
    }

    const darkCtx = await browser.newContext({
      viewport: { width: 1280, height: 720 },
      colorScheme: "dark",
    });
    try {
      const page = await darkCtx.newPage();
      await signIn(gateway, page);
      await page.screenshot({ path: join(SHOTS, "connect-dark.png"), fullPage: true });
    } finally {
      await darkCtx.close();
    }
  });

  test("claude popup tab, wrong code error, good code connected chip, and disconnect", async ({
    page,
    context,
  }) => {
    await page.setViewportSize({ width: 1280, height: 720 });
    await mockProviderPages(context);
    await signIn(gateway, page);

    // Connect Claude -> opens popup tab -> shows signing-in card.
    const popupPromise = context.waitForEvent("page");
    await page.getByRole("button", { name: "Connect Claude" }).click();
    const popup = await popupPromise;
    await expect(popup).toHaveURL(/^https:\/\/platform\.claude\.com\//);
    await popup.close();

    await expect(page.getByRole("heading", { level: 1, name: "Finish signing in" })).toBeVisible();
    await page.screenshot({ path: join(SHOTS, "signing-in-claude.png"), fullPage: true });

    // Submit wrong code -> safe error alert (session stays valid).
    await page.getByLabel("If Claude shows you a code, paste it here").fill("WRONG-CODE");
    await page.getByRole("button", { name: "Continue" }).click();
    await expect(page.getByRole("alert").first()).toContainText("code was not accepted");

    // Reconnect and submit good code.
    const popup2Promise = context.waitForEvent("page");
    await page.getByRole("button", { name: "Connect Claude" }).click();
    const popup2 = await popup2Promise;
    await expect(popup2).toHaveURL(/^https:\/\/platform\.claude\.com\//);
    await popup2.close();

    await page.getByLabel("If Claude shows you a code, paste it here").fill("GOOD-CODE-1234");
    await page.getByRole("button", { name: "Continue" }).click();

    await expect(page.getByText("claire@example.test")).toBeVisible();
    await expect(page.getByText("Connected", { exact: true })).toBeVisible();
    await expect(page.getByRole("button", { name: "Disconnect" })).toBeVisible();
    await page.screenshot({ path: join(SHOTS, "connected.png"), fullPage: true });

    await page.getByRole("button", { name: "Disconnect" }).click();
    await expect(
      page.getByRole("heading", { level: 1, name: "Connect a model to start" }),
    ).toBeVisible();
  });

  test("codex browser waiting, switch to device code, auto-complete connected, and disconnect", async ({
    page,
    context,
  }) => {
    await page.setViewportSize({ width: 1280, height: 720 });
    await mockProviderPages(context);
    await signIn(gateway, page);

    const popupPromise = context.waitForEvent("page");
    await page.getByRole("button", { name: "Connect Codex" }).click();
    const popup = await popupPromise;
    await expect(popup).toHaveURL(/^https:\/\/auth\.openai\.com\//);
    await popup.close();

    await expect(page.getByText("Waiting for ChatGPT…")).toBeVisible();
    await page.screenshot({ path: join(SHOTS, "signing-in-codex.png"), fullPage: true });

    await page.getByRole("button", { name: "Page did not load? Use a code" }).click();
    await expect(page.getByText("WXYZ-5678")).toBeVisible();
    await expect(page.getByRole("button", { name: "Copy code" })).toBeVisible();
    const openLink = page.getByRole("link", { name: "Open ChatGPT" });
    await expect(openLink).toHaveAttribute("href", "https://auth.openai.com/codex/device");
    await page.screenshot({ path: join(SHOTS, "codex-code.png"), fullPage: true });

    // auto_complete_ms (2500ms) + 2s polling completes to connected chip.
    await expect(page.getByText("cody@example.test")).toBeVisible({ timeout: 10_000 });
    await expect(page.getByText("Connected", { exact: true })).toBeVisible();

    await page.getByRole("button", { name: "Disconnect" }).click();
    await expect(
      page.getByRole("heading", { level: 1, name: "Connect a model to start" }),
    ).toBeVisible();
  });
});

test.describe("Ticket 2 not-installed UI", () => {
  let gateway: Gateway;

  test.beforeAll(async () => {
    mkdirSync(SHOTS, { recursive: true });
    gateway = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: "/nonexistent/zipthink-e2e-claude",
      ZIPTHINK_CODEX_BIN: "/nonexistent/zipthink-e2e-codex",
    });
  });

  test.afterAll(async () => {
    await gateway?.stop();
  });

  test("shows npm install commands and Check again", async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 720 });
    await signIn(gateway, page);

    await expect(page.getByText("npm install -g @anthropic-ai/claude-code")).toBeVisible();
    await expect(page.getByText("npm install -g @openai/codex")).toBeVisible();
    const checkButtons = page.getByRole("button", { name: "Check again" });
    await expect(checkButtons).toHaveCount(2);
    await page.screenshot({ path: join(SHOTS, "not-installed.png"), fullPage: true });

    await checkButtons.first().click();
    await expect(page.getByText("npm install -g @anthropic-ai/claude-code")).toBeVisible();
  });
});
