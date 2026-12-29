import { mkdirSync } from "node:fs";
import { join } from "node:path";

import { expect, test, type Page } from "@playwright/test";

import { startGateway, type Gateway } from "./gateway";

let gateway: Gateway;
test.beforeAll(async () => {
  gateway = await startGateway((c) => c, {
    ZIPTHINK_CLAUDE_BIN: "/nonexistent/zipthink-test-claude",
    ZIPTHINK_CODEX_BIN: "/nonexistent/zipthink-test-codex",
  });
});
test.afterAll(async () => {
  await gateway?.stop();
});

async function picture(page: Page, name: string) {
  const directory = process.env.ZIPTHINK_SCREENSHOTS;
  if (!directory) return;
  mkdirSync(directory, { recursive: true });
  await page.screenshot({ path: join(directory, `${name}.png`), fullPage: true });
}

/** The link `serve` printed after a new sign-in code, read from its output as a person would. */
async function printed() {
  const code = await gateway.code();
  const pattern = new RegExp(`open: (http://127\\.0\\.0\\.1:\\d+/#code=${code})`);
  await expect.poll(() => pattern.exec(gateway.output())?.[1]).toBeTruthy();
  return pattern.exec(gateway.output())![1]!;
}

const signOutButton = (page: Page) => page.getByRole("button", { name: "Sign out" });

test("the printed link opens the home page signed in, once, with no external requests or CSP errors", async ({
  page,
  browser,
}) => {
  const external: string[] = [];
  const consoleErrors: string[] = [];
  const session401s: string[] = [];
  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as unknown as { __cspViolations: string[] }).__cspViolations = violations;
    document.addEventListener("securitypolicyviolation", (event) => {
      violations.push(`${event.violatedDirective}: ${event.blockedURI}`);
    });
  });
  page.on("request", (req) => {
    const url = req.url();
    if (url.startsWith("http://") || url.startsWith("https://")) {
      if (new URL(url).origin !== gateway.origin) external.push(url);
    }
  });
  page.on("response", (res) => {
    if (res.status() === 401 && new URL(res.url()).pathname.endsWith("/session")) {
      session401s.push(res.url());
    }
  });
  page.on("console", (msg) => {
    if (msg.type() !== "error") return;
    const text = msg.text();
    const isExpectedSession401 =
      text === "Failed to load resource: the server responded with a status of 401 (Unauthorized)" &&
      msg.location().url.endsWith("/session");
    if (!isExpectedSession401) {
      consoleErrors.push(`${text} (${msg.location().url})`);
    }
  });

  const link = await printed();
  const code = link.split("#code=")[1]!;
  await page.goto("about:blank");
  await page.goto(link);

  await expect(
    page.getByRole("heading", { level: 1, name: "Connect a model to start" }),
  ).toBeVisible();
  await expect(page).toHaveURL(`${gateway.origin}/`);
  expect(page.url()).not.toContain(code);
  await expect(page.getByRole("link", { name: "Advanced" })).toBeVisible();
  await expect(page.getByText("Nothing is saved")).toBeVisible();
  await expect(signOutButton(page)).toHaveCount(0);

  // Confirm Figtree font loaded from the same origin and license is served.
  const fontLoaded = await page.evaluate(async () => {
    await document.fonts.ready;
    return Array.from(document.fonts).some(
      (f) => f.family.replace(/["']/g, "") === "Figtree" && f.status === "loaded",
    );
  });
  expect(fontLoaded).toBe(true);
  const licenseResp = await page.request.get(`${gateway.origin}/figtree-LICENSE.txt`);
  expect(licenseResp.status()).toBe(200);
  expect(await licenseResp.text()).toContain("SIL OPEN FONT LICENSE");

  const cspViolations = await page.evaluate(
    () => (window as unknown as { __cspViolations?: string[] }).__cspViolations ?? [],
  );
  expect(cspViolations).toEqual([]);
  expect(external).toEqual([]);
  expect(consoleErrors).toEqual([]);
  // At most the single expected signed-out session probe before code sign-in.
  expect(session401s.length).toBeLessThanOrEqual(1);

  // Script-focused heading has no focus ring on load.
  const headingOutline = await page
    .getByRole("heading", { level: 1, name: "Connect a model to start" })
    .evaluate((el) => getComputedStyle(el).outlineStyle);
  expect(headingOutline).toBe("none");

  // Back leaves the app; it never returns to the code.
  await page.goBack();
  expect(page.url()).not.toContain(code);
  await page.goForward();
  expect(page.url()).not.toContain(code);
  await page.reload();
  await expect(
    page.getByRole("heading", { level: 1, name: "Connect a model to start" }),
  ).toBeVisible();
  await expect(page.getByText("Nothing is saved")).toBeVisible();

  // The same link, a second time, in another browser.
  const other = await browser.newContext();
  try {
    const second = await other.newPage();
    await second.goto(link);
    await expect(second.getByRole("alert")).toContainText("That code was not accepted");
    await expect(second.getByLabel("Sign-in code")).toBeVisible();
    expect(second.url()).not.toContain("#code=");
    expect(second.url()).not.toContain(code);
    await second.setViewportSize({ width: 1280, height: 820 });
    await picture(second, "login");
    await second.emulateMedia({ colorScheme: "dark" });
    await picture(second, "login-dark");
  } finally {
    await other.close();
  }
});

test("opening a new link in an open signed-out tab signs in and cleans the address", async ({
  page,
  context,
}) => {
  await context.clearCookies();
  await page.goto(`${gateway.origin}/`);
  await expect(page.getByLabel("Sign-in code")).toBeVisible();

  const link = await printed();
  const code = link.split("#code=")[1]!;
  // Same tab, fragment-only navigation triggers `hashchange` without reload.
  await page.goto(link);

  await expect(
    page.getByRole("heading", { level: 1, name: "Connect a model to start" }),
  ).toBeVisible();
  await expect(page).toHaveURL(`${gateway.origin}/`);
  expect(page.url()).not.toContain(code);
  expect(page.url()).not.toContain("#code=");
  await expect(page.getByText("Nothing is saved")).toBeVisible();
});

test("advanced lists the old pages, which keep their navigation, and signs out", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1280, height: 820 });
  await page.goto(await printed());
  await expect(page.getByText("Nothing is saved")).toBeVisible();
  await page.getByRole("link", { name: "Advanced" }).click();
  await expect(page).toHaveURL(`${gateway.origin}/advanced`);
  await expect(page.getByRole("heading", { level: 1, name: "Advanced" })).toBeVisible();
  await picture(page, "advanced");
  await page.emulateMedia({ colorScheme: "dark" });
  await picture(page, "advanced-dark");
  await page.emulateMedia({ colorScheme: "light" });
  for (const href of [
    "/setup",
    "/playground",
    "/sessions",
    "/experiments",
    "/review",
    "/policies",
    "/operations",
    "/settings",
  ]) {
    await expect(page.locator(`a[href="${href}"]`)).toBeVisible();
  }

  await page.locator('a[href="/setup"]').click();
  await expect(page.getByRole("heading", { level: 1, name: "Set up a connection" })).toBeVisible();
  await expect(page.getByRole("navigation", { name: "Main" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Back to ZipThink" })).toBeVisible();
  // Old addresses still open directly while signed in.
  await page.goto(`${gateway.origin}/advanced`);
  await signOutButton(page).click();
  await expect(page.getByLabel("Sign-in code")).toBeVisible();
});

for (const [name, path, ready] of [
  ["sign-in", "/", "Sign-in code"],
  ["home", "/", "Advanced"],
  ["advanced", "/advanced", "Back to ZipThink"],
] as const) {
  test(`keyboard focus is visible and 360 px / 200% zoom do not scroll sideways: ${name}`, async ({
    page,
    context,
  }) => {
    await page.setViewportSize({ width: 360, height: 740 });
    if (name !== "sign-in") {
      await page.goto(await printed());
      await expect(
        page.getByRole("heading", { level: 1, name: "Connect a model to start" }),
      ).toBeVisible();
    } else {
      await context.clearCookies();
    }
    if (name !== "home") {
      await page.goto(`${gateway.origin}${path}`);
    }
    const target =
      name === "sign-in" ? page.getByLabel(ready) : page.getByRole("link", { name: ready });
    await expect(target).toBeVisible();

    // Script-focused heading has no focus ring on load.
    const headingOutline = await page
      .getByRole("heading", { level: 1 })
      .evaluate((el) => getComputedStyle(el).outlineStyle);
    expect(headingOutline).toBe("none");

    // Every focusable control, in turn, shows an outline.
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

    // Simulate 200% zoom on a 1280px desktop viewport (640px CSS width).
    await page.setViewportSize({ width: 640, height: 400 });
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth),
    ).toBeLessThanOrEqual(0);
  });
}
