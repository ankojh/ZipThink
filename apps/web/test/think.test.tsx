import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

import { App } from "../src/App";
import {
  buildModelOptions,
  createInitialRunState,
  formatStepMeta,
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

function installDialogPolyfill() {
  if (!("showModal" in HTMLDialogElement.prototype)) {
    Object.defineProperty(HTMLDialogElement.prototype, "showModal", {
      configurable: true,
      value: function showModal(this: HTMLDialogElement) {
        this.setAttribute("open", "");
      },
    });
  }
  if (!("close" in HTMLDialogElement.prototype)) {
    Object.defineProperty(HTMLDialogElement.prototype, "close", {
      configurable: true,
      value: function close(this: HTMLDialogElement) {
        if (!this.hasAttribute("open")) return;
        this.removeAttribute("open");
        this.dispatchEvent(new Event("close"));
      },
    });
  }
}

function json(status: number, body?: unknown): Response {
  return new Response(body === undefined ? null : JSON.stringify(body), {
    status,
    headers: body === undefined ? undefined : { "content-type": "application/json" },
  });
}

function sseResponse(events: { event: string; data: unknown }[]): Response {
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
  installDialogPolyfill();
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
  const both = resolveModelSelection([CLAUDE_ACCOUNT, CODEX_ACCOUNT], {});
  expect(both).toEqual({
    cheap: "claude:haiku",
    smart: "codex:gpt-6.3-astra",
    droppedStored: false,
  });

  const onlyClaude = resolveModelSelection([CLAUDE_ACCOUNT, SIGNED_OUT_CODEX], {});
  expect(onlyClaude).toEqual({
    cheap: "claude:haiku",
    smart: "claude:opus",
    droppedStored: false,
  });

  const dropped = resolveModelSelection([CLAUDE_ACCOUNT, SIGNED_OUT_CODEX], {
    cheap: "codex:gpt-6-luna",
    smart: "claude:deleted-model",
  });
  expect(dropped).toEqual({
    cheap: "claude:haiku",
    smart: "claude:opus",
    droppedStored: true,
  });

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
  expect(state.announcement).toBe("Claude Haiku 5.5 is shortening it.");

  state = thinkReducer(state, { type: "deltas", chunks: { shorten: "hel" } });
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
  expect(formatStepMeta(state.steps[0], 1500)).toBe("0.5 s");
  expect(formatStepMeta(state.steps[0], 1500)).not.toContain("token");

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
    nowMs: 1000,
  });
  running = thinkReducer(running, { type: "deltas", chunks: { shorten: "partial" } });
  running = thinkReducer(running, { type: "stop", nowMs: 1900 });
  expect(running.phase).toBe("stopped");
  expect(running.steps[0].status).toBe("stopped");
  expect(running.steps[0].text).toBe("partial");
  expect(formatStepMeta(running.steps[0], 1900)).toBe("0.9 s");
  expect(running.steps[1].status).toBe("not_run");
  expect(running.steps[2].status).toBe("not_run");
});

test("runs all 3 steps, opens native dialog with Codex note, copies answer, resets, and never stores prompt", async () => {
  const server = setupServer({});
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText },
  });

  render(<App />);
  await screen.findByRole("heading", { level: 1, name: "What do you want to know?" });

  const promptText = "Why did CI fail yesterday? Secret phrase ZXQ-99.";
  const textarea = screen.getByLabelText("Your prompt") as HTMLTextAreaElement;
  fireEvent.change(textarea, { target: { value: promptText } });

  const cheapSelect = screen.getByLabelText("Cheap model") as HTMLSelectElement;
  const smartSelect = screen.getByLabelText("Smart model") as HTMLSelectElement;
  expect(cheapSelect.value).toBe("claude:haiku");
  expect(smartSelect.value).toBe("codex:gpt-6.3-astra");
  expect(screen.getByText("Claude Haiku 5.5", { selector: ".back-to" })).toBeTruthy();

  fireEvent.click(screen.getByRole("button", { name: "Run" }));

  await screen.findByRole("heading", { level: 2, name: "Claude Haiku 5.5 shortened it" });
  await screen.findByRole("heading", { level: 2, name: "GPT-6.3-Astra answered" });
  await screen.findByRole("heading", { level: 2, name: "Claude Haiku 5.5 wrote it out" });

  expect(screen.getByText("Full final answer.")).toBeTruthy();
  expect(screen.queryByText(/Smart model:/)).toBeNull();
  expect(screen.getByRole("button", { name: "Run again" })).toBeTruthy();

  // What was sent: Claude has no Codex line; Codex step includes the exact line.
  const sentButtons = screen.getAllByRole("button", { name: "What was sent" });
  expect(sentButtons).toHaveLength(3);

  sentButtons[0]!.focus();
  fireEvent.click(sentButtons[0]!);
  const dialog1 = screen.getByRole("dialog", { name: "Sent to Claude Haiku 5.5" });
  expect(dialog1.textContent).toContain("Shorten carefully.");
  expect(dialog1.textContent).not.toContain("Codex adds its own instructions");
  fireEvent.click(within(dialog1).getByRole("button", { name: "Close" }));
  await waitFor(() => expect(document.activeElement).toBe(sentButtons[0]));

  sentButtons[1]!.focus();
  fireEvent.click(sentButtons[1]!);
  const dialog2 = screen.getByRole("dialog", { name: "Sent to GPT-6.3-Astra" });
  expect(dialog2.textContent).toContain("Answer briefly.");
  expect(dialog2.textContent).toContain(
    "Codex adds its own instructions, which ZipThink cannot show. They are included in the token count.",
  );
  // Closing dialog fires close event (same path as Escape) and restores focus to trigger.
  (dialog2 as HTMLDialogElement).close();
  await waitFor(() => expect(document.activeElement).toBe(sentButtons[1]));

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

  // Ask something else clears prompt and run, goes back to idle, focuses textarea.
  fireEvent.click(screen.getByRole("button", { name: "Ask something else" }));
  await screen.findByRole("heading", { level: 1, name: "What do you want to know?" });
  expect(textarea.value).toBe("");
  expect(screen.queryByRole("list")).toBeNull();
  await waitFor(() => expect(document.activeElement).toBe(textarea));
});

test("parts appear only when their step starts and orb moves once smart model emits text", async () => {
  const sse = controllableSse();
  setupServer({ onThink: () => sse.response });

  const { container } = render(<App />);
  fireEvent.change(await screen.findByLabelText("Your prompt"), {
    target: { value: "Progressive flow" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Run" }));

  // Before first step_started: no taper, no core, no listitems.
  expect(container.querySelectorAll("li.flow-step")).toHaveLength(0);
  expect(container.querySelectorAll(".taper")).toHaveLength(0);
  expect(container.querySelectorAll(".core")).toHaveLength(0);

  await act(async () => {
    sse.send("step_started", {
      step: "shorten",
      account: "claude",
      model: "haiku",
      instructions: "Shorten",
      input: "Progressive flow",
    });
  });
  expect(container.querySelectorAll("li.flow-step")).toHaveLength(1);
  expect(container.querySelectorAll(".taper")).toHaveLength(1);
  expect(container.querySelector(".sheet.open-below")).toBeTruthy();
  expect(container.querySelector(".core.ends")).toBeTruthy();

  await act(async () => {
    sse.send("step_done", {
      step: "shorten",
      text: "Short",
      model: "haiku",
      usage: null,
      ms: 200,
      note: null,
    });
    sse.send("step_started", {
      step: "think",
      account: "codex",
      model: "gpt-6.3-astra",
      instructions: "Think",
      input: "Short",
    });
  });
  // Thinking before first delta: big centered orb.
  expect(container.querySelectorAll("li.flow-step")).toHaveLength(2);
  expect(container.querySelectorAll(".taper")).toHaveLength(1);
  expect(container.querySelector(".mind.big .orb.live.orb-big")).toBeTruthy();
  expect(screen.getByRole("heading", { level: 2, name: /GPT-6\.3-Astra is thinking/ })).toBeTruthy();

  await act(async () => {
    sse.send("delta", { step: "think", text: "Answer chunk" });
  });
  await screen.findByText("Answer chunk");
  expect(container.querySelector(".mind.big")).toBeNull();
  expect(container.querySelector(".mind .orb.live")).toBeTruthy();

  await act(async () => {
    sse.send("step_done", {
      step: "think",
      text: "Answer chunk",
      model: "gpt-6.3-astra",
      usage: null,
      ms: 500,
      note: null,
    });
    sse.send("step_started", {
      step: "expand",
      account: "claude",
      model: "haiku",
      instructions: "Expand",
      input: "Answer chunk",
    });
  });
  expect(container.querySelectorAll("li.flow-step")).toHaveLength(3);
  expect(container.querySelectorAll(".taper")).toHaveLength(2);
  expect(container.querySelector(".sheet.open-above")).toBeTruthy();
  expect(container.querySelector(".core.ends")).toBeNull();
});

test("model picker drops vanished stored model from localStorage and saves new choices", async () => {
  window.localStorage.setItem(
    MODELS_STORAGE_KEY,
    JSON.stringify({ cheap: "codex:gpt-6-luna", smart: "claude:gone" }),
  );
  setupServer({ accounts: [CLAUDE_ACCOUNT, SIGNED_OUT_CODEX] });

  render(<App />);
  const cheapSelect = (await screen.findByLabelText("Cheap model")) as HTMLSelectElement;
  const smartSelect = screen.getByLabelText("Smart model") as HTMLSelectElement;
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

test("omitted usage never shows zero and kept_original displays note in taper", async () => {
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

  await screen.findByRole("heading", { level: 2, name: "Claude Haiku 5.5 kept it as it is" });
  expect(screen.getByText("already short · 0.4 s")).toBeTruthy();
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

  await screen.findByRole("heading", { level: 2, name: "Claude Haiku 5.5 wrote it out" });
  expect(container.querySelector("img")).toBeNull();
  expect(container.querySelector("script")).toBeNull();
  expect((window as unknown as Record<string, unknown>).__ztXss).toBeUndefined();
  const outs = [
    container.querySelector("p.in")!,
    container.querySelector("p.back")!,
    container.querySelector("p.answer")!,
  ];
  for (const out of outs) {
    expect(out.textContent).toContain("<img src=x onerror=");
    expect(out.textContent).toContain("<script>window.__ztXss=2</script>");
  }
});

test("Ctrl+Enter submits, focus stays on start, Stop in each step keeps text, hides later parts, and offers Ask something else", async () => {
  for (const stopAt of ["shorten", "think", "expand"] as const) {
    cleanup();
    const sse = controllableSse();
    const server = setupServer({ onThink: () => sse.response });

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
      sse.send("delta", { step: "shorten", text: "SHORT_PART" });
    });

    if (stopAt !== "shorten") {
      await act(async () => {
        sse.send("step_done", {
          step: "shorten",
          text: "SHORT_PART",
          model: "haiku",
          usage: null,
          ms: 100,
          note: null,
        });
        sse.send("step_started", {
          step: "think",
          account: "codex",
          model: "gpt-6.3-astra",
          instructions: "Think",
          input: "SHORT_PART",
        });
        sse.send("delta", { step: "think", text: "THINK_PART" });
      });
    }

    if (stopAt === "expand") {
      await act(async () => {
        sse.send("step_done", {
          step: "think",
          text: "THINK_PART",
          model: "gpt-6.3-astra",
          usage: null,
          ms: 100,
          note: null,
        });
        sse.send("step_started", {
          step: "expand",
          account: "claude",
          model: "haiku",
          instructions: "Expand",
          input: "THINK_PART",
        });
        sse.send("delta", { step: "expand", text: "EXPAND_PART" });
      });
    }

    const expectedDelta =
      stopAt === "shorten" ? "SHORT_PART" : stopAt === "think" ? "THINK_PART" : "EXPAND_PART";
    await screen.findByText(new RegExp(expectedDelta));
    expect(liveRegion.textContent).not.toContain(expectedDelta);

    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    expect(server.getLastSignal()?.aborted).toBe(true);

    const expectedModel = stopAt === "think" ? "GPT-6.3-Astra" : "Claude Haiku 5.5";
    await screen.findByRole("heading", { level: 2, name: `${expectedModel} stopped` });
    expect(screen.getByText(new RegExp(expectedDelta))).toBeTruthy();
    expect(screen.queryByRole("heading", { level: 2, name: "Not run" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Copy answer" })).toBeNull();
    expect(screen.getByRole("button", { name: "Ask something else" })).toBeTruthy();
    const expectedCount = stopAt === "shorten" ? 1 : stopAt === "think" ? 2 : 3;
    expect(screen.getAllByRole("listitem")).toHaveLength(expectedCount);
    expect(textarea.readOnly).toBe(false);
    expect(textarea.value).toBe("Check stop");
  }
});

test("failure in each of the 3 steps keeps partial text above message, hides later parts, omits Copy, and offers Ask something else and Connect", async () => {
  for (const failAt of ["shorten", "think", "expand"] as const) {
    cleanup();
    const events: { event: string; data: unknown }[] = [
      {
        event: "step_started",
        data: { step: "shorten", account: "claude", model: "haiku", instructions: "S", input: "hi" },
      },
    ];
    if (failAt === "shorten") {
      events.push(
        { event: "delta", data: { step: "shorten", text: "partial shorten" } },
        {
          event: "failed",
          data: { step: "shorten", reason: "not_connected", message: "Claude is signed out." },
        },
      );
    } else {
      events.push(
        {
          event: "step_done",
          data: { step: "shorten", text: "hi short", model: "haiku", usage: null, ms: 200, note: null },
        },
        {
          event: "step_started",
          data: { step: "think", account: "codex", model: "gpt-6.3-astra", instructions: "T", input: "hi short" },
        },
      );
      if (failAt === "think") {
        events.push(
          { event: "delta", data: { step: "think", text: "partial think" } },
          {
            event: "failed",
            data: { step: "think", reason: "not_connected", message: "Codex is signed out." },
          },
        );
      } else {
        events.push(
          {
            event: "step_done",
            data: { step: "think", text: "hi answer", model: "gpt-6.3-astra", usage: null, ms: 300, note: null },
          },
          {
            event: "step_started",
            data: { step: "expand", account: "claude", model: "haiku", instructions: "E", input: "hi answer" },
          },
          { event: "delta", data: { step: "expand", text: "partial answer" } },
          {
            event: "failed",
            data: { step: "expand", reason: "not_connected", message: "Claude is signed out." },
          },
        );
      }
    }

    const server = setupServer({ onThink: () => sseResponse(events) });
    vi.spyOn(window, "open").mockReturnValue(null);

    render(<App />);
    const textarea = (await screen.findByLabelText("Your prompt")) as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: "hi" } });
    fireEvent.click(screen.getByRole("button", { name: "Run" }));

    const alert = await screen.findByRole("alert");
    await waitFor(() => expect(document.activeElement).toBe(alert));
    expect(screen.queryByRole("heading", { level: 2, name: "Not run" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Copy answer" })).toBeNull();
    expect(screen.getByRole("button", { name: "Ask something else" })).toBeTruthy();

    const expectedCount = failAt === "shorten" ? 1 : failAt === "think" ? 2 : 3;
    expect(screen.getAllByRole("listitem")).toHaveLength(expectedCount);
    const partialText =
      failAt === "shorten"
        ? "partial shorten"
        : failAt === "think"
          ? "partial think"
          : "partial answer";
    const partialNode = screen.getByText(partialText);
    expect(
      Boolean(partialNode.compareDocumentPosition(alert) & Node.DOCUMENT_POSITION_FOLLOWING),
    ).toBe(true);

    if (failAt !== "expand") {
      expect(alert.textContent).toContain("The run ended here.");
    }
    if (failAt !== "shorten") {
      expect(screen.getByText("hi short")).toBeTruthy();
    }
    if (failAt === "expand") {
      expect(screen.getByText("hi answer")).toBeTruthy();
    }
    expect(textarea.value).toBe("hi");

    const connectName = failAt === "think" ? "Connect Codex" : "Connect Claude";
    const connectPath =
      failAt === "think"
        ? "POST /zipthink/v1/accounts/codex/login"
        : "POST /zipthink/v1/accounts/claude/login";
    fireEvent.click(screen.getByRole("button", { name: connectName }));
    await waitFor(() => expect(server.calls).toContain(connectPath));
  }
});

test("leaving the page aborts an active run", async () => {
  const sse = controllableSse();
  const server = setupServer({ onThink: () => sse.response });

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

  await screen.findByRole("heading", { level: 2, name: "Claude Haiku 5.5 is shortening it" });

  await act(async () => {
    for (let i = 0; i < 20; i += 1) {
      sse.send("delta", { step: "shorten", text: `tok${i} ` });
    }
    await Promise.resolve();
  });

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
  await screen.findByRole("heading", { level: 2, name: "Claude Haiku 5.5 wrote it out" });
  expect(screen.getByText("Full final answer.")).toBeTruthy();

  fireEvent.change(textarea, { target: { value: "   " } });
  fireEvent.click(screen.getByRole("button", { name: "Run again" }));

  const formErr = await screen.findByRole("alert");
  expect(formErr.textContent).toBe("Enter a prompt before running.");
  expect(screen.getByRole("heading", { level: 2, name: "Claude Haiku 5.5 wrote it out" })).toBeTruthy();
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

  fireEvent.click(
    screen.getByRole("button", { name: "Accounts: Claude connected, Codex not connected" }),
  );
  fireEvent.click(screen.getByRole("button", { name: "Connect Codex" }));
  await screen.findByRole("heading", { level: 1, name: "Finish signing in to Codex" });
  expect(screen.getAllByRole("heading", { level: 1 }).filter((el) => !el.closest("[hidden]"))).toHaveLength(1);

  await act(async () => {
    sse.send("delta", { step: "shorten", text: "part two" });
  });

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
  expect(screen.getByText("Saved short")).toBeTruthy();
  expect(screen.getByRole("alert").textContent).toContain("Codex is signed out.");
});

test("reduced motion skips the Run glide animation", async () => {
  const animateSpy = vi.fn();
  Object.defineProperty(HTMLElement.prototype, "animate", {
    configurable: true,
    value: animateSpy,
  });
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    value: vi.fn().mockImplementation((q: string) => ({
      matches: q.includes("prefers-reduced-motion: reduce"),
      media: q,
      addEventListener: () => {},
      removeEventListener: () => {},
    })),
  });

  setupServer({});
  render(<App />);
  const textarea = await screen.findByLabelText("Your prompt");
  fireEvent.change(textarea, { target: { value: "Quiet motion" } });
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await screen.findByRole("heading", { level: 2, name: "Claude Haiku 5.5 wrote it out" });
  expect(animateSpy).not.toHaveBeenCalled();
});

test("long prompt (>9 lines) and completed steps (>18 lines) fold with Show all / Show less; scroll resets to top and focus after run unfolds prompt", async () => {
  const scrollHeightSpy = vi
    .spyOn(HTMLElement.prototype, "scrollHeight", "get")
    .mockImplementation(function (this: HTMLElement) {
      const text =
        this instanceof HTMLTextAreaElement ? this.value : (this.textContent ?? "");
      const lines = text.split("\n").length;
      if (this.id === "zt-prompt") return lines * 25.5;
      if (this.classList.contains("in")) return lines * 25.5;
      if (this.classList.contains("back")) return lines * 25.5;
      if (this.classList.contains("answer")) return lines * 25.5;
      return 0;
    });

  let sse = controllableSse();
  setupServer({
    onThink: () => {
      sse = controllableSse();
      return sse.response;
    },
  });

  render(<App />);
  const textarea = (await screen.findByLabelText("Your prompt")) as HTMLTextAreaElement;
  // 8 lines must NOT fold (threshold is >9 lines).
  fireEvent.change(textarea, { target: { value: Array(8).fill("Line").join("\n") } });
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  expect(screen.queryByRole("button", { name: "Show all" })).toBeNull();
  await act(async () => {
    sse.send("step_started", {
      step: "shorten",
      account: "claude",
      model: "haiku",
      instructions: "S",
      input: "p",
    });
    sse.send("step_done", {
      step: "shorten",
      text: "short",
      model: "haiku",
      usage: null,
      ms: 100,
      note: null,
    });
    sse.send("step_started", {
      step: "think",
      account: "codex",
      model: "gpt-6.3-astra",
      instructions: "T",
      input: "short",
    });
    sse.send("step_done", {
      step: "think",
      text: "brief",
      model: "gpt-6.3-astra",
      usage: null,
      ms: 100,
      note: null,
    });
    sse.send("step_started", {
      step: "expand",
      account: "claude",
      model: "haiku",
      instructions: "E",
      input: "brief",
    });
    sse.send("step_done", {
      step: "expand",
      text: "final",
      model: "haiku",
      usage: null,
      ms: 100,
      note: null,
    });
    sse.send("done", {});
  });
  await screen.findByRole("button", { name: "Ask something else" });
  expect(screen.queryByRole("button", { name: "Show all" })).toBeNull();

  // Start a new run with 12-line prompt (above 9 -> folds to 6) and scrolled caret.
  fireEvent.click(screen.getByRole("button", { name: "Ask something else" }));
  const longPrompt = Array(12).fill("Line").join("\n");
  fireEvent.change(textarea, { target: { value: longPrompt } });
  textarea.scrollTop = 180;
  expect(screen.queryByRole("button", { name: "Show all" })).toBeNull();

  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  const promptToggle = await screen.findByRole("button", { name: "Show all" });
  expect(promptToggle.getAttribute("aria-expanded")).toBe("false");
  expect(textarea.scrollTop).toBe(0);
  // Focusing while running (readOnly) keeps it folded.
  fireEvent.focus(textarea);
  expect(screen.getByRole("button", { name: "Show all" }).getAttribute("aria-expanded")).toBe("false");

  fireEvent.click(promptToggle);
  expect(screen.getByRole("button", { name: "Show less" }).getAttribute("aria-expanded")).toBe("true");
  fireEvent.click(screen.getByRole("button", { name: "Show less" }));
  expect(screen.getByRole("button", { name: "Show all" })).toBeTruthy();

  // Streaming step 0 must not fold yet.
  await act(async () => {
    sse.send("step_started", {
      step: "shorten",
      account: "claude",
      model: "haiku",
      instructions: "S",
      input: "p",
    });
    sse.send("delta", { step: "shorten", text: Array(22).fill("Short").join("\n") });
  });
  expect(screen.getAllByRole("button", { name: "Show all" })).toHaveLength(1);

  // Step 0 with 22 lines (>18) folds; step 1 with 16 lines (<=18) does NOT fold; final answer (30) NEVER folds.
  await act(async () => {
    sse.send("step_done", {
      step: "shorten",
      text: Array(22).fill("Short").join("\n"),
      model: "haiku",
      usage: null,
      ms: 300,
      note: null,
    });
    sse.send("step_started", {
      step: "think",
      account: "codex",
      model: "gpt-6.3-astra",
      instructions: "T",
      input: "s",
    });
    sse.send("step_done", {
      step: "think",
      text: Array(16).fill("Back").join("\n"),
      model: "gpt-6.3-astra",
      usage: null,
      ms: 400,
      note: null,
    });
    sse.send("step_started", {
      step: "expand",
      account: "claude",
      model: "haiku",
      instructions: "E",
      input: "b",
    });
    sse.send("step_done", {
      step: "expand",
      text: Array(30).fill("Answer").join("\n"),
      model: "haiku",
      usage: null,
      ms: 500,
      note: null,
    });
    sse.send("done", {});
  });

  // Exactly 2 Show all buttons: prompt (12) and step 0 (22). Step 1 (16 <= 18) and final answer do not fold.
  await waitFor(() => {
    expect(screen.getAllByRole("button", { name: "Show all" })).toHaveLength(2);
  });

  // Focusing the folded prompt after the run finishes unfolds it for editing.
  fireEvent.focus(textarea);
  await waitFor(() => {
    expect(screen.getByRole("button", { name: "Show less" })).toBeTruthy();
  });
  scrollHeightSpy.mockRestore();
});
