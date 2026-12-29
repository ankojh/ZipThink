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
