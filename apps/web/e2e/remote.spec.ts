import { expect, test } from "@playwright/test";
import { rotate, workspace } from "./workspace";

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
