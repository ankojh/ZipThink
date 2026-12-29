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

test.describe("One-flow prompt and live steps UI with fake CLIs", () => {
  test.beforeAll(() => {
    requireFakeBinaries();
  });

  test("ready, shortening, thinking, writing, done, sent dialog, phone, and dark mode screenshots", async ({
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
              'Test job: "TypeError: Failed to parse URL from undefined/v1/users". ',
              "config/test.ts:17:9 reads API_BASE_URL. Passed yesterday; only a CI cleanup merged. Cause, and first check?",
            ],
            delay_ms: 450,
            model: "claude-haiku-5.5",
            usage: { input_tokens: 1261, cache_read_input_tokens: 0, cache_creation_input_tokens: 0, output_tokens: 44 },
          },
          {
            deltas: [
              'API_BASE_URL is almost certainly not set in the test job. The code at config/test.ts:17:9 reads it, gets undefined, and builds the address "undefined/v1/users", which cannot be parsed.\n\n',
              "The CI cleanup is the likely cause, since it is the only change since the last passing run.\n\n",
              "Check first: open the diff of that merge and look for API_BASE_URL in the job's env block. If it was removed, put it back and run the job again. Until that run passes, this is a likely cause and not a confirmed one.",
            ],
            delay_ms: 450,
            model: "claude-haiku-5.5",
            usage: { input_tokens: 1328, cache_read_input_tokens: 0, cache_creation_input_tokens: 0, output_tokens: 118 },
          },
        ],
      });
      writeFakeConfig(gateway, "codex", {
        logged_in: false,
        email: "cody@example.test",
        auto_complete_ms: 200,
        turn: {
          deltas: [
            "API_BASE_URL unset in CI. Cleanup merge likely removed it.\n",
            "Check first: diff of the CI env block.\nFix: restore it. Unconfirmed until rerun.",
          ],
          delay_ms: 700,
          model: "gpt-6.3-astra",
          usage: { inputTokens: 4108, cachedInputTokens: 0, outputTokens: 33, totalTokens: 4141 },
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

        // 1. Ready screenshot (desktop + phone).
        await expect(page.getByLabel("Cheap model")).toHaveValue("claude:haiku");
        await expect(page.getByLabel("Smart model")).toHaveValue("codex:gpt-6.3-astra");
        await page.getByLabel("Your prompt").fill(SAMPLE_PROMPT);
        await picture(page, "ready");

        await page.setViewportSize({ width: 390, height: 844 });
        expect(
          await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth),
        ).toBeLessThanOrEqual(0);
        await picture(page, "phone-ready");
        await page.setViewportSize({ width: 1280, height: 820 });

        // 2. Shortening screenshot.
        await page.getByRole("button", { name: "Run" }).click();
        await expect(
          page.getByRole("heading", { level: 2, name: "Claude Haiku is shortening it" }),
        ).toBeVisible({ timeout: 10_000 });
        await expect(page.locator("p.in")).toContainText("Test job:");
        await expect(page.locator("li.flow-step")).toHaveCount(1);
        await picture(page, "shortening");

        // 3. Thinking screenshot (before first delta from smart model).
        await expect(
          page.getByRole("heading", { level: 2, name: /GPT-6\.3-Astra is thinking/ }),
        ).toBeVisible({ timeout: 10_000 });
        await expect(page.locator(".mind.big .orb.live.orb-big")).toBeVisible();
        await expect(page.locator("li.flow-step")).toHaveCount(2);
        await picture(page, "thinking");

        // 4. Writing screenshot.
        await expect(
          page.getByRole("heading", { level: 2, name: "Claude Haiku is writing it out" }),
        ).toBeVisible({ timeout: 10_000 });
        await expect(page.locator("li.flow-step")).toHaveCount(3);
        await picture(page, "writing");

        // 5. Done screenshot.
        await expect(
          page.getByRole("heading", { level: 2, name: "Claude Haiku wrote it out" }),
        ).toBeVisible({ timeout: 10_000 });
        await expect(page.getByRole("button", { name: "Copy answer" })).toBeVisible();
        await expect(page.getByText(/Smart model:/)).toHaveCount(0);
        await picture(page, "done");

        // 6. Native <dialog> "What was sent" (Codex step includes its own-instructions note).
        const sentButtons = page.getByRole("button", { name: "What was sent" });
        await expect(sentButtons).toHaveCount(3);
        await sentButtons.nth(0).click();
        const claudeDialog = page.getByRole("dialog", { name: "Sent to Claude Haiku" });
        await expect(claudeDialog).toBeVisible();
        await expect(claudeDialog).not.toContainText("Codex adds its own instructions");
        await page.keyboard.press("Escape");
        await expect(claudeDialog).toBeHidden();
        await expect(sentButtons.nth(0)).toBeFocused();

        await sentButtons.nth(1).click();
        const codexDialog = page.getByRole("dialog", { name: "Sent to GPT-6.3-Astra" });
        await expect(codexDialog).toBeVisible();
        await expect(codexDialog).toContainText(
          "Codex adds its own instructions, which ZipThink cannot show. They are included in the token count.",
        );
        await picture(page, "sent");
        // Clicking inside dialog padding must NOT close it; clicking the backdrop must close it.
        const dBox = (await codexDialog.boundingBox())!;
        await page.mouse.click(dBox.x + 8, dBox.y + 8);
        await expect(codexDialog).toBeVisible();
        await page.mouse.click(Math.max(4, dBox.x - 20), dBox.y + 20);
        await expect(codexDialog).toBeHidden();
        await expect(sentButtons.nth(1)).toBeFocused();
        await sentButtons.nth(1).click();
        await expect(codexDialog).toBeVisible();
        await codexDialog.getByRole("button", { name: "Close" }).click();
        await expect(codexDialog).toBeHidden();
        await expect(sentButtons.nth(1)).toBeFocused();

        // 7. Phone width (390px) done screenshot & 360px overflow check.
        await page.setViewportSize({ width: 390, height: 844 });
        expect(
          await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth),
        ).toBeLessThanOrEqual(0);
        await picture(page, "phone-done");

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

        // 8. Dark mode done screenshot.
        await page.emulateMedia({ colorScheme: "dark" });
        await page.setViewportSize({ width: 1280, height: 820 });
        await picture(page, "done-dark");

        // 9. Ask something else clears prompt and returns to centered ready screen.
        await page.getByRole("button", { name: "Ask something else" }).click();
        await expect(page.getByRole("heading", { level: 1, name: "What do you want to know?" })).toBeVisible();
        await expect(page.getByLabel("Your prompt")).toHaveValue("");
        await expect(page.getByLabel("Your prompt")).toBeFocused();
      } finally {
        await ctx.close();
      }
    } finally {
      await gateway.stop();
    }
  });

  test("flow outline matches taper path endpoints across viewport widths", async ({ page }) => {
    const gateway = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      writeFakeConfig(gateway, "claude", {
        logged_in: true,
        email: "claire@example.test",
        turns: [
          { result_text: "Short prompt.", model: "claude-haiku-5.5" },
          { result_text: "Full answer.", model: "claude-haiku-5.5" },
        ],
      });
      writeFakeConfig(gateway, "codex", {
        logged_in: true,
        email: "cody@example.test",
        turn: { result_text: "Brief answer.", model: "gpt-6.3-astra" },
      });

      await page.setViewportSize({ width: 1280, height: 900 });
      await signIn(gateway, page);
      await page.getByLabel("Your prompt").fill(SAMPLE_PROMPT);
      await page.getByRole("button", { name: "Run" }).click();
      await expect(page.getByRole("button", { name: "Ask something else" })).toBeVisible({
        timeout: 10_000,
      });

      const widths = [320, 360, 390, 480, 599, 600, 601, 700, 768, 800, 1280, 1920];
      const errors: string[] = [];

      for (const width of widths) {
        await page.setViewportSize({ width, height: 900 });
        await page.waitForTimeout(50);
        const result = await page.evaluate((vw) => {
          function pathEndpoints(svg: SVGSVGElement) {
            const path = svg.querySelector("path");
            if (!path) throw new Error("missing path in taper svg");
            const d = path.getAttribute("d") ?? "";
            const ctm = svg.getScreenCTM();
            if (!ctm) throw new Error("missing screen CTM");

            // Collect actual anchor points (M, H, C end points) in SVG user space.
            const tokens = d.match(/[A-Za-z]|-?\d*\.?\d+/g) ?? [];
            const pts: Array<{ x: number; y: number }> = [];
            let i = 0;
            let cmd = "";
            let cx = 0;
            let cy = 0;
            while (i < tokens.length) {
              if (/^[A-Za-z]$/.test(tokens[i]!)) {
                cmd = tokens[i]!;
                i++;
                if (cmd === "Z" || cmd === "z") continue;
              }
              if (cmd === "M") {
                cx = Number(tokens[i++]!);
                cy = Number(tokens[i++]!);
                pts.push({ x: cx, y: cy });
              } else if (cmd === "H") {
                cx = Number(tokens[i++]!);
                pts.push({ x: cx, y: cy });
              } else if (cmd === "V") {
                cy = Number(tokens[i++]!);
                pts.push({ x: cx, y: cy });
              } else if (cmd === "L") {
                cx = Number(tokens[i++]!);
                cy = Number(tokens[i++]!);
                pts.push({ x: cx, y: cy });
              } else if (cmd === "C") {
                i += 4; // skip control points
                cx = Number(tokens[i++]!);
                cy = Number(tokens[i++]!);
                pts.push({ x: cx, y: cy });
              }
            }
            const ys = pts.map((p) => p.y);
            const minY = Math.min(...ys);
            const maxY = Math.max(...ys);
            const mapPt = (p: { x: number; y: number }) => {
              const out = new DOMPoint(p.x, p.y).matrixTransform(ctm);
              return { x: out.x, y: out.y };
            };
            const topPts = pts.filter((p) => Math.abs(p.y - minY) < 0.01).map(mapPt);
            const botPts = pts.filter((p) => Math.abs(p.y - maxY) < 0.01).map(mapPt);
            return {
              topLeft: Math.min(...topPts.map((p) => p.x)),
              topRight: Math.max(...topPts.map((p) => p.x)),
              bottomLeft: Math.min(...botPts.map((p) => p.x)),
              bottomRight: Math.max(...botPts.map((p) => p.x)),
            };
          }

          const errs: string[] = [];
          const topSheet = document.querySelector(".flow > form.sheet")!.getBoundingClientRect();
          const coreTop = document.querySelector(".core.core-top")!.getBoundingClientRect();
          const coreBot = document.querySelector(".core.core-bottom")!.getBoundingClientRect();
          const botSheet = document.querySelector(".sheet.open-above")!.getBoundingClientRect();
          const tapers = Array.from(document.querySelectorAll(".flow .taper"));
          if (tapers.length !== 2) {
            errs.push(`vw=${vw}: expected 2 tapers, got ${tapers.length}`);
            return errs;
          }

          const visibleSvgs: SVGSVGElement[] = [];
          for (let idx = 0; idx < tapers.length; idx++) {
            const svgs = Array.from(tapers[idx]!.querySelectorAll("svg"));
            const shown = svgs.filter((s) => getComputedStyle(s).display !== "none");
            if (shown.length !== 1) {
              errs.push(`vw=${vw} taper${idx + 1}: expected 1 displayed SVG, got ${shown.length}`);
            }
            visibleSvgs.push(shown[0] ?? svgs[0]!);
          }

          const t1 = pathEndpoints(visibleSvgs[0]!);
          const t2 = pathEndpoints(visibleSvgs[1]!);

          const check = (label: string, a: number, b: number) => {
            if (Math.abs(a - b) > 1) {
              errs.push(`vw=${vw} ${label}: ${a.toFixed(2)} vs ${b.toFixed(2)} (Δ=${(a - b).toFixed(2)})`);
            }
          };

          check("sheet/taper1 left", topSheet.left, t1.topLeft);
          check("sheet/taper1 right", topSheet.right, t1.topRight);
          check("taper1/core left", t1.bottomLeft, coreTop.left);
          check("taper1/core right", t1.bottomRight, coreTop.right);
          check("core/taper2 left", coreBot.left, t2.topLeft);
          check("core/taper2 right", coreBot.right, t2.topRight);
          check("taper2/sheet left", t2.bottomLeft, botSheet.left);
          check("taper2/sheet right", t2.bottomRight, botSheet.right);
          return errs;
        }, width);

        errors.push(...result);
      }

      expect(errors).toEqual([]);
    } finally {
      await gateway.stop();
    }
  });

  test("failure in step 2 keeps step 1, omits step 3, and renders HTML as plain text", async ({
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
          usage: { input_tokens: 1261, cache_read_input_tokens: 0, cache_creation_input_tokens: 0, output_tokens: 44 },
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
      ).toBeAttached({ timeout: 10_000 });
      await expect(page.getByRole("heading", { level: 2, name: "Not run" })).toHaveCount(0);
      await expect(page.locator("li.flow-step")).toHaveCount(2);
      await expect(page.getByRole("alert").first()).toContainText("The run ended here.");
      await expect(page.locator("ol.flow-steps img")).toHaveCount(0);
      await expect(page.locator("ol.flow-steps script")).toHaveCount(0);
      expect(await page.evaluate(() => (window as unknown as Record<string, unknown>).__zt)).toBeUndefined();
      await expect(page.locator("ol.flow-steps")).toContainText('<img src=x onerror="window.__zt=1">');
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
        page.getByRole("heading", { level: 2, name: "Claude Haiku is shortening it" }),
      ).toBeVisible();
      await expect.poll(() => readFakeFile(gateway, "claude", "turn.pid")).toBeTruthy();
      const claudePid = Number(readFakeFile(gateway, "claude", "turn.pid")!.trim());

      await page.getByRole("button", { name: "Stop" }).click();
      await expect(
        page.getByRole("heading", { level: 2, name: "Claude Haiku stopped" }),
      ).toBeVisible();
      await expect.poll(() => isPidAlive(claudePid), { timeout: 5_000 }).toBe(false);

      // Now pick Codex for both cheap & smart, run, and stop to verify turn/interrupt.
      await page.getByLabel("Cheap model").selectOption("codex:gpt-6-luna");
      await page.getByLabel("Smart model").selectOption("codex:gpt-6.3-astra");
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
