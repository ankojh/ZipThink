import { expect, request, test, type Browser, type Page } from "@playwright/test";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { startGateway } from "./gateway";

async function workspace(browser: Browser, project: string) {
  const pin = randomBytes(32).toString("hex");
  const fixture = resolve(import.meta.dirname, "../../../crates/server/tests/remote/issuer.mjs");
  const mock = spawn("node", [fixture], { env: { PATH: process.env.PATH, TEST_PIN: pin } });
  const [data] = await once(mock.stdout, "data");
  const { issuer, cert, origin } = JSON.parse(data.toString());
  const dir = mkdtempSync(join(tmpdir(), "zt-issuer-"));
  const ca = join(dir, "ca.pem");
  writeFileSync(ca, cert);
  const server = await startGateway(
    (c) => c.replace("project: mock-project", "project: " + project).replaceAll('"0.00"', '"1.00"'),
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

async function rotate(page: Page) {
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

test("test_j01_3", async ({ browser }) => {
  const p = await workspace(browser, "P");
  const q = await workspace(browser, "Q");
  try {
    const admin = await p.login();
    await admin.setViewportSize({ width: 360, height: 800 });
    await admin.reload();
    await expect(admin.getByRole("heading", { name: "Project access" })).toBeVisible();
    await admin.getByLabel("OIDC subject").fill("member");
    await admin.getByRole("combobox", { name: "Role" }).selectOption("operator");
    await admin.getByText("Save membership").click();
    const row = admin.getByRole("row").filter({ hasText: "member (member" });
    await expect(row).toBeVisible();
    const member = await p.login(true);
    expect(await member.evaluate(async () =>
      (await (await fetch("/zipthink/v1/privacy")).json()).can_delete,
    )).toBe(false);
    // A held lease lets the next worker take the cell only after revocation.
    p.db
      .exec(`INSERT INTO jobs SELECT 'job','P',principal,zeroblob(32),zeroblob(32),'mock','offline',1,1,NULL,NULL,'running',1,0,NULL
      FROM workspace_access WHERE subject='member';
      INSERT INTO job_events VALUES ('job',1,'job_running',NULL,0);
      INSERT INTO job_cells VALUES ('job',0,'case','direct',0,'cold','leased',1,9999999999999,NULL);`);
    const stream = await member.evaluateHandle(async () => {
      const response = await fetch("/zipthink/v1/compare/job/events");
      const reader = response.body!.getReader();
      if (!new TextDecoder().decode((await reader.read()).value).includes("job_running"))
        throw Error("missing event");
      return reader;
    });
    await row.getByText("Revoke").click();
    await expect(row).toContainText("Revoked");
    p.db.exec("UPDATE job_cells SET lease_expires_unix_ms=0");
    expect(await stream.evaluate(async (reader) => (await reader.read()).done)).toBe(true);
    await expect
      .poll(() => p.db.prepare("SELECT reason FROM job_cells").get()?.reason)
      .toBe("access_revoked");
    await expect(member.getByText("Your session ended.")).toBeVisible();
    const old = await rotate(admin);
    const other = await rotate(await q.login());
    expect(await p.status(old)).toBe(200);
    const fresh = await rotate(admin);
    expect(await p.status(old)).toBe(401);
    expect(await p.status(fresh)).toBe(200);
    expect(await q.status(other)).toBe(200);
    expect(await q.status(fresh)).toBe(401);
    const events = p.db.prepare("SELECT * FROM workspace_audit").all();
    expect(events.map((e) => e.action)).toEqual(["membership", "revoke", "rotate", "rotate"]);
    expect([old, fresh].some((key) => JSON.stringify(events).includes(key))).toBe(false);
    await admin.getByText("Sign out", { exact: true }).click();
    await expect(admin.getByText("You are signed out.")).toBeVisible();
    await expect(admin.getByText("Project access")).toHaveCount(0);
    expect(await admin.evaluate(() => localStorage.length + sessionStorage.length)).toBe(0);
  } finally {
    await Promise.all([p.stop(), q.stop()]);
  }
});
