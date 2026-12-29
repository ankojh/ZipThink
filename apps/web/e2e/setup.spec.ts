import { expect, test, type Locator, type Page } from "@playwright/test";

import { PLANTED_KEY, PROJECT_KEY, startGateway, type Gateway } from "./gateway";

let gateway: Gateway;
test.beforeAll(async () => {
  gateway = await startGateway();
});
test.afterAll(async () => {
  await gateway?.stop();
});

/** Moves focus with Tab alone, and checks that it can be seen. */
async function tabTo(page: Page, target: Locator) {
  await expect(target).toBeVisible();
  for (let presses = 0; presses < 40; presses += 1) {
    await page.keyboard.press("Tab");
    if (await target.evaluate((element) => element === document.activeElement)) {
      await expect(target).not.toHaveCSS("outline-style", "none");
      return;
    }
  }
  throw new Error("not reachable with Tab");
}

async function expectNoSidewaysScroll(page: Page) {
  const overflow = () =>
    page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  expect(await overflow()).toBeLessThanOrEqual(0);
}

for (const [name, viewport] of [
  ["360 px", { width: 360, height: 740 }],
  ["desktop", { width: 1280, height: 800 }],
] as const) {
  test(`test_h01_3: keyboard sign-in and mock setup at ${name}`, async ({ page, context }) => {
    await page.setViewportSize(viewport);
    const { origin } = gateway;
    const requested: string[] = [];
    const bodies: Promise<string>[] = [];
    let logged = "";
    page.on("request", (request) => requested.push(`${request.method()} ${request.url()}`));
    // A body dropped by a reload never settles, so each read has a deadline.
    page.on("response", (response) => {
      const late = new Promise<string>((done) => setTimeout(done, 3_000, ""));
      bodies.push(Promise.race([response.text().catch(() => ""), late]));
    });
    page.on("console", (message) => (logged += `${message.text()}\n`));
    page.on("pageerror", (error) => (logged += `${error.message}\n`));

    // Signing in at a section root lands on home, then we open the section.
    await page.goto(`${origin}/sessions`);
    const input = page.getByLabel("Sign-in code");
    await tabTo(page, input);
    const code = await gateway.code();
    await page.keyboard.type(code);
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(`${origin}/`);
    await page.goto(`${origin}/sessions`);
    const sessions = page.getByRole("heading", { level: 1, name: "Sessions" });
    await expect(sessions).toBeFocused();
    await page.reload();
    await expect(sessions).toBeVisible();

    await tabTo(page, page.getByRole("link", { name: "Setup" }));
    await page.keyboard.press("Enter");
    const setup = page.getByRole("heading", { level: 1, name: "Set up a connection" });
    await expect(setup).toBeFocused();
    const mock = page.getByRole("radio", { name: "mock" });
    await tabTo(page, mock);
    await page.keyboard.press("Space");
    await expect(mock).toBeChecked();

    // No live key: the choice is off with its reason, the mock still works.
    await expect(page.getByRole("radio", { name: "codex" })).toBeDisabled();
    await expect(page.getByText(/export OPENAI_API_KEY/)).toBeVisible();
    await expect(page.getByRole("radio", { name: "planted" })).toBeDisabled();
    await expect(page.getByText(`curl ${origin}/v1/responses`)).toBeVisible();
    await expectNoSidewaysScroll(page);

    await page.reload();
    await expect(setup).toBeVisible();

    const kept = await page.evaluate(async () => ({
      local: localStorage.length,
      session: sessionStorage.length,
      databases: (await indexedDB.databases()).length,
      cookies: document.cookie,
      url: location.href,
    }));
    expect(kept).toEqual({
      local: 0,
      session: 0,
      databases: 0,
      cookies: "",
      url: `${origin}/setup`,
    });
    const html = await page.content();

    await tabTo(page, page.getByRole("button", { name: "Sign out" }));
    await page.keyboard.press("Enter");
    await expect(input).toBeVisible();
    expect(await context.cookies()).toEqual([]);
    await page.goBack();
    await expect(input).toBeVisible();
    await expect(page.getByText("mock-project")).toHaveCount(0);
    await expectNoSidewaysScroll(page);

    // Only this origin, and no model route.
    for (const request of requested) {
      const url = request.split(" ")[1]!;
      if (url.startsWith("data:")) continue;
      expect(new URL(url).origin, request).toBe(origin);
      expect(new URL(url).pathname, request).not.toMatch(/^\/v1\//);
      expect(url).not.toContain(code);
    }
    const read = await Promise.all(bodies);
    expect(read.join("\n")).toContain("OPENAI_API_KEY");
    const seen = [html, logged, ...read, gateway.output()].join("\n");
    expect(seen).not.toContain(PLANTED_KEY);
    expect(seen).not.toContain(PROJECT_KEY);
    expect(seen).not.toContain("sk-proj");
    expect(gateway.output()).not.toContain("/v1/responses");
    // A refused read before sign-in is the only thing the console may report.
    expect(logged.split("\n").filter((line) => line && !line.includes("401"))).toEqual([]);
  });
}
