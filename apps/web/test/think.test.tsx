import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

import { App } from "../src/App";
import {
  buildModelOptions,
  createInitialRunState,
  formatStepFacts,
  MODELS_STORAGE_KEY,
  resolveModelSelection,
  thinkReducer,
} from "../src/home/think";
import type { AccountStatus } from "../src/home/accounts";

const CLAUDE_ACCOUNT: AccountStatus = {
  id: "claude",
  state: "signed_in",
  email: "claire@example.test",
  models: [
    { id: "haiku", name: "Claude Haiku 5.5" },
    { id: "opus", name: "Claude Opus 5.6" },
  ],
  cheap: "haiku",
  smart: "opus",
};

const CODEX_ACCOUNT: AccountStatus = {
  id: "codex",
  state: "signed_in",
  email: "cody@example.test",
  models: [
    { id: "gpt-6-luna", name: "GPT-6-Luna" },
    { id: "gpt-6.3-astra", name: "GPT-6.3-Astra" },
  ],
  cheap: "gpt-6-luna",
  smart: "gpt-6.3-astra",
};

const SIGNED_OUT_CODEX: AccountStatus = {
  id: "codex",
  state: "signed_out",
  models: [],
};

function json(status: number, body?: unknown): Response {
  return new Response(body === undefined ? null : JSON.stringify(body), {
    status,
    headers: body === undefined ? undefined : { "content-type": "application/json" },
  });
}

function sseResponse(
  events: { event: string; data: unknown }[],
): Response {
  const body = events
    .map((e) => `event: ${e.event}\ndata: ${JSON.stringify(e.data)}\n\n`)
    .join("");
  return new Response(body, {
    status: 200,
    headers: {
      "content-type": "text/event-stream",
      "x-zipthink-trace-id": "trc_think_test",
    },
  });
}

function controllableSse(onCancel?: () => void) {
  const encoder = new TextEncoder();
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  const stream = new ReadableStream<Uint8Array>({
    start(ctrl) {
      controller = ctrl;
    },
    cancel() {
      onCancel?.();
    },
  });
  return {
    response: new Response(stream, {
      status: 200,
      headers: {
        "content-type": "text/event-stream",
        "x-zipthink-trace-id": "trc_think_live",
      },
    }),
    send(event: string, data: unknown) {
      controller.enqueue(encoder.encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`));
    },
    close() {
      controller.close();
    },
  };
}

function setupServer(options: {
  accounts?: AccountStatus[];
  onThink?: (body: unknown, signal: AbortSignal | undefined) => Promise<Response> | Response;
  onStartLogin?: (provider: string) => Response;
}) {
  const accounts = options.accounts ?? [CLAUDE_ACCOUNT, CODEX_ACCOUNT];
  const thinkBodies: unknown[] = [];
  const calls: string[] = [];
  let lastSignal: AbortSignal | undefined;

  window.history.replaceState(null, "", "/");

  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    const method = init.method ?? "GET";
    calls.push(`${method} ${path}`);

    if (path === "/zipthink/v1/session" && method === "GET") {
      return json(200, {
        project_id: "project-one",
        csrf_token: "csrf-token-in-memory",
        expires_in_seconds: 3600,
      });
    }
    if (path === "/zipthink/v1/accounts" && method === "GET") {
      return json(200, { accounts });
    }
    if (path === "/zipthink/v1/think" && method === "POST") {
      const parsed = JSON.parse(String(init.body)) as unknown;
      thinkBodies.push(parsed);
      lastSignal = init.signal ?? undefined;
      if (options.onThink) {
        return options.onThink(parsed, init.signal ?? undefined);
      }
      return sseResponse([
        {
          event: "step_started",
          data: {
            step: "shorten",
            account: "claude",
            model: "haiku",
            instructions: "Shorten carefully.",
            input: "Full prompt",
          },
        },
        { event: "delta", data: { step: "shorten", text: "Short prompt" } },
        {
          event: "step_done",
          data: {
            step: "shorten",
            text: "Short prompt",
            model: "claude-haiku-5.5",
            usage: { input_tokens: 61, cached_input_tokens: 0, output_tokens: 44 },
            ms: 1100,
            note: null,
          },
        },
        {
          event: "step_started",
          data: {
            step: "think",
            account: "codex",
            model: "gpt-6.3-astra",
            instructions: "Answer briefly.",
            input: "Short prompt",
          },
        },
        { event: "delta", data: { step: "think", text: "Concise answer" } },
        {
          event: "step_done",
          data: {
            step: "think",
            text: "Concise answer",
            model: "gpt-6.3-astra",
            usage: { input_tokens: 44, cached_input_tokens: 0, output_tokens: 33 },
            ms: 3800,
            note: null,
          },
        },
        {
          event: "step_started",
          data: {
            step: "expand",
            account: "claude",
            model: "haiku",
            instructions: "Expand clearly.",
            input: "Concise answer",
          },
        },
        { event: "delta", data: { step: "expand", text: "Full final answer." } },
        {
          event: "step_done",
          data: {
            step: "expand",
            text: "Full final answer.",
            model: "claude-haiku-5.5",
            usage: { input_tokens: 128, cached_input_tokens: 0, output_tokens: 118 },
            ms: 1900,
            note: null,
          },
        },
        { event: "done", data: {} },
      ]);
    }
    const loginMatch = /^\/zipthink\/v1\/accounts\/(claude|codex)\/login$/.exec(path);
    if (loginMatch && method === "POST") {
      if (options.onStartLogin) return options.onStartLogin(loginMatch[1]!);
      return json(200, {
        login_id: "login-1",
        url: "https://auth.openai.com/oauth/authorize?ok=1",
      });
    }
    if (path === "/zipthink/v1/session" && method === "DELETE") {
      return json(204);
    }
    return json(404);
  });

  return { thinkBodies, calls, getLastSignal: () => lastSignal };
}

beforeEach(() => {
  window.localStorage.clear();
  window.sessionStorage.clear();
  vi.spyOn(window, "scrollTo").mockImplementation(() => {});
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

test("model selection defaults for one and two accounts and drops vanished stored models", () => {
  // Two accounts: Claude cheap, Codex smart.
  const both = resolveModelSelection([CLAUDE_ACCOUNT, CODEX_ACCOUNT], {});
  expect(both).toEqual({
    cheap: "claude:haiku",
    smart: "codex:gpt-6.3-astra",
    droppedStored: false,
  });

  // One account: its own cheap and smart.
  const onlyClaude = resolveModelSelection([CLAUDE_ACCOUNT, SIGNED_OUT_CODEX], {});
  expect(onlyClaude).toEqual({
    cheap: "claude:haiku",
    smart: "claude:opus",
    droppedStored: false,
  });

  // Stored model no longer exists: dropped and falls back to defaults.
  const dropped = resolveModelSelection([CLAUDE_ACCOUNT, SIGNED_OUT_CODEX], {
    cheap: "codex:gpt-6-luna",
    smart: "claude:deleted-model",
  });
  expect(dropped).toEqual({
    cheap: "claude:haiku",
    smart: "claude:opus",
    droppedStored: true,
  });

  // Duplicate display names across providers are disambiguated.
  const dupOptions = buildModelOptions([
    { ...CLAUDE_ACCOUNT, models: [{ id: "m1", name: "Fast" }] },
    { ...CODEX_ACCOUNT, models: [{ id: "m2", name: "Fast" }] },
  ]);
  expect(dupOptions.map((o) => o.label)).toEqual(["Fast (Claude)", "Fast (Codex)"]);
});

test("thinkReducer handles full lifecycle, kept_original, failure, stop, and omitted facts", () => {
  const options = buildModelOptions([CLAUDE_ACCOUNT, CODEX_ACCOUNT]);
  let state = createInitialRunState();
  state = thinkReducer(state, {
    type: "start",
    cheap: options[0]!,
    smart: options[3]!,
  });
  expect(state.phase).toBe("running");
  expect(state.focusErrorSeq).toBe(0);

  state = thinkReducer(state, {
    type: "event",
    event: {
      event: "step_started",
      data: {
        step: "shorten",
        account: "claude",
        model: "haiku",
        instructions: "inst 1",
        input: "hello",
      },
    },
    options,
    nowMs: 1000,
  });
  expect(state.announcement).toBe("Claude Haiku 5.5 is shortening your prompt.");

  state = thinkReducer(state, {
    type: "deltas",
    chunks: { shorten: "hel" },
  });
  state = thinkReducer(state, {
    type: "event",
    event: {
      event: "step_done",
      data: {
        step: "shorten",
        text: "hello",
        model: null,
        usage: null,
        ms: 500,
        note: "kept_original",
      },
    },
    options,
    nowMs: 1500,
  });
  expect(state.steps[0].note).toBe("kept_original");
  expect(state.steps[0].usage).toBeNull();
  expect(formatStepFacts(state.steps[0], 1500)).toBe("0.5 s");
  expect(formatStepFacts(state.steps[0], 1500)).not.toContain("token");

  // Failure in step 2 moves focus seq and marks step 3 not_run.
  state = thinkReducer(state, {
    type: "event",
    event: {
      event: "step_started",
      data: {
        step: "think",
        account: "codex",
        model: "gpt-6.3-astra",
        instructions: "inst 2",
        input: "hello",
      },
    },
    options,
    nowMs: 1600,
  });
  state = thinkReducer(state, {
    type: "event",
    event: {
      event: "failed",
      data: {
        step: "think",
        reason: "not_connected",
        message: "Codex is not connected.",
      },
    },
    options,
    nowMs: 1700,
  });
  expect(state.phase).toBe("failed");
  expect(state.steps[0].status).toBe("done");
  expect(state.steps[1].status).toBe("failed");
  expect(state.steps[2].status).toBe("not_run");
  expect(state.focusErrorStep).toBe(1);
  expect(state.focusErrorSeq).toBe(1);

  // Stop mid-step keeps text and marks stopped.
  let running = thinkReducer(createInitialRunState(), {
    type: "start",
    cheap: options[0]!,
    smart: options[3]!,
  });
  running = thinkReducer(running, {
    type: "event",
    event: {
      event: "step_started",
      data: {
        step: "shorten",
        account: "claude",
        model: "haiku",
        instructions: "inst",
        input: "hi",
      },
    },
    options,
    nowMs: 100,
  });
  running = thinkReducer(running, { type: "deltas", chunks: { shorten: "partial" } });
  running = thinkReducer(running, { type: "stop", nowMs: 900 });
  expect(running.phase).toBe("stopped");
  expect(running.steps[0].status).toBe("stopped");
  expect(running.steps[0].text).toBe("partial");
  expect(running.steps[1].status).toBe("not_run");
  expect(running.steps[2].status).toBe("not_run");
});

test("runs all 3 steps, shows What was sent with Codex note, Copy answer, and never stores prompt", async () => {
  const server = setupServer({});
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText },
  });

  render(<App />);
  await screen.findByRole("heading", { level: 1, name: "What do you want to know?" });

  const promptText = "Why did CI fail yesterday? Secret phrase ZXQ-99.";
  const textarea = screen.getByLabelText("Your prompt");
  fireEvent.change(textarea, { target: { value: promptText } });

  const cheapSelect = screen.getByLabelText("Cheap") as HTMLSelectElement;
  const smartSelect = screen.getByLabelText("Smart") as HTMLSelectElement;
  expect(cheapSelect.value).toBe("claude:haiku");
  expect(smartSelect.value).toBe("codex:gpt-6.3-astra");

  fireEvent.click(screen.getByRole("button", { name: "Run" }));

  await screen.findByRole("heading", { level: 2, name: "Shortened by Claude Haiku 5.5" });
  await screen.findByRole("heading", { level: 2, name: "Answered by GPT-6.3-Astra" });
  await screen.findByRole("heading", { level: 2, name: "Written out by Claude Haiku 5.5" });

  expect(screen.getByText("Full final answer.")).toBeTruthy();
  expect(screen.getByText("Smart model: 44 tokens read, 33 written.")).toBeTruthy();
  expect(screen.getByRole("button", { name: "Run again" })).toBeTruthy();

  // What was sent: Claude has no Codex line; Codex step includes the exact line.
  const stepItems = screen.getAllByRole("listitem");
  expect(stepItems).toHaveLength(3);
  expect(stepItems[0]!.textContent).not.toContain("Codex adds its own instructions");
  expect(stepItems[1]!.textContent).toContain(
    "Codex adds its own instructions, which ZipThink cannot show. They are included in the token count.",
  );
  expect(within(stepItems[1]!).getByText("Answer briefly.")).toBeTruthy();

  // Copy answer.
  fireEvent.click(screen.getByRole("button", { name: "Copy answer" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith("Full final answer."));
  await screen.findByRole("button", { name: "Copied" });

  // Prompt and answers must never be stored in localStorage, sessionStorage, or URL.
  expect(JSON.stringify(window.localStorage)).not.toContain("ZXQ-99");
  expect(JSON.stringify(window.localStorage)).not.toContain("Full final answer");
  expect(JSON.stringify(window.sessionStorage)).not.toContain("ZXQ-99");
  expect(window.location.href).not.toContain("ZXQ-99");

  expect(server.thinkBodies).toEqual([
    {
      prompt: promptText,
      cheap: { account: "claude", model: "haiku" },
      smart: { account: "codex", model: "gpt-6.3-astra" },
    },
  ]);
});

test("model picker drops vanished stored model from localStorage and saves new choices", async () => {
  window.localStorage.setItem(
    MODELS_STORAGE_KEY,
    JSON.stringify({ cheap: "codex:gpt-6-luna", smart: "claude:gone" }),
  );
  setupServer({ accounts: [CLAUDE_ACCOUNT, SIGNED_OUT_CODEX] });

  render(<App />);
  const cheapSelect = (await screen.findByLabelText("Cheap")) as HTMLSelectElement;
  const smartSelect = screen.getByLabelText("Smart") as HTMLSelectElement;
  await waitFor(() => {
    expect(cheapSelect.value).toBe("claude:haiku");
    expect(smartSelect.value).toBe("claude:opus");
  });

  const saved = JSON.parse(window.localStorage.getItem(MODELS_STORAGE_KEY)!) as {
    cheap?: string;
    smart?: string;
  };
  expect(saved).toEqual({ cheap: "claude:haiku", smart: "claude:opus" });

  fireEvent.change(cheapSelect, { target: { value: "claude:opus" } });
  expect(JSON.parse(window.localStorage.getItem(MODELS_STORAGE_KEY)!)).toEqual({
    cheap: "claude:opus",
    smart: "claude:opus",
  });
});

test("omitted usage never shows zero and kept_original displays note", async () => {
  setupServer({
    onThink: () =>
      sseResponse([
        {
          event: "step_started",
          data: {
            step: "shorten",
            account: "claude",
            model: "haiku",
            instructions: "Shorten.",
            input: "Short question",
          },
        },
        {
          event: "step_done",
          data: {
            step: "shorten",
            text: "Short question",
            model: null,
            usage: null,
            ms: 400,
            note: "kept_original",
          },
        },
        {
          event: "step_started",
          data: {
            step: "think",
            account: "codex",
            model: "gpt-6.3-astra",
            instructions: "Answer.",
            input: "Short question",
          },
        },
        {
          event: "step_done",
          data: {
            step: "think",
            text: "Yes.",
            model: null,
            usage: null,
            ms: 800,
            note: null,
          },
        },
        {
          event: "step_started",
          data: {
            step: "expand",
            account: "claude",
            model: "haiku",
            instructions: "Expand.",
            input: "Yes.",
          },
        },
        {
          event: "step_done",
          data: {
            step: "expand",
            text: "Yes, it is.",
            model: null,
            usage: null,
            ms: 600,
            note: null,
          },
        },
        { event: "done", data: {} },
      ]),
  });

  render(<App />);
  fireEvent.change(await screen.findByLabelText("Your prompt"), {
    target: { value: "Short question" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Run" }));

  await screen.findByText("Not shorter, so your original prompt was used.");
  expect(screen.queryByText(/tokens/)).toBeNull();
  expect(screen.queryByText(/Smart model:/)).toBeNull();
});

test("model text with img onerror and script renders strictly as plain text", async () => {
  const payload = `<img src=x onerror="window.__ztXss=1"><script>window.__ztXss=2</script>\nSecond line`;
  setupServer({
    onThink: () =>
      sseResponse([
        {
          event: "step_started",
          data: {
            step: "shorten",
            account: "claude",
            model: "haiku",
            instructions: "Shorten",
            input: "test",
          },
        },
        {
          event: "step_done",
          data: {
            step: "shorten",
            text: payload,
            model: "haiku",
            usage: null,
            ms: 100,
            note: null,
          },
        },
        {
          event: "step_started",
          data: {
            step: "think",
            account: "codex",
            model: "gpt-6.3-astra",
            instructions: "Think",
            input: payload,
          },
        },
        {
          event: "step_done",
          data: {
            step: "think",
            text: payload,
            model: "gpt-6.3-astra",
            usage: null,
            ms: 100,
            note: null,
          },
        },
        {
          event: "step_started",
          data: {
            step: "expand",
            account: "claude",
            model: "haiku",
            instructions: "Expand",
            input: payload,
          },
        },
        {
          event: "step_done",
          data: {
            step: "expand",
            text: payload,
            model: "haiku",
            usage: null,
            ms: 100,
            note: null,
          },
        },
        { event: "done", data: {} },
      ]),
  });

  const { container } = render(<App />);
  fireEvent.change(await screen.findByLabelText("Your prompt"), { target: { value: "test" } });
  fireEvent.click(screen.getByRole("button", { name: "Run" }));

  await screen.findByRole("heading", { level: 2, name: "Written out by Claude Haiku 5.5" });
  expect(container.querySelector("img")).toBeNull();
  expect(container.querySelector("script")).toBeNull();
  expect((window as unknown as Record<string, unknown>).__ztXss).toBeUndefined();
  const outs = Array.from(container.querySelectorAll("ol.steps .out"));
  expect(outs).toHaveLength(3);
  for (const out of outs) {
    expect(out.textContent).toContain("<img src=x onerror=");
    expect(out.textContent).toContain("<script>window.__ztXss=2</script>");
  }
});

test("Ctrl+Enter submits, focus stays on start, Stop aborts and keeps text, live region omits deltas", async () => {
  const sse = controllableSse();
  const server = setupServer({
    onThink: () => sse.response,
  });

  render(<App />);
  const textarea = (await screen.findByLabelText("Your prompt")) as HTMLTextAreaElement;
  textarea.focus();
  fireEvent.change(textarea, { target: { value: "Check stop" } });
  fireEvent.keyDown(textarea, { key: "Enter", ctrlKey: true });

  await waitFor(() => expect(server.calls).toContain("POST /zipthink/v1/think"));
  expect(document.activeElement).toBe(textarea);
  expect(textarea.readOnly).toBe(true);

  const liveRegion = document.querySelector('[aria-live="polite"]')!;
  await act(async () => {
    sse.send("step_started", {
      step: "shorten",
      account: "claude",
      model: "haiku",
      instructions: "Shorten",
      input: "Check stop",
    });
    sse.send("delta", { step: "shorten", text: "SECRET_DELTA_ONE " });
    sse.send("delta", { step: "shorten", text: "SECRET_DELTA_TWO" });
  });

  await screen.findByText(/SECRET_DELTA_ONE SECRET_DELTA_TWO/);
  expect(liveRegion.textContent).toBe("Claude Haiku 5.5 is shortening your prompt.");
  expect(liveRegion.textContent).not.toContain("SECRET_DELTA");

  const stopButton = screen.getByRole("button", { name: "Stop" });
  fireEvent.click(stopButton);

  expect(server.getLastSignal()?.aborted).toBe(true);
  await screen.findByRole("heading", { level: 2, name: "Claude Haiku 5.5 stopped" });
  expect(screen.getByText(/SECRET_DELTA_ONE SECRET_DELTA_TWO/)).toBeTruthy();
  expect(screen.getAllByRole("heading", { level: 2, name: "Not run" })).toHaveLength(2);
  expect(textarea.readOnly).toBe(false);
  expect(textarea.value).toBe("Check stop");
});

test("failure in step 2 moves focus to alert, keeps step 1, marks step 3 Not run, and offers Connect for not_connected", async () => {
  const server = setupServer({
    onThink: () =>
      sseResponse([
        {
          event: "step_started",
          data: {
            step: "shorten",
            account: "claude",
            model: "haiku",
            instructions: "Shorten",
            input: "hi",
          },
        },
        {
          event: "step_done",
          data: {
            step: "shorten",
            text: "hi short",
            model: "haiku",
            usage: { input_tokens: 10, cached_input_tokens: 0, output_tokens: 5 },
            ms: 300,
            note: null,
          },
        },
        {
          event: "step_started",
          data: {
            step: "think",
            account: "codex",
            model: "gpt-6.3-astra",
            instructions: "Think",
            input: "hi short",
          },
        },
        {
          event: "failed",
          data: {
            step: "think",
            reason: "not_connected",
            message: "Codex is signed out. Connect it to continue.",
          },
        },
      ]),
  });
  vi.spyOn(window, "open").mockReturnValue(null);

  render(<App />);
  const textarea = (await screen.findByLabelText("Your prompt")) as HTMLTextAreaElement;
  fireEvent.change(textarea, { target: { value: "hi" } });
  fireEvent.click(screen.getByRole("button", { name: "Run" }));

  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toBe("Codex is signed out. Connect it to continue.");
  await waitFor(() => expect(document.activeElement).toBe(alert));
  const items = screen.getAllByRole("listitem");
  expect(items[0]?.querySelector(".out")?.textContent).toBe("hi short");
  expect(screen.getByRole("heading", { level: 2, name: "Not run" })).toBeTruthy();
  expect(textarea.value).toBe("hi");

  fireEvent.click(screen.getByRole("button", { name: "Connect Codex" }));
  await waitFor(() => expect(server.calls).toContain("POST /zipthink/v1/accounts/codex/login"));
});

test("leaving the page aborts an active run", async () => {
  const sse = controllableSse();
  const server = setupServer({
    onThink: () => sse.response,
  });

  render(<App />);
  fireEvent.change(await screen.findByLabelText("Your prompt"), {
    target: { value: "Navigate away" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await waitFor(() => expect(server.calls).toContain("POST /zipthink/v1/think"));
  expect(server.getLastSignal()?.aborted).toBe(false);

  fireEvent.click(screen.getByRole("link", { name: "Advanced" }));
  await waitFor(() => expect(server.getLastSignal()?.aborted).toBe(true));
});

test("batches multiple streaming deltas into a single animation frame", async () => {
  const sse = controllableSse();
  setupServer({ onThink: () => sse.response });

  const queued: FrameRequestCallback[] = [];
  vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb) => {
    queued.push(cb);
    return queued.length;
  });
  vi.spyOn(window, "cancelAnimationFrame").mockImplementation(() => {});

  render(<App />);
  fireEvent.change(await screen.findByLabelText("Your prompt"), {
    target: { value: "Batch test" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Run" }));

  await act(async () => {
    sse.send("step_started", {
      step: "shorten",
      account: "claude",
      model: "haiku",
      instructions: "Shorten",
      input: "Batch test",
    });
  });

  await screen.findByRole("heading", { level: 2, name: "Claude Haiku 5.5 is shortening your prompt" });

  await act(async () => {
    for (let i = 0; i < 20; i += 1) {
      sse.send("delta", { step: "shorten", text: `tok${i} ` });
    }
    await Promise.resolve();
  });

  // Only one animation frame scheduled for all 20 deltas, and not yet flushed.
  expect(queued.length).toBeLessThanOrEqual(1);
  if (queued.length === 1) {
    expect(screen.queryByText(/tok19/)).toBeNull();
    await act(async () => {
      queued.shift()!(16);
    });
  }
  expect(screen.getByText(/tok0 tok1 .*tok19/)).toBeTruthy();
});

test("empty prompt after a finished run sets form error and leaves steps untouched", async () => {
  setupServer({});
  render(<App />);
  const textarea = (await screen.findByLabelText("Your prompt")) as HTMLTextAreaElement;
  fireEvent.change(textarea, { target: { value: "First question" } });
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await screen.findByRole("heading", { level: 2, name: "Written out by Claude Haiku 5.5" });
  expect(screen.getByText("Full final answer.")).toBeTruthy();

  fireEvent.change(textarea, { target: { value: "   " } });
  fireEvent.click(screen.getByRole("button", { name: "Run again" }));

  const formErr = await screen.findByRole("alert");
  expect(formErr.textContent).toBe("Enter a prompt before running.");
  expect(screen.getByRole("heading", { level: 2, name: "Written out by Claude Haiku 5.5" })).toBeTruthy();
  expect(screen.getByText("Full final answer.")).toBeTruthy();
  expect(screen.queryByRole("heading", { level: 2, name: /did not write it out/ })).toBeNull();
});

test("connecting a second account keeps prompt and active run alive, hides duplicate h1, and restores focus", async () => {
  let accounts: AccountStatus[] = [CLAUDE_ACCOUNT, SIGNED_OUT_CODEX];
  const sse = controllableSse();
  window.history.replaceState(null, "", "/");
  vi.spyOn(window, "open").mockReturnValue(null);

  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    const method = init.method ?? "GET";
    if (path === "/zipthink/v1/session" && method === "GET") {
      return json(200, {
        project_id: "project-one",
        csrf_token: "csrf-token-in-memory",
        expires_in_seconds: 3600,
      });
    }
    if (path === "/zipthink/v1/accounts" && method === "GET") {
      return json(200, { accounts });
    }
    if (path === "/zipthink/v1/accounts/codex/login" && method === "POST") {
      accounts = [CLAUDE_ACCOUNT, { id: "codex", state: "signing_in", login_id: "login-2", models: [] }];
      return json(200, { login_id: "login-2", url: "https://auth.openai.com/oauth/authorize?ok=1" });
    }
    if (path === "/zipthink/v1/accounts/codex/login" && method === "DELETE") {
      accounts = [CLAUDE_ACCOUNT, SIGNED_OUT_CODEX];
      return json(200, { accounts });
    }
    if (path === "/zipthink/v1/think" && method === "POST") {
      return sse.response;
    }
    return json(404);
  });

  render(<App />);
  const textarea = (await screen.findByLabelText("Your prompt")) as HTMLTextAreaElement;
  fireEvent.change(textarea, { target: { value: "Keep this prompt" } });
  fireEvent.click(screen.getByRole("button", { name: "Run" }));

  await act(async () => {
    sse.send("step_started", {
      step: "shorten",
      account: "claude",
      model: "haiku",
      instructions: "Shorten",
      input: "Keep this prompt",
    });
    sse.send("delta", { step: "shorten", text: "Part one " });
  });
  await screen.findByText(/Part one/);

  // Open sign-in for Codex via the accounts pill while run is active.
  fireEvent.click(
    screen.getByRole("button", { name: "Accounts: Claude connected, Codex not connected" }),
  );
  fireEvent.click(screen.getByRole("button", { name: "Connect Codex" }));
  await screen.findByRole("heading", { level: 1, name: "Finish signing in to Codex" });
  expect(screen.getAllByRole("heading", { level: 1 }).filter((el) => !el.closest("[hidden]"))).toHaveLength(1);

  // Stream continues while the panel is hidden.
  await act(async () => {
    sse.send("delta", { step: "shorten", text: "part two" });
  });

  // Cancel sign-in and verify prompt, streaming text, and focus return.
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  await waitFor(() => {
    expect(screen.getByLabelText("Your prompt").closest("[hidden]")).toBeNull();
  });
  expect((screen.getByLabelText("Your prompt") as HTMLTextAreaElement).value).toBe("Keep this prompt");
  expect(screen.getByText(/Part one part two/)).toBeTruthy();
  await waitFor(() => expect(document.activeElement).toBe(screen.getByLabelText("Your prompt")));
});

test("Connect button after not_connected failure keeps prompt and step 1", async () => {
  let accounts: AccountStatus[] = [CLAUDE_ACCOUNT, SIGNED_OUT_CODEX];
  window.history.replaceState(null, "", "/");
  vi.spyOn(window, "open").mockReturnValue(null);

  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    const method = init.method ?? "GET";
    if (path === "/zipthink/v1/session" && method === "GET") {
      return json(200, {
        project_id: "project-one",
        csrf_token: "csrf-token-in-memory",
        expires_in_seconds: 3600,
      });
    }
    if (path === "/zipthink/v1/accounts" && method === "GET") {
      return json(200, { accounts });
    }
    if (path === "/zipthink/v1/accounts/codex/login" && method === "POST") {
      accounts = [CLAUDE_ACCOUNT, { id: "codex", state: "signing_in", login_id: "login-3", models: [] }];
      return json(200, { login_id: "login-3", url: "https://auth.openai.com/oauth/authorize?ok=1" });
    }
    if (path === "/zipthink/v1/accounts/codex/login" && method === "DELETE") {
      accounts = [CLAUDE_ACCOUNT, SIGNED_OUT_CODEX];
      return json(200, { accounts });
    }
    if (path === "/zipthink/v1/think" && method === "POST") {
      return sseResponse([
        {
          event: "step_started",
          data: { step: "shorten", account: "claude", model: "haiku", instructions: "Shorten", input: "Saved" },
        },
        {
          event: "step_done",
          data: { step: "shorten", text: "Saved short", model: "haiku", usage: null, ms: 200, note: null },
        },
        {
          event: "step_started",
          data: { step: "think", account: "codex", model: "gpt-6.3-astra", instructions: "Think", input: "Saved short" },
        },
        {
          event: "failed",
          data: { step: "think", reason: "not_connected", message: "Codex is signed out." },
        },
      ]);
    }
    return json(404);
  });

  render(<App />);
  const textarea = (await screen.findByLabelText("Your prompt")) as HTMLTextAreaElement;
  fireEvent.change(textarea, { target: { value: "Saved" } });
  fireEvent.click(screen.getByRole("button", { name: "Run" }));

  await screen.findByRole("alert");
  fireEvent.click(screen.getByRole("button", { name: "Connect Codex" }));
  await screen.findByRole("heading", { level: 1, name: "Finish signing in to Codex" });
  expect(screen.getAllByRole("heading", { level: 1 }).filter((el) => !el.closest("[hidden]"))).toHaveLength(1);

  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  await waitFor(() => {
    expect(screen.getByLabelText("Your prompt").closest("[hidden]")).toBeNull();
  });
  expect((screen.getByLabelText("Your prompt") as HTMLTextAreaElement).value).toBe("Saved");
  expect(screen.getAllByRole("listitem")[0]?.querySelector(".out")?.textContent).toBe("Saved short");
  expect(screen.getByRole("alert").textContent).toBe("Codex is signed out.");
});
