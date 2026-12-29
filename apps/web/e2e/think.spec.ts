import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

import { expect, test, type BrowserContext, type Page } from "@playwright/test";

import { startGateway, type Gateway } from "./gateway";

const ROOT = resolve(import.meta.dirname, "../../..");
const FAKE_CLAUDE = join(ROOT, "target/debug/examples/fake_claude");
const FAKE_CODEX = join(ROOT, "target/debug/examples/fake_codex");
/** Saves a picture of the page into `ZIPTHINK_SCREENSHOTS`, if that is set. */
async function picture(page: Page, name: string) {
  const directory = process.env.ZIPTHINK_SCREENSHOTS;
  if (!directory) return;
  mkdirSync(directory, { recursive: true });
  await page.screenshot({ path: join(directory, `${name}.png`), fullPage: true });
}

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

function readFakeFile(gateway: Gateway, provider: "claude" | "codex", name: string): string | null {
  const p = join(gateway.directory, "data/accounts", provider, name);
  if (!existsSync(p)) return null;
  return readFileSync(p, "utf8");
}

function isPidAlive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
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
  await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
}

const SAMPLE_PROMPT =
  'Our test job fails with "TypeError: Failed to parse URL from undefined/v1/users". The log shows config/test.ts:17:9 reading API_BASE_URL. It passed yesterday and we only merged a CI cleanup. What is wrong, and what should I check first?';

test.describe("Ticket 4 prompt and live steps UI with fake CLIs", () => {
  test.beforeAll(() => {
    requireFakeBinaries();
  });

  test("connect, ready, running, done, What was sent, phone, and dark mode screenshots", async ({
    browser,
  }) => {
    const gateway = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      writeFakeConfig(gateway, "claude", {
        logged_in: false,
        email: "claire@example.test",
        expected_code: "GOOD-CODE-1234",
        turns: [
          {
            deltas: [
              'Test job: "Failed to parse URL from undefined/v1/users". ',
              "config/test.ts:17:9 reads API_BASE_URL. Passed yesterday; only change: CI cleanup merge. Need: cause + first check.",
            ],
            delay_ms: 80,
            model: "claude-haiku-5.5",
            usage: { input_tokens: 61, cache_read_input_tokens: 0, cache_creation_input_tokens: 0, output_tokens: 44 },
          },
          {
            deltas: [
              'API_BASE_URL is almost certainly not set in the test job. The code at config/test.ts:17:9 reads it, gets undefined, and builds the address "undefined/v1/users", which cannot be parsed.\n\n',
              "The CI cleanup is the likely cause, since it is the only change since the last passing run.\n\n",
              "Check first: open the diff of that merge and look for API_BASE_URL in the job's env block. If it was removed, put it back and run the job again. Until that run passes, this is a likely cause and not a confirmed one.",
            ],
            delay_ms: 80,
            model: "claude-haiku-5.5",
            usage: { input_tokens: 128, cache_read_input_tokens: 0, cache_creation_input_tokens: 0, output_tokens: 118 },
          },
        ],
      });
      writeFakeConfig(gateway, "codex", {
        logged_in: false,
        email: "cody@example.test",
        auto_complete_ms: 200,
        turn: {
          deltas: [
            "API_BASE_URL unset in CI; cleanup merge likely removed it. ",
            "Check: diff of CI env block. Fix: restore var. Unconfirmed until rerun.",
          ],
          delay_ms: 450,
          model: "gpt-6.3-astra",
          usage: { inputTokens: 44, cachedInputTokens: 0, outputTokens: 33, totalTokens: 77 },
        },
      });

      const ctx = await browser.newContext({
        viewport: { width: 1280, height: 820 },
        colorScheme: "light",
      });
      try {
        await mockProviderPages(ctx);
        const page = await ctx.newPage();
        await signIn(gateway, page);

        // 1. Connect screen screenshot.
        await expect(
          page.getByRole("heading", { level: 1, name: "Connect a model to start" }),
        ).toBeVisible();
        await picture(page, "connect");

        // Connect Claude.
        const popup1Promise = ctx.waitForEvent("page");
        await page.getByRole("button", { name: "Connect Claude" }).click();
        const popup1 = await popup1Promise;
        await popup1.close();
        await page.getByLabel("If Claude shows you a code, paste it here").fill("GOOD-CODE-1234");
        await page.getByRole("button", { name: "Continue" }).click();
        await expect(page.getByRole("heading", { level: 1, name: "What do you want to know?" })).toBeVisible();

        // Connect Codex via header accounts pill.
        const popup2Promise = ctx.waitForEvent("page");
        await page
          .getByRole("button", { name: "Accounts: Claude connected, Codex not connected" })
          .click();
        await page.getByRole("button", { name: "Connect Codex" }).click();
        const popup2 = await popup2Promise;
        await popup2.close();
        await expect(
          page.getByRole("button", { name: "Accounts: Claude connected, Codex connected" }),
        ).toBeVisible({ timeout: 10_000 });

        // 2. Ready screen screenshot.
        await expect(page.getByLabel("Cheap")).toHaveValue("claude:haiku");
        await expect(page.getByLabel("Smart")).toHaveValue("codex:gpt-6.3-astra");
        await page.getByLabel("Your prompt").fill(SAMPLE_PROMPT);
        await picture(page, "ready");

        // 3. Running screen screenshot (capture while step 2 is live).
        await page.getByRole("button", { name: "Run" }).click();
        await expect(
          page.getByRole("heading", { level: 2, name: "GPT-6.3-Astra is answering" }),
        ).toBeVisible({ timeout: 10_000 });
        await picture(page, "running");

        // 4. Done screen screenshot.
        await expect(
          page.getByRole("heading", { level: 2, name: "Written out by Claude Haiku" }),
        ).toBeVisible({ timeout: 10_000 });
        await expect(page.getByRole("button", { name: "Copy answer" })).toBeVisible();
        await expect(page.getByText("Smart model: 44 tokens read, 33 written.")).toBeVisible();
        await picture(page, "done");

        // Verify "What was sent" opens and shows Codex note only on step 2.
        const items = page.locator("ol.steps > li");
        await items.nth(0).locator("summary").click();
        await expect(items.nth(0)).not.toContainText("Codex adds its own instructions");
        await items.nth(1).locator("summary").click();
        await expect(items.nth(1)).toContainText(
          "Codex adds its own instructions, which ZipThink cannot show. They are included in the token count.",
        );

        // Phone width (390px) screenshot & no horizontal overflow at 360px.
        await items.nth(0).locator("summary").click();
        await items.nth(1).locator("summary").click();
        await page.setViewportSize({ width: 390, height: 844 });
        expect(
          await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth),
        ).toBeLessThanOrEqual(0);
        await picture(page, "phone");

        await page.setViewportSize({ width: 360, height: 740 });
        expect(
          await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth),
        ).toBeLessThanOrEqual(0);

        // Prompt must not be in localStorage/sessionStorage/URL.
        const leaked = await page.evaluate(() => ({
          ls: JSON.stringify(localStorage),
          ss: JSON.stringify(sessionStorage),
          href: location.href,
        }));
        expect(leaked.ls).not.toContain("API_BASE_URL");
        expect(leaked.ss).not.toContain("API_BASE_URL");
        expect(leaked.href).not.toContain("API_BASE_URL");

        // Dark mode done screenshot.
        await page.emulateMedia({ colorScheme: "dark" });
        await page.setViewportSize({ width: 1280, height: 820 });
        await picture(page, "done-dark");
      } finally {
        await ctx.close();
      }
    } finally {
      await gateway.stop();
    }
  });

  test("failure in step 2 keeps step 1, marks step 3 Not run, and renders HTML as plain text", async ({
    page,
  }) => {
    const gateway = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      writeFakeConfig(gateway, "claude", {
        logged_in: true,
        email: "claire@example.test",
        turn: {
          result_text:
            'Test job: "Failed to parse URL from undefined/v1/users". config/test.ts:17:9 reads API_BASE_URL. <img src=x onerror="window.__zt=1"><script>window.__zt=2</script>',
          model: "claude-haiku-5.5",
          usage: { input_tokens: 61, cache_read_input_tokens: 0, cache_creation_input_tokens: 0, output_tokens: 44 },
        },
      });
      writeFakeConfig(gateway, "codex", {
        logged_in: true,
        email: "cody@example.test",
        turn: {
          fail_message: "Your ChatGPT plan has reached its usage limit.",
          fail_code: "usage_limit_exceeded",
        },
      });

      await page.setViewportSize({ width: 1280, height: 820 });
      await signIn(gateway, page);
      await page.getByLabel("Your prompt").fill(SAMPLE_PROMPT);
      await page.getByRole("button", { name: "Run" }).click();

      await expect(
        page.getByRole("heading", { level: 2, name: "GPT-6.3-Astra did not answer" }),
      ).toBeVisible({ timeout: 10_000 });
      await expect(page.getByRole("heading", { level: 2, name: "Not run" })).toBeVisible();
      await expect(page.getByRole("alert").first()).toBeVisible();
      await expect(page.locator("ol.steps img")).toHaveCount(0);
      await expect(page.locator("ol.steps script")).toHaveCount(0);
      expect(await page.evaluate(() => (window as unknown as Record<string, unknown>).__zt)).toBeUndefined();
      await expect(page.locator("ol.steps")).toContainText('<img src=x onerror="window.__zt=1">');
      await picture(page, "failed");
    } finally {
      await gateway.stop();
    }
  });

  test("Stop mid-claude kills process; Stop mid-codex sends turn/interrupt", async ({ page }) => {
    const gateway = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      writeFakeConfig(gateway, "claude", {
        logged_in: true,
        email: "claire@example.test",
        pid_file: true,
        turn: {
          deltas: ["Working on shortening... "],
          delay_ms: 50,
          hang_ms: 20_000,
        },
      });
      writeFakeConfig(gateway, "codex", {
        logged_in: true,
        email: "cody@example.test",
        turn: {
          hang_until_interrupt: true,
        },
      });

      await signIn(gateway, page);
      await page.getByLabel("Your prompt").fill("Stop test");
      await page.getByRole("button", { name: "Run" }).click();

      await expect(
        page.getByRole("heading", { level: 2, name: "Claude Haiku is shortening your prompt" }),
      ).toBeVisible();
      await expect.poll(() => readFakeFile(gateway, "claude", "turn.pid")).toBeTruthy();
      const claudePid = Number(readFakeFile(gateway, "claude", "turn.pid")!.trim());

      await page.getByRole("button", { name: "Stop" }).click();
      await expect(
        page.getByRole("heading", { level: 2, name: "Claude Haiku stopped" }),
      ).toBeVisible();
      await expect.poll(() => isPidAlive(claudePid), { timeout: 5_000 }).toBe(false);

      // Now pick Codex for both cheap & smart, run, and stop to verify turn/interrupt.
      await page.getByLabel("Cheap").selectOption("codex:gpt-6-luna");
      await page.getByLabel("Smart").selectOption("codex:gpt-6.3-astra");
      await page.getByRole("button", { name: "Run again" }).click();

      await expect(page.getByText("working...")).toBeVisible({ timeout: 10_000 });
      await page.getByRole("button", { name: "Stop" }).click();
      await expect(
        page.getByRole("heading", { level: 2, name: "GPT-6-Luna stopped" }),
      ).toBeVisible();
      await expect
        .poll(() => readFakeFile(gateway, "codex", "interrupted_turns.json"), { timeout: 5_000 })
        .toContain("turn_");
    } finally {
      await gateway.stop();
    }
  });

  test("leaving the page and signing out abort active runs", async ({ page }) => {
    const gateway = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      writeFakeConfig(gateway, "claude", {
        logged_in: true,
        email: "claire@example.test",
        pid_file: true,
        turn: {
          hang_ms: 20_000,
        },
      });
      writeFakeConfig(gateway, "codex", {
        logged_in: true,
        email: "cody@example.test",
      });

      await signIn(gateway, page);
      await page.getByLabel("Your prompt").fill("Navigate away test");
      await page.getByRole("button", { name: "Run" }).click();
      await expect.poll(() => readFakeFile(gateway, "claude", "turn.pid")).toBeTruthy();
      const pid1 = Number(readFakeFile(gateway, "claude", "turn.pid")!.trim());

      await page.getByRole("link", { name: "Advanced" }).click();
      await expect.poll(() => isPidAlive(pid1), { timeout: 5_000 }).toBe(false);

      // Go back, start another run, and reload: must abort and forget prompt.
      await page.goto(await printed(gateway));
      await page.getByLabel("Your prompt").fill("Reload test secret");
      await page.getByRole("button", { name: "Run" }).click();
      await expect.poll(() => Number(readFakeFile(gateway, "claude", "turn.pid")?.trim() ?? "0")).not.toBe(pid1);
      const pid2 = Number(readFakeFile(gateway, "claude", "turn.pid")!.trim());
      await page.reload();
      await expect.poll(() => isPidAlive(pid2), { timeout: 5_000 }).toBe(false);
      await expect(page.getByLabel("Your prompt")).toHaveValue("");

      // Go to Advanced to sign out.
      await page.getByRole("link", { name: "Advanced" }).click();

      // Sign out from Advanced clears session.
      await page.getByRole("button", { name: "Sign out" }).click();
      await expect(
        page.getByRole("heading", { level: 1, name: /Open ZipThink|Sign in/i }),
      ).toBeVisible();
    } finally {
      await gateway.stop();
    }
  });
});
