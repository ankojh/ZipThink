import { expect, request, type Browser, type Page } from "@playwright/test";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { startGateway } from "./gateway";

/** A remote workspace behind a mock issuer. `edit` changes the configuration further. */
export async function workspace(
  browser: Browser,
  project: string,
  edit = (config: string) => config,
) {
  const pin = randomBytes(32).toString("hex");
  const fixture = resolve(import.meta.dirname, "../../../crates/server/tests/remote/issuer.mjs");
  const mock = spawn("node", [fixture], { env: { PATH: process.env.PATH, TEST_PIN: pin } });
  const [data] = await once(mock.stdout, "data");
  const { issuer, cert, origin } = JSON.parse(data.toString());
  const dir = mkdtempSync(join(tmpdir(), "zt-issuer-"));
  const ca = join(dir, "ca.pem");
  writeFileSync(ca, cert);
  const server = await startGateway(
    (c) => edit(c.replace("project: mock-project", "project: " + project).replaceAll('"0.00"', '"1.00"')),
    {
      ZIPTHINK_REMOTE: "1",
      ZIPTHINK_TERMINATOR_PIN: pin,
      ZIPTHINK_PUBLIC_ORIGIN: origin,
      ZIPTHINK_OIDC_ISSUER: issuer,
      ZIPTHINK_OIDC_CLIENT: "workspace",
      ZIPTHINK_OIDC_CA: ca,
      ZIPTHINK_ADMIN_SUBJECT: "owner",
    },
  );
  mock.stdin.write(server.origin);
  const db = new DatabaseSync(join(server.directory, "data/zipthink.db"));
  db.exec("PRAGMA busy_timeout=5000");
  const native = await request.newContext({ ignoreHTTPSErrors: true });
  const pages: Page[] = [];
  return {
    db,
    server,
    async login(member = false) {
      const page = await browser.newPage({ ignoreHTTPSErrors: true });
      pages.push(page);
      page.setDefaultTimeout(6000);
      if (member) await page.context().addCookies([{ url: issuer, name: "member", value: "yes" }]);
      await page.goto(origin);
      await page.getByText("Sign in with your organization").click();
      await expect(page.getByText("Sign out", { exact: true })).toBeVisible();
      if (!member) await page.getByRole("link", { name: "Access", exact: true }).click();
      return page;
    },
    async status(secret: string) {
      const response = await native.post(origin + "/v1/messages", {
        headers: {
          "x-api-key": secret,
          "anthropic-version": "2023-06-01",
          "content-type": "application/json",
        },
        data: JSON.stringify({
          model: "mock-small",
          max_tokens: 10,
          messages: [{ role: "user", content: "hello" }],
        }),
      });
      return response.status();
    },
    async stop() {
      db.close();
      await native.dispose();
      await Promise.all(pages.map((page) => page.close()));
      mock.stdin.end();
      await server.stop();
      rmSync(dir, { recursive: true, force: true });
    },
  };
}

export async function rotate(page: Page) {
  await page.getByRole("checkbox", { name: "Service token", exact: true }).check();
  await page.getByLabel("Token name").fill("build");
  await page.getByText("Issue or rotate token").click();
  const token = page.locator("p", { hasText: "Copy this token" }).locator("code");
  await expect(token).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  const value = await token.innerText();
  await page.getByText("Dismiss", { exact: true }).click();
  return value;
}
