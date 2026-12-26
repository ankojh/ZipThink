import { expect, request, test } from "@playwright/test";
import { once } from "node:events";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { PLANTED_KEY, PROJECT_KEY } from "./gateway";
import { rotate, workspace } from "./workspace";

const UPSTREAM_SECRET = "sk-upstream-error-secret-7f3a";
const PROMPT = "hello";

test("test_j03_2", async ({ browser }) => {
  // The provider: one good answer, then an error that echoes a secret.
  let calls = 0;
  const upstream = createServer((req, res) => {
    req.resume();
    calls += 1;
    const body =
      calls === 1
        ? {
            type: "message",
            role: "assistant",
            content: [{ type: "text", text: "ok" }],
            stop_reason: "end_turn",
            usage: { input_tokens: 3, output_tokens: 3 },
          }
        : { type: "error", error: { type: "api_error", message: UPSTREAM_SECRET } };
    res.writeHead(calls === 1 ? 200 : 500, { "content-type": "application/json" });
    res.end(JSON.stringify(body));
  });
  upstream.listen(0, "127.0.0.1");
  await once(upstream, "listening");
  const address = `http://127.0.0.1:${(upstream.address() as AddressInfo).port}`;

  const p = await workspace(browser, "P", (config) =>
    config
      .replace("    provider: mock\n", `    provider: mock\n    base_url: "${address}"\n`)
      .concat("limits:\n  global: 4\nmetrics:\n  export: true\n"),
  );
  const health = await request.newContext({ ignoreHTTPSErrors: true });
  try {
    const admin = await p.login();
    await admin.getByLabel("OIDC subject").fill("member");
    await admin.getByRole("combobox", { name: "Role" }).selectOption("operator");
    await admin.getByText("Save membership").click();
    const row = admin.getByRole("row").filter({ hasText: "member (member" });
    await expect(row).toBeVisible();
    const token = await rotate(admin);
    expect(await p.status(token)).toBe(200);

    const member = await p.login(true);
    await member.getByRole("link", { name: "Operations", exact: true }).click();
    const figure = (section: string, name: string) =>
      member
        .getByRole("region", { name: section })
        .locator("dl > div")
        .filter({ has: member.getByText(name, { exact: true }) })
        .locator("dd");
    await expect(member.getByText(/^As of /)).toBeVisible();
    await expect(figure("Readiness", "Connection")).toHaveText("Ready");
    await expect(figure("Readiness", "Provider")).toHaveText("answering");
    await expect(figure("Readiness", "Bypass")).toHaveText("Off, revision 0, never changed");
    await expect(figure("Queue", "Open connections")).toHaveText("0 of 4");
    await expect(figure("Queue", "Saturation")).toHaveText("0%");
    await expect(figure("Requests", "Retries")).toHaveText("0 (0% of attempts)");
    await expect(figure("Requests", "Fallbacks")).toHaveText("0 (0% of attempts)");
    await expect(figure("Requests", "Deletion backlog")).toHaveText("0");
    await expect(figure("Cost", "Unknown exposure")).toBeVisible();

    // The provider fails. Health does not depend on it.
    for (let i = 0; i < 3; i += 1) expect(await p.status(token)).not.toBe(200);
    upstream.closeAllConnections();
    upstream.close();
    expect(await p.status(token)).not.toBe(200);
    expect((await health.get(new URL("/healthz", member.url()).href)).status()).toBe(200);
    await member.getByRole("button", { name: "Refresh" }).click();
    await expect(figure("Readiness", "Provider")).toHaveText("failing");

    // Nothing secret or personal is measured or logged.
    const read = async (path: string) =>
      member.evaluate(async (url) => {
        const response = await fetch(url);
        return { status: response.status, text: await response.text() };
      }, path);
    const metrics = await read("/zipthink/v1/metrics");
    expect(metrics.status).toBe(200);
    expect(metrics.text).toContain("zipthink_runs_admitted_total");
    const figures = await read("/zipthink/v1/operations");
    const seen = metrics.text + figures.text + p.server.output();
    for (const secret of [UPSTREAM_SECRET, PROJECT_KEY, PLANTED_KEY, token, PROMPT, "member"])
      expect(seen.includes(secret), "a secret was measured or logged").toBe(false);
    // A service token calls models; it reads no figures.
    for (const path of ["/zipthink/v1/operations", "/zipthink/v1/metrics"]) {
      const response = await member.context().request.get(new URL(path, member.url()).href, {
        headers: { cookie: "", "x-api-key": token },
      });
      expect([401, 403]).toContain(response.status());
    }

    // Revoked: the next refresh returns no data.
    await row.getByText("Revoke").click();
    await expect(row).toContainText("Revoked");
    for (const path of ["/zipthink/v1/operations", "/zipthink/v1/metrics"])
      expect([401, 403]).toContain((await read(path)).status);
    const refresh = member.getByRole("button", { name: "Refresh" });
    if (await refresh.isVisible()) await refresh.click().catch(() => {});
    await expect(member.getByRole("region", { name: "Readiness" })).toHaveCount(0);
    await expect(member.getByText(/^As of /)).toHaveCount(0);
  } finally {
    await health.dispose();
    await p.stop();
    upstream.close();
  }
});
