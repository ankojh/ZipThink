import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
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

test("connect screen shows Codex first, then Claude, with billing copy and pill states", async () => {
  setupGateway();
  render(<App />);

  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
  const headings = screen.getAllByRole("heading", { level: 2 }).map((h) => h.textContent);
  expect(headings).toEqual(["Codex", "Claude"]);
  expect(screen.getByRole("button", { name: "Connect Claude" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "Connect Codex" })).toBeTruthy();
  expect(screen.getByText(/Billed to your Console account/)).toBeTruthy();
  expect(screen.getByText(/Uses your ChatGPT plan/)).toBeTruthy();
  expect(screen.getByText("You sign in on their page. ZipThink never sees your password.")).toBeTruthy();

  const pill = screen.getByRole("button", {
    name: "Accounts: Claude not connected, Codex not connected",
  });
  expect(pill.getAttribute("aria-expanded")).toBe("false");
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

  await screen.findByRole("heading", { level: 1, name: "Finish signing in to Claude" });
  expect(
    screen.getByText(
      "The page is open in another tab. This page updates by itself. The sign-in page stays valid for 10 minutes.",
    ),
  ).toBeTruthy();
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

test("popup blocked renders a clickable link without claiming another tab opened", async () => {
  setupGateway();
  vi.spyOn(window, "open").mockReturnValue(null);

  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Connect Claude" }));

  await screen.findByText(/Your browser blocked the new tab/);
  expect(screen.queryByText(/The page is open in another tab/i)).toBeNull();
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

  await screen.findByRole("heading", { level: 1, name: "Finish signing in to Claude" });
  expect(screen.queryAllByRole("heading", { level: 2 })).toHaveLength(0);
  const input = screen.getByLabelText("If Claude shows you a code, paste it here");
  fireEvent.change(input, { target: { value: "WRONG-123" } });
  fireEvent.click(screen.getByRole("button", { name: "Continue" }));

  const alert = await screen.findAllByRole("alert");
  expect(alert.some((el) => el.textContent?.includes("code was not accepted"))).toBe(true);
  expect(server.calls).toContain("POST /zipthink/v1/accounts/claude/login/code");

  // Start again and cancel.
  fireEvent.click(screen.getByRole("button", { name: "Connect Claude" }));
  await screen.findByRole("heading", { level: 1, name: "Finish signing in to Claude" });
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
  await screen.findByRole("heading", { level: 1, name: "Finish signing in to Claude" });
  expect(screen.getByText("This sign-in was started earlier. Start again to get a new page.")).toBeTruthy();
  expect(screen.getByLabelText("If Claude shows you a code, paste it here")).toBeTruthy();
  expect(screen.getByRole("button", { name: "Cancel" })).toBeTruthy();
  expect(screen.queryByRole("link", { name: "Open the page again" })).toBeNull();

  fireEvent.click(screen.getByRole("button", { name: "Start again" }));
  expect(tab.open).toHaveBeenCalledWith("", "_blank");
  await waitFor(() => expect(server.calls).toContain("POST /zipthink/v1/accounts/claude/login"));
  await screen.findByText(
    "The page is open in another tab. This page updates by itself. The sign-in page stays valid for 10 minutes.",
  );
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
  await screen.findByRole("heading", { level: 1, name: "Finish signing in to Codex" });
  expect(screen.getByText("This sign-in was started earlier. Start again to get a new page.")).toBeTruthy();
  expect(screen.getByRole("button", { name: "Cancel" })).toBeTruthy();
  expect(screen.queryByRole("link", { name: "Open the page again" })).toBeNull();

  fireEvent.click(screen.getByRole("button", { name: "Start again" }));
  expect(tab.open).toHaveBeenCalledWith("", "_blank");
  await waitFor(() => expect(server.calls).toContain("POST /zipthink/v1/accounts/codex/login"));
  await screen.findByText(
    "The page is open in another tab. This page updates by itself. The sign-in page stays valid for 10 minutes.",
  );
  expect(tab.replace).toHaveBeenCalledWith(
    "https://auth.openai.com/oauth/authorize?client_id=test",
  );
});

test("codex signing-in card keeps clear second button and switches to device code view", async () => {
  setupGateway();
  mockWindowOpen();
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText },
  });

  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Connect Codex" }));

  await screen.findByRole("heading", { level: 1, name: "Finish signing in to Codex" });
  expect(screen.queryAllByRole("heading", { level: 2 })).toHaveLength(0);
  expect(screen.getByText("Waiting for ChatGPT…")).toBeTruthy();
  expect(
    screen.getByText(
      "The page is open in another tab. This page updates by itself. The sign-in page stays valid for 10 minutes.",
    ),
  ).toBeTruthy();

  const useCodeBtn = screen.getByRole("button", { name: "Page did not load? Use a code" });
  expect(useCodeBtn.className).toContain("go");
  expect(useCodeBtn.className).toContain("quiet");
  fireEvent.click(useCodeBtn);

  await screen.findByText("ABCD-1234");
  expect(
    screen.getByText("This page updates by itself. The sign-in page stays valid for 10 minutes."),
  ).toBeTruthy();
  expect(screen.getAllByText(/Enter (the|this) code on ChatGPT's page/i)).toHaveLength(1);
  expect(screen.getByText(/enable device codes in its security settings/i)).toBeTruthy();
  const openLink = screen.getByRole("link", { name: "Open ChatGPT" });
  expect(openLink.getAttribute("href")).toBe("https://auth.openai.com/codex/device");

  fireEvent.click(screen.getByRole("button", { name: "Copy code" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith("ABCD-1234"));
  await screen.findByRole("button", { name: "Copied" });
});

test("expired sign-in explains which provider timed out and that Connect starts again", async () => {
  setupGateway({
    accounts: [
      {
        id: "claude",
        state: "signed_out",
        models: [],
        error: "Sign-in did not finish in time. Try again.",
      },
      {
        id: "codex",
        state: "signed_out",
        models: [],
        error: "Sign-in did not finish in time. Try again.",
      },
    ],
  });

  render(<App />);
  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
  expect(
    screen.getByText("Codex sign-in timed out. Select Connect Codex to start again."),
  ).toBeTruthy();
  expect(
    screen.getByText("Claude sign-in timed out. Select Connect Claude to start again."),
  ).toBeTruthy();
});

test("second account sign-in error shows on the prompt screen until next Connect", async () => {
  const server = setupGateway({
    accounts: [
      {
        id: "claude",
        state: "signed_in",
        email: "dev@example.test",
        models: [{ id: "haiku", name: "Claude Haiku" }],
        cheap: "haiku",
        smart: "haiku",
      },
      {
        id: "codex",
        state: "signed_out",
        models: [],
        error: "Sign-in did not finish in time. Try again.",
      },
    ],
  });
  mockWindowOpen();

  render(<App />);
  await screen.findByRole("heading", { level: 1, name: "What do you want to know?" });
  expect(
    screen.getByText("Codex sign-in timed out. Select Connect Codex to start again."),
  ).toBeTruthy();

  // Connecting Codex again dismisses the error on the prompt screen.
  fireEvent.click(
    screen.getByRole("button", { name: "Accounts: Claude connected, Codex not connected" }),
  );
  fireEvent.click(screen.getByRole("button", { name: "Connect Codex" }));
  await screen.findByRole("heading", { level: 1, name: "Finish signing in to Codex" });
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  await screen.findByRole("heading", { level: 1, name: "What do you want to know?" });
  expect(
    screen.queryByText("Codex sign-in timed out. Select Connect Codex to start again."),
  ).toBeNull();
  expect(server.calls).toContain("POST /zipthink/v1/accounts/codex/login");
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

test("accounts panel opens from header pill, keeps email only inside panel, closes on Escape/outside/Tab, and shows all states", async () => {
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
  const pill = await screen.findByRole("button", {
    name: "Accounts: Claude connected, Codex not connected",
  });
  // Email must NOT appear anywhere on the page while the panel is closed.
  expect(screen.queryByText("dev@example.test")).toBeNull();
  expect(screen.getByLabelText("Your prompt")).toBeTruthy();

  // Open panel.
  fireEvent.click(pill);
  expect(pill.getAttribute("aria-expanded")).toBe("true");
  const panel = screen.getByRole("region", { name: "Accounts" });
  expect(within(panel).getByText("dev@example.test")).toBeTruthy();
  expect(within(panel).getByText("Connected")).toBeTruthy();
  expect(within(panel).getByText("Not connected")).toBeTruthy();
  expect(within(panel).getByRole("button", { name: "Disconnect Claude" })).toBeTruthy();
  expect(within(panel).getByRole("button", { name: "Connect Codex" })).toBeTruthy();

  // Escape closes and returns focus to the pill.
  fireEvent.keyDown(document, { key: "Escape" });
  expect(screen.queryByRole("region", { name: "Accounts" })).toBeNull();
  expect(pill.getAttribute("aria-expanded")).toBe("false");
  expect(document.activeElement).toBe(pill);

  // Click outside closes and returns focus to the pill.
  fireEvent.click(pill);
  expect(screen.getByRole("region", { name: "Accounts" })).toBeTruthy();
  fireEvent.mouseDown(document.body);
  expect(screen.queryByRole("region", { name: "Accounts" })).toBeNull();
  expect(document.activeElement).toBe(pill);

  // Tab past the end closes and returns focus to the pill.
  fireEvent.click(pill);
  const lastBtn = screen.getByRole("button", { name: "Connect Codex" });
  lastBtn.focus();
  fireEvent.keyDown(lastBtn, { key: "Tab" });
  expect(screen.queryByRole("region", { name: "Accounts" })).toBeNull();
  expect(document.activeElement).toBe(pill);

  // Disconnect from the panel returns to Connect screen.
  fireEvent.click(pill);
  fireEvent.click(screen.getByRole("button", { name: "Disconnect Claude" }));
  await waitFor(() => expect(server.calls).toContain("DELETE /zipthink/v1/accounts/claude"));
  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
});

test("accounts panel renders signing_in, not_installed, and blocked states", async () => {
  setupGateway({
    accounts: [
      { id: "claude", state: "not_installed", models: [] },
      { id: "codex", state: "blocked", models: [] },
    ],
  });

  render(<App />);
  const pill = await screen.findByRole("button", {
    name: "Accounts: Claude not installed, Codex blocked",
  });
  fireEvent.click(pill);
  const panel = screen.getByRole("region", { name: "Accounts" });
  expect(within(panel).getByText("Not installed")).toBeTruthy();
  expect(within(panel).getByText("npm install -g @anthropic-ai/claude-code")).toBeTruthy();
  expect(within(panel).getByRole("button", { name: "Check again" })).toBeTruthy();
  expect(within(panel).getByText("Blocked")).toBeTruthy();
  expect(within(panel).queryByRole("button", { name: /Connect Codex/ })).toBeNull();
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
  const pill = screen.getByRole("button", {
    name: "Accounts: Claude not connected, Codex connected",
  });
  fireEvent.click(pill);
  expect(screen.getByText("done@example.test")).toBeTruthy();
});
