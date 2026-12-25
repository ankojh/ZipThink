import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";

import { App } from "../src/App";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function gateway() {
  const posts: { path: string; body: Record<string, any> }[] = [];
  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    const url = new URL(path, "http://localhost");
    const reply = (answer: unknown) => new Response(JSON.stringify(answer));
    if (init.method === "POST") {
      posts.push({ path: url.pathname, body: JSON.parse(init.body as string) });
    }
    switch (url.pathname) {
      case "/zipthink/v1/session":
        return reply({ project_id: "p", csrf_token: "c", expires_in_seconds: 3600 });
      case "/zipthink/v1/bypass":
        return reply({ enabled: false, revision: 0, reason_code: null, durable: true });
      case "/zipthink/v1/privacy":
        return reply({});
      case "/zipthink/v1/connections":
        return reply({ items: [] });
      case "/zipthink/v1/policies":
        return reply({ policies: [] });
      case "/zipthink/v1/playground":
        return reply({
          max_tokens: 1024,
          targets: [
            { id: "example", connection: "example", reason: null, models: ["built-in-example"] },
          ],
        });
      case "/zipthink/v1/playground/preview":
        return reply({
          revision: "r1",
          destination: { connection: "example", origin: "built into this gateway" },
          model: "built-in-example",
          max_tokens: 1024,
          max_cost_usd: "0",
          cap: null,
          blocked: null,
          audience: "agent",
          plan: { revision: { policy: "sha256:p", bypass: 0 }, bypass: false },
        });
      default:
        return new Response("{}", { status: 404 });
    }
  });
  return posts;
}

const button = (name: string) => screen.getByRole<HTMLButtonElement>("button", { name });

test("test_h07_1 an edit drops the preview, and bad files never leave the tab", async () => {
  const posts = gateway();
  window.history.replaceState(null, "", "/playground");
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: /CI-01/ }));
  const message = screen.getByLabelText<HTMLTextAreaElement>("Your message");
  expect(message.value).toContain("Explain why CI failed");
  expect(screen.getByText("Built-in example. No model is called.")).toBeTruthy();
  expect(button("Run").disabled).toBe(true);
  expect(posts).toEqual([]);

  fireEvent.click(button("Preview"));
  const preview = await screen.findByRole("region", { name: "Preview" });
  expect(within(preview).getByText("$0")).toBeTruthy();
  await waitFor(() => expect(button("Run").disabled).toBe(false));
  // The exact text on its own, and the whole log as an attachment.
  expect(posts[0]!.body.messages).toEqual([{ role: "user", text: message.value }]);
  expect(posts[0]!.body.attachments[0].text).toContain("Error: API_BASE_URL is unset");

  fireEvent.change(message, { target: { value: message.value.slice(0, -1) } });
  expect(screen.queryByRole("region", { name: "Preview" })).toBeNull();
  expect(button("Run").disabled).toBe(true);
  fireEvent.click(button("Run"));

  const files = screen.getByLabelText<HTMLInputElement>(/Attach text files/);
  const attach = async (file: File, refusal: RegExp) => {
    fireEvent.change(files, { target: { files: [file] } });
    await waitFor(() => expect(screen.getByRole("alert").textContent).toMatch(refusal));
  };
  await attach(new File([new Uint8Array([0xff, 0xfe, 1])], "a.bin"), /a\.bin is not UTF-8/);
  await attach(new File(["a\0b"], "b.dat"), /b\.dat is binary/);
  const large = new File(["x".repeat(600 * 1024)], "big.log");
  const read = vi.spyOn(large, "arrayBuffer");
  await attach(large, /big\.log is too large/);
  expect(read).not.toHaveBeenCalled();
  expect(screen.getByRole("list", { name: "Attachments" }).children).toHaveLength(1);

  // One preview, asked for. Nothing was run.
  expect(posts.map((post) => post.path)).toEqual(["/zipthink/v1/playground/preview"]);
});
