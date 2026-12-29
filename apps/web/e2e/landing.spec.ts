import { expect, test } from "@playwright/test";

import { startGateway, type Gateway } from "./gateway";

let gateway: Gateway;

test.beforeAll(async () => {
  gateway = await startGateway();
});

test.afterAll(async () => {
  await gateway?.stop();
});

test("signing in at a section root lands on home, reload keeps section", async ({ page }) => {
  // Start on a section root while signed out.
  await page.goto(`${gateway.origin}/playground`);
  await page.getByLabel("Sign-in code").fill(await gateway.code());
  await page.getByLabel("Sign-in code").press("Enter");

  // Local code sign-in replaces the section root with home.
  await expect(page).toHaveURL(`${gateway.origin}/`);
  await expect(
    page.getByRole("heading", { level: 1, name: "Connect a model to start" }),
  ).toBeVisible();

  // Reloading a section root with a valid cookie stays where it is.
  await page.goto(`${gateway.origin}/playground`);
  await expect(page.getByRole("heading", { level: 1, name: "Playground" })).toBeVisible();
  await page.reload();
  await expect(page).toHaveURL(`${gateway.origin}/playground`);
  await expect(page.getByRole("heading", { level: 1, name: "Playground" })).toBeVisible();
});

test("playground explains the built-in example and links to ZipThink home", async ({ page }) => {
  const code = await gateway.code();
  await page.goto(`${gateway.origin}/setup#code=${code}`);
  await expect(page).toHaveURL(`${gateway.origin}/`);
  await expect(
    page.getByRole("heading", { level: 1, name: "Connect a model to start" }),
  ).toBeVisible();

  await page.goto(`${gateway.origin}/playground`);
  await expect(page.getByRole("heading", { level: 1, name: "Playground" })).toBeVisible();

  const explanation = page.getByText(
    "This is a test page. It answers with a built-in example and calls no model. To ask Claude or Codex, go to ZipThink home.",
  );
  await expect(explanation).toBeVisible();
  await expect(page.getByText("Built-in example. No model is called.")).toBeVisible();

  const homeLink = explanation.getByRole("link", { name: "ZipThink home" });
  await expect(homeLink).toHaveAttribute("href", "/");
  await homeLink.click();
  await expect(page).toHaveURL(`${gateway.origin}/`);
  await expect(
    page.getByRole("heading", { level: 1, name: "Connect a model to start" }),
  ).toBeVisible();
});

test("the resting shape is joined and centred on the connect screen", async ({ page }) => {
  await page.goto(`${gateway.origin}/#code=${await gateway.code()}`);
  await expect(page.getByRole("button", { name: "Connect Codex" })).toBeVisible();
  for (const width of [320, 390, 642, 768, 1280, 1920]) {
    await page.setViewportSize({ width, height: 912 });
    const shape = await page.evaluate(() => {
      const box = (selector: string) => document.querySelector(selector)!.getBoundingClientRect();
      const middle = (rect: DOMRect) => rect.left + rect.width / 2;
      const [title, lede, sheet, taper, core] = [
        "h1",
        ".lede",
        ".sheet",
        ".rest-taper",
        ".rest-core",
      ].map(box) as [DOMRect, DOMRect, DOMRect, DOMRect, DOMRect];
      const page = document.documentElement;
      return {
        offCentre: [title, lede, sheet, taper, core].map((rect) =>
          Math.round(Math.abs(middle(rect) - page.clientWidth / 2)),
        ),
        gaps: [taper.top - sheet.bottom, core.top - taper.bottom],
        narrower: core.width < sheet.width,
        sideways: page.scrollWidth - page.clientWidth,
      };
    });
    expect(shape.offCentre, `centred at ${width}`).toEqual([0, 0, 0, 0, 0]);
    for (const gap of shape.gaps) expect(gap, `no gap at ${width}`).toBeLessThanOrEqual(0.5);
    expect(shape.narrower).toBe(true);
    expect(shape.sideways).toBeLessThanOrEqual(0);
  }
});
