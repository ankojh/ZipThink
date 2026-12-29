import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";

import { App } from "../src/App";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

interface AccountRow {
  id: "claude" | "codex";
  state: "not_installed" | "signed_out" | "signing_in" | "signed_in" | "blocked";
  email?: string;
  models: { id: string; name: string }[];
  cheap?: string;
  smart?: string;
  login_id?: string;
  error?: string;
}

const json = (status: number, body?: unknown) =>
  new Response(body === undefined ? null : JSON.stringify(body), {
    status,
    headers: body === undefined ? undefined : { "content-type": "application/json" },
  });

function errorBody(code: string, field: string, reason: string) {
  return {
    error: {
      code,
      trace_id: "trc_test_accounts",
      fields: [{ field, reason }],
    },
  };
}

function setupGateway(options: {
  accounts?: AccountRow[];
  onStartLogin?: (
    provider: "claude" | "codex",
    method: "browser" | "code",
    state: { accounts: AccountRow[]; calls: string[] },
  ) => Promise<Response> | Response;
  onSubmitCode?: (
    provider: "claude" | "codex",
    body: { login_id: string; code: string },
    state: { accounts: AccountRow[]; calls: string[] },
  ) => Promise<Response> | Response;
  onCancel?: (
    provider: "claude" | "codex",
    state: { accounts: AccountRow[]; calls: string[] },
  ) => Promise<Response> | Response;
  onDisconnect?: (
    provider: "claude" | "codex",
    state: { accounts: AccountRow[]; calls: string[] },
  ) => Promise<Response> | Response;
} = {}) {
  const state = {
    accounts: options.accounts ?? [
      { id: "claude", state: "signed_out", models: [] },
      { id: "codex", state: "signed_out", models: [] },
    ],
    calls: [] as string[],
  };
  window.history.replaceState(null, "", "/");

  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    const method = init.method ?? "GET";
    state.calls.push(`${method} ${path}`);

    if (path === "/zipthink/v1/session" && method === "GET") {
      return json(200, {
        project_id: "project-one",
        csrf_token: "csrf-token-in-memory",
        expires_in_seconds: 3600,
      });
    }
    if (path === "/zipthink/v1/accounts" && method === "GET") {
      return json(200, { accounts: state.accounts });
    }
    const loginMatch = /^\/zipthink\/v1\/accounts\/(claude|codex)\/login$/.exec(path);
    if (loginMatch && method === "POST") {
      const provider = loginMatch[1] as "claude" | "codex";
      const parsed = JSON.parse(String(init.body)) as { method: "browser" | "code" };
      if (options.onStartLogin) return options.onStartLogin(provider, parsed.method, state);
      const url =
        provider === "claude"
          ? "https://platform.claude.com/oauth/authorize?client_id=test"
          : parsed.method === "code"
            ? "https://auth.openai.com/codex/device"
            : "https://auth.openai.com/oauth/authorize?client_id=test";
      state.accounts = state.accounts.map((a) =>
        a.id === provider ? { ...a, state: "signing_in", login_id: `${provider}-login-1` } : a,
      );
      return json(200, {
        login_id: `${provider}-login-1`,
        url,
        ...(parsed.method === "code" ? { user_code: "ABCD-1234" } : {}),
      });
    }
    if (loginMatch && method === "DELETE") {
      const provider = loginMatch[1] as "claude" | "codex";
      if (options.onCancel) return options.onCancel(provider, state);
      state.accounts = state.accounts.map((a) =>
        a.id === provider ? { id: provider, state: "signed_out", models: [] } : a,
      );
      return json(204);
    }
    const codeMatch = /^\/zipthink\/v1\/accounts\/(claude|codex)\/login\/code$/.exec(path);
    if (codeMatch && method === "POST") {
      const provider = codeMatch[1] as "claude" | "codex";
      const parsed = JSON.parse(String(init.body)) as { login_id: string; code: string };
      if (options.onSubmitCode) return options.onSubmitCode(provider, parsed, state);
      return json(204);
    }
    const acctMatch = /^\/zipthink\/v1\/accounts\/(claude|codex)$/.exec(path);
    if (acctMatch && method === "DELETE") {
      const provider = acctMatch[1] as "claude" | "codex";
      if (options.onDisconnect) return options.onDisconnect(provider, state);
      state.accounts = state.accounts.map((a) =>
        a.id === provider ? { id: provider, state: "signed_out", models: [] } : a,
      );
      return json(204);
    }
    return json(404);
  });

  return state;
}

function mockWindowOpen() {
  const events: string[] = [];
  const replace = vi.fn((url: string) => events.push(`replace:${url}`));
  const close = vi.fn(() => events.push("close"));
  const fakeTab = {
    opener: {} as unknown,
    closed: false,
    location: { replace },
    close,
  };
  const open = vi.spyOn(window, "open").mockImplementation((url, target) => {
    events.push(`open:${String(url)}:${String(target)}`);
    return fakeTab as unknown as Window;
  });
  return { events, fakeTab, open, replace, close };
}

test("connect screen shows both providers and billing copy", async () => {
  setupGateway();
  render(<App />);

  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
  expect(screen.getByRole("button", { name: "Connect Claude" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "Connect Codex" })).toBeTruthy();
  expect(screen.getByText(/Billed to your Console account/)).toBeTruthy();
  expect(screen.getByText(/Uses your ChatGPT plan/)).toBeTruthy();
});

test("opens tab synchronously before awaiting login, nulls opener, and redirects on success", async () => {
  let resolveLogin!: (value: Response) => void;
  const server = setupGateway({
    onStartLogin: () =>
      new Promise<Response>((resolve) => {
        resolveLogin = resolve;
      }),
  });
  const tab = mockWindowOpen();

  render(<App />);
  const connectClaude = await screen.findByRole("button", { name: "Connect Claude" });
  fireEvent.click(connectClaude);

  // Opened synchronously inside the click handler before POST /login resolves.
  expect(tab.open).toHaveBeenCalledWith("", "_blank");
  expect(tab.fakeTab.opener).toBeNull();
  expect(tab.replace).not.toHaveBeenCalled();

  await act(async () => {
    server.accounts = server.accounts.map((a) =>
      a.id === "claude" ? { ...a, state: "signing_in", login_id: "claude-1" } : a,
    );
    resolveLogin(
      json(200, {
        login_id: "claude-1",
        url: "https://platform.claude.com/oauth/authorize?ok=1",
      }),
    );
  });

  await screen.findByRole("heading", { level: 1, name: "Finish signing in" });
  expect(server.calls).toContain("POST /zipthink/v1/accounts/claude/login");
  expect(tab.replace).toHaveBeenCalledWith("https://platform.claude.com/oauth/authorize?ok=1");
  expect(tab.close).not.toHaveBeenCalled();
});

test("closes synchronously opened tab when login request fails", async () => {
  setupGateway({
    onStartLogin: () => json(503, errorBody("upstream_unavailable", "account", "process_failed")),
  });
  const tab = mockWindowOpen();

  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Connect Claude" }));

  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toContain("did not complete the request");
  expect(tab.open).toHaveBeenCalledWith("", "_blank");
  expect(tab.close).toHaveBeenCalledTimes(1);
});

test("popup blocked renders a clickable link to the provider", async () => {
  setupGateway();
  vi.spyOn(window, "open").mockReturnValue(null);

  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Connect Claude" }));

  await screen.findByText(/Your browser blocked the new tab/);
  const link = screen.getByRole("link", { name: "Open the sign-in page" });
  expect(link.getAttribute("href")).toBe(
    "https://platform.claude.com/oauth/authorize?client_id=test",
  );
  expect(link.getAttribute("target")).toBe("_blank");
});

test("client-side unexpected host check refuses bad URL, closes tab, cancels, and shows error", async () => {
  const server = setupGateway({
    onStartLogin: () =>
      json(200, {
        login_id: "bad-login",
        url: "https://platform.claude.com.evil.example/oauth",
      }),
  });
  const tab = mockWindowOpen();

  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Connect Claude" }));

  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toContain("unexpected host");
  expect(alert.textContent).not.toContain("evil.example");
  expect(tab.close).toHaveBeenCalledTimes(1);
  expect(tab.replace).not.toHaveBeenCalled();
  expect(server.calls).toContain("DELETE /zipthink/v1/accounts/claude/login");
});

test("claude signing-in card handles wrong code and cancel", async () => {
  const server = setupGateway({
    onSubmitCode: (_provider, body, state) => {
      expect(body.code).toBe("WRONG-123");
      state.accounts = state.accounts.map((a) =>
        a.id === "claude"
          ? {
              id: "claude",
              state: "signed_out",
              models: [],
              error: "The code was not accepted. Start again to try a new code.",
            }
          : a,
      );
      return json(400, errorBody("malformed_request", "code", "rejected"));
    },
  });
  mockWindowOpen();

  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Connect Claude" }));

  await screen.findByRole("heading", { level: 1, name: "Finish signing in" });
  expect(screen.getAllByRole("heading", { level: 2 })).toHaveLength(1);
  const input = screen.getByLabelText("If Claude shows you a code, paste it here");
  fireEvent.change(input, { target: { value: "WRONG-123" } });
  fireEvent.click(screen.getByRole("button", { name: "Continue" }));

  const alert = await screen.findAllByRole("alert");
  expect(alert.some((el) => el.textContent?.includes("code was not accepted"))).toBe(true);
  expect(server.calls).toContain("POST /zipthink/v1/accounts/claude/login/code");

  // Start again and cancel.
  fireEvent.click(screen.getByRole("button", { name: "Connect Claude" }));
  await screen.findByRole("heading", { level: 1, name: "Finish signing in" });
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
  expect(server.calls).toContain("DELETE /zipthink/v1/accounts/claude/login");
});

test("reloaded page during claude sign-in shows Start again, Cancel, and keeps code field", async () => {
  const server = setupGateway({
    accounts: [
      { id: "claude", state: "signing_in", login_id: "claude-old", models: [] },
      { id: "codex", state: "signed_out", models: [] },
    ],
  });
  const tab = mockWindowOpen();

  render(<App />);
  await screen.findByText("This sign-in was started earlier. Start again to get a new page.");
  expect(screen.getByLabelText("If Claude shows you a code, paste it here")).toBeTruthy();
  expect(screen.getByRole("button", { name: "Cancel" })).toBeTruthy();
  expect(screen.queryByRole("link", { name: "Open the page again" })).toBeNull();

  fireEvent.click(screen.getByRole("button", { name: "Start again" }));
  expect(tab.open).toHaveBeenCalledWith("", "_blank");
  await waitFor(() => expect(server.calls).toContain("POST /zipthink/v1/accounts/claude/login"));
  await screen.findByText("The sign-in page is open in another tab. This page updates by itself.");
  expect(tab.replace).toHaveBeenCalledWith(
    "https://platform.claude.com/oauth/authorize?client_id=test",
  );
});

test("reloaded page during codex sign-in shows Start again and Cancel", async () => {
  const server = setupGateway({
    accounts: [
      { id: "claude", state: "signed_out", models: [] },
      { id: "codex", state: "signing_in", login_id: "codex-old", models: [] },
    ],
  });
  const tab = mockWindowOpen();

  render(<App />);
  await screen.findByText("This sign-in was started earlier. Start again to get a new page.");
  expect(screen.getByRole("button", { name: "Cancel" })).toBeTruthy();
  expect(screen.queryByRole("link", { name: "Open the page again" })).toBeNull();

  fireEvent.click(screen.getByRole("button", { name: "Start again" }));
  expect(tab.open).toHaveBeenCalledWith("", "_blank");
  await waitFor(() => expect(server.calls).toContain("POST /zipthink/v1/accounts/codex/login"));
  await screen.findByText("The sign-in page is open in another tab. This page updates by itself.");
  expect(tab.replace).toHaveBeenCalledWith(
    "https://auth.openai.com/oauth/authorize?client_id=test",
  );
});

test("codex signing-in card switches to device code view with copy button and link", async () => {
  setupGateway();
  mockWindowOpen();
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText },
  });

  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Connect Codex" }));

  await screen.findByRole("heading", { level: 1, name: "Finish signing in" });
  expect(screen.getAllByRole("heading", { level: 2 })).toHaveLength(1);
  expect(screen.getByText("Waiting for ChatGPT…")).toBeTruthy();

  fireEvent.click(screen.getByRole("button", { name: "Page did not load? Use a code" }));

  await screen.findByText("ABCD-1234");
  expect(screen.getByText(/enable device codes in its security settings/i)).toBeTruthy();
  const openLink = screen.getByRole("link", { name: "Open ChatGPT" });
  expect(openLink.getAttribute("href")).toBe("https://auth.openai.com/codex/device");

  fireEvent.click(screen.getByRole("button", { name: "Copy code" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith("ABCD-1234"));
  await screen.findByRole("button", { name: "Copied" });
});

test("not installed shows exact npm commands and Check again", async () => {
  const server = setupGateway({
    accounts: [
      { id: "claude", state: "not_installed", models: [] },
      { id: "codex", state: "not_installed", models: [] },
    ],
  });

  render(<App />);
  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
  expect(screen.getByText("npm install -g @anthropic-ai/claude-code")).toBeTruthy();
  expect(screen.getByText("npm install -g @openai/codex")).toBeTruthy();

  const before = server.calls.filter((c) => c === "GET /zipthink/v1/accounts").length;
  fireEvent.click(screen.getAllByRole("button", { name: "Check again" })[0]!);
  await waitFor(() =>
    expect(server.calls.filter((c) => c === "GET /zipthink/v1/accounts").length).toBeGreaterThan(
      before,
    ),
  );
});

test("connected account shows header chip with email and Disconnect", async () => {
  const server = setupGateway({
    accounts: [
      {
        id: "claude",
        state: "signed_in",
        email: "dev@example.test",
        models: [
          { id: "haiku", name: "Claude Haiku" },
          { id: "opus", name: "Claude Opus" },
        ],
        cheap: "haiku",
        smart: "opus",
      },
      { id: "codex", state: "signed_out", models: [] },
    ],
  });

  render(<App />);
  await screen.findByText("dev@example.test");
  expect(screen.getByText("Connected")).toBeTruthy();
  expect(screen.getByLabelText("Your prompt")).toBeTruthy();
  expect(screen.getByRole("button", { name: "Run" })).toBeTruthy();

  fireEvent.click(screen.getByRole("button", { name: "Disconnect" }));
  await waitFor(() => expect(server.calls).toContain("DELETE /zipthink/v1/accounts/claude"));
  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
});

test("blocked local_only state hides Connect buttons", async () => {
  setupGateway({
    accounts: [
      { id: "claude", state: "blocked", models: [] },
      { id: "codex", state: "blocked", models: [] },
    ],
  });

  render(<App />);
  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
  expect(screen.getAllByText(/privacy\.local_only/)).toHaveLength(2);
  expect(screen.queryByRole("button", { name: "Connect Claude" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Connect Codex" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Connect" })).toBeNull();
});

test("polls every 2 seconds while signing_in and stops when leaving signing_in", async () => {
  vi.useFakeTimers();
  let polls = 0;
  const server = setupGateway({
    accounts: [
      { id: "claude", state: "signed_out", models: [] },
      { id: "codex", state: "signing_in", login_id: "codex-login-1", models: [] },
    ],
  });
  const baseFetch = globalThis.fetch;
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
    if (path === "/zipthink/v1/accounts" && (init?.method ?? "GET") === "GET") {
      polls += 1;
      if (polls >= 3) {
        server.accounts = [
          { id: "claude", state: "signed_out", models: [] },
          {
            id: "codex",
            state: "signed_in",
            email: "done@example.test",
            models: [{ id: "gpt-6-luna", name: "GPT-6-Luna" }],
            cheap: "gpt-6-luna",
            smart: "gpt-6-luna",
          },
        ];
      }
    }
    return baseFetch(path, init);
  });

  render(<App />);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(10);
  });
  expect(polls).toBe(1);

  await act(async () => {
    await vi.advanceTimersByTimeAsync(2000);
  });
  expect(polls).toBe(2);

  await act(async () => {
    await vi.advanceTimersByTimeAsync(2000);
  });
  expect(polls).toBe(3);

  // Now signed_in: advancing several intervals must not poll again.
  await act(async () => {
    await vi.advanceTimersByTimeAsync(10_000);
  });
  expect(polls).toBe(3);
  expect(screen.getByText("done@example.test")).toBeTruthy();
});
