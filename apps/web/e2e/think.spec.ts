import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

import { expect, test, type BrowserContext, type Page } from "@playwright/test";

import { startGateway, type Gateway } from "./gateway";

const ROOT = resolve(import.meta.dirname, "../../..");
const FAKE_CLAUDE = join(ROOT, "target/debug/examples/fake_claude");
const FAKE_CODEX = join(ROOT, "target/debug/examples/fake_codex");

async function waitForFiniteAnimations(page: Page) {
  await page.evaluate(async () => {
    const waitOnce = async () => {
      const anims = document.getAnimations().filter((a) => {
        const timing = a.effect?.getComputedTiming();
        return timing && Number.isFinite(timing.endTime) && a.playState !== "finished";
      });
      if (anims.length === 0) return false;
      await Promise.all(anims.map((a) => a.finished.catch(() => undefined)));
      return true;
    };
    while (await waitOnce()) {
      // Drain any follow-up animations started on settle.
    }
    await new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())));
  });
}

/** Saves a picture of the page into `ZIPTHINK_SCREENSHOTS`, if that is set. */
/** How many stream lines move while a step is live. */
async function movingStreams(page: Page) {
  return page.evaluate(() => {
    const taper = document.querySelector(".taper")!;
    taper.classList.add("live");
    const lines = [...taper.querySelectorAll(".streams path")];
    const moving = lines.filter((line) => line.getAnimations().length > 0).length;
    taper.classList.remove("live");
    return moving;
  });
}

async function picture(page: Page, name: string) {
  const directory = process.env.ZIPTHINK_SCREENSHOTS;
  if (!directory) return;
  if (!name.startsWith("anim-")) {
    await waitForFiniteAnimations(page);
  }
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

async function checkOutlineAlignment(page: Page, widths: number[]) {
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

  return errors;
}

const SAMPLE_PROMPT =
  'Our test job fails with "TypeError: Failed to parse URL from undefined/v1/users". The log shows config/test.ts:17:9 reading API_BASE_URL. It passed yesterday and we only merged a CI cleanup. What is wrong, and what should I check first?';

test.describe("One-flow prompt and live steps UI with fake CLIs", () => {
  test.beforeAll(() => {
    requireFakeBinaries();
  });

  test("ready, shortening, thinking, writing, done, sent dialog, phone, tablet, and dark mode screenshots", async ({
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

        // 7. Tablet (768px), phone (390px), and 360px done screenshots & overflow checks.
        await page.setViewportSize({ width: 768, height: 1024 });
        expect(
          await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth),
        ).toBeLessThanOrEqual(0);
        await picture(page, "tablet-done");

        await page.setViewportSize({ width: 390, height: 844 });
        expect(
          await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth),
        ).toBeLessThanOrEqual(0);
        await picture(page, "phone-done");

        await page.setViewportSize({ width: 360, height: 740 });
        expect(
          await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth),
        ).toBeLessThanOrEqual(0);
        const pickerInfo = await page.evaluate(() => {
          const selects = Array.from(document.querySelectorAll<HTMLSelectElement>("select.chip"));
          return selects.map((s) => {
            const cs = getComputedStyle(s);
            const canvas = document.createElement("canvas");
            const ctx = canvas.getContext("2d")!;
            ctx.font = `${cs.fontWeight} ${cs.fontSize} ${cs.fontFamily}`;
            const label = s.selectedOptions[0]?.textContent ?? "";
            const textW = ctx.measureText(label).width;
            const availW =
              s.getBoundingClientRect().width -
              parseFloat(cs.paddingLeft) -
              parseFloat(cs.paddingRight);
            return {
              label,
              paddingRight: parseFloat(cs.paddingRight),
              overflow: cs.overflow,
              textOverflow: cs.textOverflow,
              textW: Math.round(textW),
              availW: Math.round(availW),
            };
          });
        });
        console.log("[picker-360]", JSON.stringify(pickerInfo));
        for (const info of pickerInfo) {
          expect(info.paddingRight).toBeGreaterThanOrEqual(26);
          expect(info.textOverflow).toBe("ellipsis");
          expect(["hidden", "clip"]).toContain(info.overflow);
          expect(info.availW).toBeGreaterThanOrEqual(info.textW);
        }
        await picture(page, "done-360");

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

  test("opening animation frames after Run and step 3, and single step pour at 25/50/75%", async ({
    browser,
  }) => {
    const gateway = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      writeFakeConfig(gateway, "claude", {
        logged_in: true,
        email: "claire@example.test",
        turns: [
          {
            deltas: ["Shortened prompt text appearing while the flow pours open."],
            delay_ms: 650,
            model: "claude-haiku-5.5",
          },
          {
            deltas: [
              "Final answer pouring out seamlessly with full width and crisp text at every frame.",
            ],
            delay_ms: 650,
            model: "claude-haiku-5.5",
          },
        ],
      });
      writeFakeConfig(gateway, "codex", {
        logged_in: true,
        email: "cody@example.test",
        turn: {
          deltas: ["Brief thought."],
          delay_ms: 650,
          model: "gpt-6.3-astra",
        },
      });

      const ctx = await browser.newContext({
        viewport: { width: 1280, height: 820 },
        colorScheme: "light",
        reducedMotion: "no-preference",
      });
      try {
        const page = await ctx.newPage();
        await signIn(gateway, page);
        await page.getByLabel("Your prompt").fill(SAMPLE_PROMPT);
        await page.getByRole("button", { name: "Run" }).click();
        await expect(page.locator("li.flow-step").first()).toBeAttached({ timeout: 5_000 });

        const targets = [0, 100, 200, 300, 450];
        const t0 = Date.now();
        for (const offset of targets) {
          const remaining = offset - (Date.now() - t0);
          if (remaining > 0) await page.waitForTimeout(remaining);
          await picture(page, `anim-${offset}ms`);
        }

        // Wait for step 3 to mount and capture its opening animation frames.
        await expect(page.locator("li.flow-step")).toHaveCount(3, { timeout: 10_000 });
        const t3 = Date.now();
        for (const offset of targets) {
          const remaining = offset - (Date.now() - t3);
          if (remaining > 0) await page.waitForTimeout(remaining);
          await picture(page, `anim-step3-${offset}ms`);
        }

        // Verify single step pour: pause step 1 and step 3 animations at 25%, 50%, 75%
        // and confirm NO descendant inside the step has its own transform, opacity, or clip-path
        // except .did (pill), .orb, and .caret.
        await waitForFiniteAnimations(page);
        const stepCheck = await page.evaluate(() => {
          const steps = Array.from(document.querySelectorAll<HTMLElement>("li.flow-step"));
          const violations: string[] = [];
          for (const [idx, step] of steps.entries()) {
            const anims = step.getAnimations();
            if (anims.length !== 1) {
              // Animation already finished; re-verify by checking computed styles on a fresh clone animation.
              step.style.animation = "none";
              void step.offsetWidth;
              step.style.animation = "";
            }
            const stepAnims = step.getAnimations();
            if (stepAnims.length === 0) {
              violations.push(`step ${idx}: no animation on li.flow-step`);
              continue;
            }
            const anim = stepAnims[0]!;
            anim.pause();
            const duration = Number(anim.effect?.getComputedTiming().duration ?? 420);
            for (const frac of [0.25, 0.5, 0.75]) {
              anim.currentTime = duration * frac;
              const children = Array.from(step.querySelectorAll<HTMLElement>("*"));
              for (const el of children) {
                if (el.closest(".did") || el.classList.contains("orb") || el.classList.contains("caret")) {
                  continue;
                }
                const cs = getComputedStyle(el);
                if (cs.transform !== "none") {
                  violations.push(`step ${idx} @${frac}: ${el.tagName}.${el.className} transform=${cs.transform}`);
                }
                if (Number(cs.opacity) !== 1) {
                  violations.push(`step ${idx} @${frac}: ${el.tagName}.${el.className} opacity=${cs.opacity}`);
                }
                if (cs.clipPath !== "none") {
                  violations.push(`step ${idx} @${frac}: ${el.tagName}.${el.className} clipPath=${cs.clipPath}`);
                }
              }
            }
            anim.play();
          }
          return violations;
        });
        expect(stepCheck).toEqual([]);
      } finally {
        await ctx.close();
      }
    } finally {
      await gateway.stop();
    }
  });

  test("flow outline matches taper path endpoints after animations and with reduced motion", async ({
    browser,
  }) => {
    const widths = [320, 360, 390, 480, 599, 600, 601, 700, 768, 800, 1280, 1920];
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
          { result_text: "Short prompt.", model: "claude-haiku-5.5" },
          { result_text: "Full answer.", model: "claude-haiku-5.5" },
        ],
      });
      writeFakeConfig(gateway, "codex", {
        logged_in: true,
        email: "cody@example.test",
        turn: { result_text: "Brief answer.", model: "gpt-6.3-astra" },
      });

      // 1. Default motion: wait for all animations to finish, then check outline.
      const normalCtx = await browser.newContext({
        viewport: { width: 1280, height: 900 },
        reducedMotion: "no-preference",
      });
      try {
        const page = await normalCtx.newPage();
        await signIn(gateway, page);
        await page.getByLabel("Your prompt").fill(SAMPLE_PROMPT);
        await page.getByRole("button", { name: "Run" }).click();
        await expect(page.getByRole("button", { name: "Ask something else" })).toBeVisible({
          timeout: 10_000,
        });
        await page.evaluate(() =>
          Promise.all(
            document
              .getAnimations()
              .filter((a) => {
                const timing = a.effect?.getComputedTiming();
                return timing && Number.isFinite(timing.endTime);
              })
              .map((a) => a.finished.catch(() => undefined)),
          ),
        );
        expect(await movingStreams(page)).toBeGreaterThan(0);
        expect(await checkOutlineAlignment(page, widths)).toEqual([]);
      } finally {
        await normalCtx.close();
      }

      // 2. Reduced motion: no entrance/orb animations and outline matches at once.
      const reducedCtx = await browser.newContext({
        viewport: { width: 1280, height: 900 },
        reducedMotion: "reduce",
      });
      try {
        const page = await reducedCtx.newPage();
        await signIn(gateway, page);
        await page.getByLabel("Your prompt").fill(SAMPLE_PROMPT);
        await page.getByRole("button", { name: "Run" }).click();
        await expect(page.getByRole("button", { name: "Ask something else" })).toBeVisible({
          timeout: 10_000,
        });
        const activeAnims = await page.evaluate(() => {
          const selectors = [".taper > svg", ".core", ".sheet.open-above", ".did", ".orb.live", ".flow"];
          return selectors.flatMap((sel) =>
            Array.from(document.querySelectorAll(sel)).flatMap((el) =>
              el.getAnimations().map((a) => `${sel}:${a.playState}`),
            ),
          );
        });
        expect(activeAnims).toEqual([]);
        expect(await movingStreams(page)).toBe(0);
        expect(await checkOutlineAlignment(page, widths)).toEqual([]);
      } finally {
        await reducedCtx.close();
      }
    } finally {
      await gateway.stop();
    }
  });

  test("kept_original pill is concise, omits tokens, and stays <=520px on desktop", async ({
    page,
  }) => {
    const gateway = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      const shortPrompt = "What is 2 + 2?";
      writeFakeConfig(gateway, "claude", {
        logged_in: true,
        email: "claire@example.test",
        turns: [
          {
            result_text: shortPrompt,
            model: "claude-haiku-5.5",
            usage: { input_tokens: 1200, cache_read_input_tokens: 0, cache_creation_input_tokens: 0, output_tokens: 8 },
          },
          { result_text: "Four.", model: "claude-haiku-5.5" },
        ],
      });
      writeFakeConfig(gateway, "codex", {
        logged_in: true,
        email: "cody@example.test",
        turn: { result_text: "4", model: "gpt-6.3-astra" },
      });

      await page.setViewportSize({ width: 1280, height: 820 });
      await signIn(gateway, page);
      await page.getByLabel("Your prompt").fill(shortPrompt);
      await page.getByRole("button", { name: "Run" }).click();
      await expect(
        page.getByRole("heading", { level: 2, name: "Claude Haiku kept it as it is" }),
      ).toBeVisible({ timeout: 10_000 });

      const firstPill = page.locator(".taper .did").first();
      await expect(firstPill).toContainText(/already short · \d+\.\d+ s/);
      await expect(firstPill).not.toContainText("tokens");
      const box = (await firstPill.boundingBox())!;
      expect(box.width).toBeLessThanOrEqual(520);
      await picture(page, "kept-original");
    } finally {
      await gateway.stop();
    }
  });

  test("core text meets 4.5:1 contrast in light and dark mode (including Show all and trouble)", async ({
    browser,
  }) => {
    const longShortened = Array.from(
      { length: 22 },
      (_, i) => `Shortened line ${i + 1}: checking Show all contrast inside the core.`,
    ).join("\n");
    const gateway = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      writeFakeConfig(gateway, "claude", {
        logged_in: true,
        email: "claire@example.test",
        turn: { result_text: longShortened, model: "claude-haiku-5.5" },
      });
      writeFakeConfig(gateway, "codex", {
        logged_in: true,
        email: "cody@example.test",
        turn: {
          fail_message: "Your ChatGPT plan has reached its usage limit.",
          fail_code: "usage_limit_exceeded",
        },
      });

      const ctx = await browser.newContext({ viewport: { width: 1280, height: 820 } });
      try {
        const page = await ctx.newPage();
        await signIn(gateway, page);
        await page.getByLabel("Your prompt").fill(SAMPLE_PROMPT);
        await page.getByRole("button", { name: "Run" }).click();
        await expect(page.locator(".core-bottom .trouble")).toBeVisible({ timeout: 10_000 });
        await expect(page.locator(".core-top .core-fold-toggle")).toBeVisible();

        for (const scheme of ["light", "dark"] as const) {
          await page.emulateMedia({ colorScheme: scheme });
          await page.waitForTimeout(50);
          const failures = await page.evaluate(() => {
            function blend(
              fg: [number, number, number, number],
              bg: [number, number, number, number],
            ): [number, number, number, number] {
              const a = fg[3];
              return [
                fg[0] * a + bg[0] * (1 - a),
                fg[1] * a + bg[1] * (1 - a),
                fg[2] * a + bg[2] * (1 - a),
                1,
              ];
            }
            function luminance([r, g, b]: [number, number, number, number]): number {
              const lin = [r, g, b].map((c) => {
                const s = c / 255;
                return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
              });
              return 0.2126 * lin[0]! + 0.7152 * lin[1]! + 0.0722 * lin[2]!;
            }
            function contrast(
              c1: [number, number, number, number],
              c2: [number, number, number, number],
            ): number {
              const l1 = luminance(c1);
              const l2 = luminance(c2);
              return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
            }
            function resolveToRgb(colorStr: string): [number, number, number, number] {
              // Force browser to resolve color() / oklch() / color-mix() into rgb/rgba via canvas.
              const c = document.createElement("canvas");
              c.width = 1;
              c.height = 1;
              const cx = c.getContext("2d")!;
              cx.clearRect(0, 0, 1, 1);
              cx.fillStyle = colorStr;
              cx.fillRect(0, 0, 1, 1);
              const data = cx.getImageData(0, 0, 1, 1).data;
              return [data[0]!, data[1]!, data[2]!, data[3]! / 255];
            }
            function effectiveBgResolved(el: Element): [number, number, number, number] {
              const stack: [number, number, number, number][] = [];
              let cur: Element | null = el;
              while (cur) {
                const bg = getComputedStyle(cur).backgroundColor;
                if (bg && bg !== "transparent" && bg !== "rgba(0, 0, 0, 0)") {
                  const parsed = resolveToRgb(bg);
                  if (parsed[3] > 0) {
                    stack.push(parsed);
                    if (parsed[3] >= 0.999) break;
                  }
                }
                cur = cur.parentElement;
              }
              let acc: [number, number, number, number] = [255, 255, 255, 1];
              for (let i = stack.length - 1; i >= 0; i--) {
                acc = blend(stack[i]!, acc);
              }
              return acc;
            }
            const bad: string[] = [];
            const els = Array.from(
              document.querySelectorAll(".core p, .core h2, .core b, .core span, .core button"),
            );
            for (const el of els) {
              const cs = getComputedStyle(el);
              if (cs.display === "none" || cs.visibility === "hidden") continue;
              if (el.classList.contains("sr-only")) continue;
              const r = el.getBoundingClientRect();
              if (r.width === 0 || r.height === 0) continue;
              const hasText = Array.from(el.childNodes).some(
                (n) => n.nodeType === Node.TEXT_NODE && (n.textContent ?? "").trim().length > 0,
              );
              if (!hasText) continue;
              const bg = effectiveBgResolved(el);
              const fg = blend(resolveToRgb(cs.color), bg);
              const ratio = contrast(fg, bg);
              if (ratio < 4.5) {
                bad.push(
                  `${el.tagName}.${el.className} ("${el.textContent?.trim().slice(0, 30)}"): ${ratio.toFixed(2)}:1 fg=${cs.color} bg=rgba(${bg.map((v) => v.toFixed(0)).join(",")})`,
                );
              }
            }
            return bad;
          });
          expect(failures, `contrast failures in ${scheme} mode`).toEqual([]);
        }
      } finally {
        await ctx.close();
      }
    } finally {
      await gateway.stop();
    }
  });

  test("long text folding, 50k prompt, 20k answer, and awkward text at 360px", async ({ page }) => {
    const longPrompt = Array.from(
      { length: 16 },
      (_, i) => `Prompt line ${i + 1}: checking whether long prompts fold cleanly after Run starts.`,
    ).join("\n");
    const longShortened = Array.from(
      { length: 22 },
      (_, i) => `Shortened line ${i + 1}: enough text to exceed fourteen rendered lines in the core.`,
    ).join("\n");
    const longAnswer = Array.from(
      { length: 22 },
      (_, i) => `Answer line ${i + 1}: final answers must never fold behind a Show all button.`,
    ).join("\n");
    const prompt50k = "A".repeat(49_990) + " end-50k";
    const answer20k = "Long answer sentence for smoothness check. ".repeat(488).slice(0, 20_000);
    const awkwardWord = "x".repeat(2_000);
    const awkwardText = [
      "مرحبا بالعالم — هذه فقرة من اليمين إلى اليسار للتحقق من الاتجاه داخل الشكل.",
      "    function checkIndent(value) {",
      "        return value.trim().length > 0;",
      "    }",
      awkwardWord,
    ].join("\n\n");

    const gateway = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      writeFakeConfig(gateway, "claude", {
        logged_in: true,
        email: "claire@example.test",
        turns: [
          // Run 1: long text folding (16-line prompt, 22-line shortened, 22-line answer).
          {
            deltas: [longShortened.slice(0, 300), longShortened.slice(300)],
            delay_ms: 150,
            model: "claude-haiku-5.5",
          },
          { result_text: longAnswer, model: "claude-haiku-5.5" },
          // Run 2: 50k prompt -> 20k answer.
          { result_text: "Short summary of 50k prompt.", model: "claude-haiku-5.5" },
          {
            deltas: [answer20k.slice(0, 10_000), answer20k.slice(10_000)],
            delay_ms: 50,
            model: "claude-haiku-5.5",
          },
          // Run 3: awkward text at 360px.
          { result_text: awkwardText, model: "claude-haiku-5.5" },
          { result_text: awkwardText, model: "claude-haiku-5.5" },
        ],
      });
      writeFakeConfig(gateway, "codex", {
        logged_in: true,
        email: "cody@example.test",
        turns: [
          { result_text: "Brief answer for folding test.", model: "gpt-6.3-astra" },
          { result_text: "Brief answer for 20k test.", model: "gpt-6.3-astra" },
          { result_text: awkwardText, model: "gpt-6.3-astra" },
        ],
      });

      await page.setViewportSize({ width: 1280, height: 820 });
      await signIn(gateway, page);

      // Run 1: long text folding & unfolding.
      await page.getByLabel("Your prompt").fill(longPrompt);
      await expect(page.getByRole("button", { name: "Show all" })).toHaveCount(0);
      await page.getByRole("button", { name: "Run" }).click();

      // While step 1 is still streaming, step 1 must NOT be folded.
      await expect(page.locator("p.in.live-text")).toBeVisible({ timeout: 5_000 });
      await expect(page.locator(".core .fold-toggle")).toHaveCount(0);

      // After run completes: prompt and step 1 are folded; final answer is NEVER folded.
      await expect(page.getByRole("button", { name: "Ask something else" })).toBeVisible({
        timeout: 10_000,
      });
      const promptToggle = page.locator("form.sheet .fold-toggle");
      const step0Toggle = page.locator(".core-top .fold-toggle");
      await expect(promptToggle).toHaveText("Show all");
      await expect(step0Toggle).toHaveText("Show all");
      await expect(page.locator(".sheet.open-above .fold-toggle")).toHaveCount(0);

      const foldedScrollTop = await page
        .locator("#zt-prompt")
        .evaluate((el) => (el as HTMLTextAreaElement).scrollTop);
      expect(foldedScrollTop).toBe(0);
      const foldedPromptHeight = (await page.locator("#zt-prompt").boundingBox())!.height;
      await page.evaluate(() => window.scrollTo(0, 0));
      await picture(page, "long-prompt-folded");

      await promptToggle.click();
      await expect(promptToggle).toHaveText("Show less");
      const unfoldedPromptHeight = (await page.locator("#zt-prompt").boundingBox())!.height;
      expect(unfoldedPromptHeight).toBeGreaterThan(foldedPromptHeight + 80);
      await picture(page, "long-prompt-unfolded");

      await promptToggle.click();
      await expect(promptToggle).toHaveText("Show all");
      const foldedStep0Height = (await page.locator(".core-top p.in").boundingBox())!.height;
      await page.locator(".core-top").scrollIntoViewIfNeeded();
      await picture(page, "long-shortened-folded");

      await step0Toggle.click();
      await expect(step0Toggle).toHaveText("Show less");
      const unfoldedStep0Height = (await page.locator(".core-top p.in").boundingBox())!.height;
      expect(unfoldedStep0Height).toBeGreaterThan(foldedStep0Height + 80);

      // Focusing the folded prompt after the run finishes unfolds it for editing.
      await page.locator("#zt-prompt").focus();
      await expect(page.locator("form.sheet .fold-toggle")).toHaveText("Show less");

      // Run 2: 50,000-character prompt and 20,000-character answer.
      await page.getByRole("button", { name: "Ask something else" }).click();
      const fillStart = Date.now();
      await page.getByLabel("Your prompt").fill(prompt50k);
      const fillMs = Date.now() - fillStart;
      expect(await page.getByLabel("Your prompt").inputValue()).toHaveLength(prompt50k.length);
      const runStart = Date.now();
      await page.getByRole("button", { name: "Run" }).click();
      await expect(page.getByRole("button", { name: "Copy answer" })).toBeVisible({
        timeout: 15_000,
      });
      const runMs = Date.now() - runStart;
      await expect(page.locator("p.answer")).toContainText(answer20k.slice(-40));
      await expect(page.locator(".sheet.open-above .fold-toggle")).toHaveCount(0);
      expect(
        await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth),
      ).toBeLessThanOrEqual(0);
      console.log(`[perf] 50k prompt fill=${fillMs}ms, 20k answer run=${runMs}ms`);

      // Run 3: awkward text (2,000-char word, indented code, RTL) at 360px.
      await page.getByRole("button", { name: "Ask something else" }).click();
      await page.setViewportSize({ width: 360, height: 740 });
      await page.getByLabel("Your prompt").fill(awkwardText);
      await page.getByRole("button", { name: "Run" }).click();
      await expect(page.getByRole("button", { name: "Copy answer" })).toBeVisible({
        timeout: 10_000,
      });
      const overflowInfo = await page.evaluate(() => {
        const vw = window.innerWidth;
        const boxes = [".flow", ".core.core-top", ".core.core-bottom", ".sheet.open-above", "p.answer"];
        return {
          scrollOverflow: document.documentElement.scrollWidth - vw,
          rects: boxes.map((sel) => {
            const el = document.querySelector(sel);
            const r = el?.getBoundingClientRect();
            return { sel, right: r ? r.right : 0, vw };
          }),
        };
      });
      expect(overflowInfo.scrollOverflow).toBeLessThanOrEqual(0);
      for (const rect of overflowInfo.rects) {
        expect(rect.right, `${rect.sel} overflows ${rect.vw}px`).toBeLessThanOrEqual(rect.vw + 1);
      }
      await page.locator(".sheet.open-above").scrollIntoViewIfNeeded();
      await picture(page, "awkward-360");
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
      await expect(page.getByRole("button", { name: "Ask something else" })).toBeVisible();
      await expect(page.locator("ol.flow-steps img")).toHaveCount(0);
      await expect(page.locator("ol.flow-steps script")).toHaveCount(0);
      expect(await page.evaluate(() => (window as unknown as Record<string, unknown>).__zt)).toBeUndefined();
      await expect(page.locator("ol.flow-steps")).toContainText('<img src=x onerror="window.__zt=1">');
      await picture(page, "failed");
    } finally {
      await gateway.stop();
    }
  });

  test("failures in steps 1, 2, and 3 keep partial text and omit Copy on partial answer", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1280, height: 820 });

    // Step 1 failure (Codex as cheap crashes after partial delta).
    const gw1 = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      writeFakeConfig(gw1, "claude", { logged_in: true, email: "claire@example.test" });
      writeFakeConfig(gw1, "codex", {
        logged_in: true,
        email: "cody@example.test",
        turns: [
          {
            deltas: ["Partial shortened text that arrived before step 1 failed."],
            crash_on_turn: true,
            model: "gpt-6-luna",
          },
        ],
      });
      await signIn(gw1, page);
      await page.getByLabel("Cheap model").selectOption("codex:gpt-6-luna");
      await page.getByLabel("Smart model").selectOption("codex:gpt-6.3-astra");
      await page.getByLabel("Your prompt").fill(SAMPLE_PROMPT);
      await page.getByRole("button", { name: "Run" }).click();
      await expect(page.locator(".core-top .trouble")).toBeVisible({ timeout: 10_000 });
      await expect(page.locator(".core-top p.in")).toContainText("Partial shortened text");
      await expect(page.getByRole("button", { name: "Ask something else" })).toBeVisible();
      await picture(page, "failed-step1");
    } finally {
      await gw1.stop();
    }

    // Step 2 failure (Claude step 1 ok, Codex step 2 crashes after partial delta).
    const gw2 = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      writeFakeConfig(gw2, "claude", {
        logged_in: true,
        email: "claire@example.test",
        turn: { result_text: "Shortened prompt ok.", model: "claude-haiku-5.5" },
      });
      writeFakeConfig(gw2, "codex", {
        logged_in: true,
        email: "cody@example.test",
        turns: [
          {
            deltas: ["Partial brief answer that arrived before step 2 failed."],
            crash_on_turn: true,
            model: "gpt-6.3-astra",
          },
        ],
      });
      await signIn(gw2, page);
      await page.getByLabel("Cheap model").selectOption("claude:haiku");
      await page.getByLabel("Smart model").selectOption("codex:gpt-6.3-astra");
      await page.getByLabel("Your prompt").fill(SAMPLE_PROMPT);
      await page.getByRole("button", { name: "Run" }).click();
      await expect(page.locator(".core-bottom .trouble")).toBeVisible({ timeout: 10_000 });
      await expect(page.locator(".core-bottom p.back")).toContainText("Partial brief answer");
      await expect(page.getByRole("button", { name: "Ask something else" })).toBeVisible();
      await picture(page, "failed-step2");
    } finally {
      await gw2.stop();
    }

    // Step 3 failure (Codex cheap+smart: steps 1 & 2 ok, step 3 crashes after partial delta).
    const gw3 = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      writeFakeConfig(gw3, "claude", { logged_in: true, email: "claire@example.test" });
      writeFakeConfig(gw3, "codex", {
        logged_in: true,
        email: "cody@example.test",
        turns: [
          { result_text: "Shortened prompt ok.", model: "gpt-6-luna" },
          { result_text: "Brief answer ok.", model: "gpt-6.3-astra" },
          {
            deltas: ["Partial expanded answer that arrived before step 3 failed."],
            crash_on_turn: true,
            model: "gpt-6-luna",
          },
        ],
      });
      await signIn(gw3, page);
      await page.getByLabel("Cheap model").selectOption("codex:gpt-6-luna");
      await page.getByLabel("Smart model").selectOption("codex:gpt-6.3-astra");
      await page.getByLabel("Your prompt").fill(SAMPLE_PROMPT);
      await page.getByRole("button", { name: "Run" }).click();
      await expect(page.locator(".sheet.open-above .trouble")).toBeVisible({ timeout: 10_000 });
      await expect(page.locator("p.answer")).toContainText("Partial expanded answer");
      await expect(page.getByRole("button", { name: "Copy answer" })).toHaveCount(0);
      await expect(page.getByRole("button", { name: "Ask something else" })).toBeVisible();
      await picture(page, "failed-step3");
    } finally {
      await gw3.stop();
    }
  });

  test("Stop in steps 1, 2, and 3 keeps partial text, kills Claude / interrupts Codex", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1280, height: 820 });

    // Stop in step 1 (Claude).
    const gw1 = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      writeFakeConfig(gw1, "claude", {
        logged_in: true,
        email: "claire@example.test",
        pid_file: true,
        turns: [
          {
            deltas: ["Working on shortening... ", ...Array.from({ length: 80 }, () => "… ")],
            delay_ms: 250,
          },
        ],
      });
      writeFakeConfig(gw1, "codex", { logged_in: true, email: "cody@example.test" });

      await signIn(gw1, page);
      await page.getByLabel("Your prompt").fill("Stop test");
      await page.getByRole("button", { name: "Run" }).click();

      await expect(
        page.getByRole("heading", { level: 2, name: "Claude Haiku is shortening it" }),
      ).toBeVisible();
      await expect(page.locator("p.in")).toContainText("Working on shortening...");
      await expect.poll(() => readFakeFile(gw1, "claude", "turn.pid")).toBeTruthy();
      const claudePid = Number(readFakeFile(gw1, "claude", "turn.pid")!.trim());

      await page.getByRole("button", { name: "Stop" }).click();
      await expect(
        page.getByRole("heading", { level: 2, name: "Claude Haiku stopped" }),
      ).toBeVisible();
      await expect(page.getByRole("button", { name: "Ask something else" })).toBeVisible();
      await expect.poll(() => isPidAlive(claudePid), { timeout: 5_000 }).toBe(false);
      await picture(page, "stopped-step1");
    } finally {
      await gw1.stop();
    }

    // Stop in step 2 (Claude step 1 ok, Codex step 2 hangs until interrupt).
    const gw2 = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      writeFakeConfig(gw2, "claude", {
        logged_in: true,
        email: "claire@example.test",
        turn: { result_text: "Short prompt for step 2 stop.", model: "claude-haiku-5.5" },
      });
      writeFakeConfig(gw2, "codex", {
        logged_in: true,
        email: "cody@example.test",
        turn: { hang_until_interrupt: true },
      });

      await signIn(gw2, page);
      await page.getByLabel("Your prompt").fill("Stop test step 2");
      await page.getByRole("button", { name: "Run" }).click();
      await expect(page.locator(".core-bottom p.back")).toContainText("working...", {
        timeout: 10_000,
      });
      await page.getByRole("button", { name: "Stop" }).click();
      await expect(
        page.getByRole("heading", { level: 2, name: "GPT-6.3-Astra stopped" }),
      ).toBeVisible();
      await expect(page.getByRole("button", { name: "Ask something else" })).toBeVisible();
      await expect
        .poll(() => readFakeFile(gw2, "codex", "interrupted_turns.json"), { timeout: 5_000 })
        .toContain("turn_");
      await picture(page, "stopped-step2");
    } finally {
      await gw2.stop();
    }

    // Stop in step 3 (Claude step 1 ok, Codex step 2 ok, Claude step 3 hangs after partial delta).
    const gw3 = await startGateway((c) => c, {
      ZIPTHINK_CLAUDE_BIN: FAKE_CLAUDE,
      ZIPTHINK_CODEX_BIN: FAKE_CODEX,
    });
    try {
      writeFakeConfig(gw3, "claude", {
        logged_in: true,
        email: "claire@example.test",
        turns: [
          { result_text: "Short prompt for step 3 stop.", model: "claude-haiku-5.5" },
          {
            deltas: ["Partial expanded answer before stop... ", ...Array.from({ length: 80 }, () => "… ")],
            delay_ms: 250,
          },
        ],
      });
      writeFakeConfig(gw3, "codex", {
        logged_in: true,
        email: "cody@example.test",
        turn: { result_text: "Brief answer for step 3 stop.", model: "gpt-6.3-astra" },
      });

      await signIn(gw3, page);
      await page.getByLabel("Your prompt").fill("Stop test step 3");
      await page.getByRole("button", { name: "Run" }).click();
      await expect(page.locator("p.answer")).toContainText("Partial expanded answer before stop...", {
        timeout: 10_000,
      });
      await page.getByRole("button", { name: "Stop" }).click();
      await expect(
        page.getByRole("heading", { level: 2, name: "Claude Haiku stopped" }),
      ).toBeVisible();
      await expect(page.getByRole("button", { name: "Copy answer" })).toHaveCount(0);
      await expect(page.getByRole("button", { name: "Ask something else" })).toBeVisible();
      await picture(page, "stopped-step3");
    } finally {
      await gw3.stop();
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
