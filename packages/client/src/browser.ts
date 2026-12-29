// The browser session client: same origin only, with the session cookie. The
// CSRF token lives in this object and nowhere else.

import { cancelled, refused, ZipThinkError } from "./errors.js";
import { callInit, exchange, guard, PREFIX, query, segment, type Call, type CallOptions } from "./http.js";
import { localMethods } from "./local.js";
import { endsAnswer, sseBatches, type SseEvent, type SseOptions } from "./sse.js";
import type { ContentStage, Schemas, TraceQuery } from "./types.js";

export { exportPolicyPath } from "./local.js";
export type { CallOptions, RawDocument } from "./http.js";

export interface RunOptions extends CallOptions {
  idempotencyKey: string;
  /** Sees the headers as soon as they arrive, also those of a refusal. */
  onResponse?: (headers: Headers) => void;
}

export type ThinkStreamEvent =
  | { event: "step_started"; data: Schemas["ThinkStepStartedEvent"] }
  | { event: "delta"; data: Schemas["ThinkDeltaEvent"] }
  | { event: "step_done"; data: Schemas["ThinkStepDoneEvent"] }
  | { event: "done"; data: Schemas["ThinkDoneEvent"] }
  | { event: "failed"; data: Schemas["ThinkFailedEvent"] };

export type BrowserClient = ReturnType<typeof createBrowserClient>;

const endsThink = ({ event }: SseEvent) => event === "done" || event === "failed";

function parseThinkEvent({ event, data }: SseEvent): ThinkStreamEvent | null {
  switch (event) {
    case "step_started":
      return { event, data: JSON.parse(data) as Schemas["ThinkStepStartedEvent"] };
    case "delta":
      return { event, data: JSON.parse(data) as Schemas["ThinkDeltaEvent"] };
    case "step_done":
      return { event, data: JSON.parse(data) as Schemas["ThinkStepDoneEvent"] };
    case "done":
      return { event, data: (data ? JSON.parse(data) : {}) as Schemas["ThinkDoneEvent"] };
    case "failed":
      return { event, data: JSON.parse(data) as Schemas["ThinkFailedEvent"] };
    default:
      return null;
  }
}

export function createBrowserClient() {
  let csrf: string | null = null;
  const inFlight = new Set<AbortController>();
  const hooks = {
    /** Called once per 401, after everything in flight was cancelled. */
    onUnauthorized: () => {},
  };

  /** Cancels every request and forgets the token. */
  const reset = () => {
    csrf = null;
    for (const controller of inFlight) controller.abort();
    inFlight.clear();
  };
  const ended = (status: number) => {
    if (status !== 401) return;
    reset();
    hooks.onUnauthorized();
  };

  /** A signal of one request, which the caller's signal or `reset` cancels. */
  const track = (signal?: AbortSignal) => {
    const controller = new AbortController();
    const cancel = () => controller.abort();
    if (signal?.aborted) cancel();
    signal?.addEventListener("abort", cancel);
    inFlight.add(controller);
    const done = () => {
      signal?.removeEventListener("abort", cancel);
      inFlight.delete(controller);
    };
    return { signal: controller.signal, done };
  };

  const init = (call: Call): RequestInit => {
    const headers: Record<string, string> = {};
    if ((call.method ?? "GET") !== "GET" && csrf) headers["x-zipthink-csrf"] = csrf;
    return { ...callInit(call, headers), credentials: "same-origin", cache: "no-store" };
  };

  const send = async <T>(path: string, call: Call = {}): Promise<T> => {
    const request = track(call.signal);
    try {
      return await exchange<T>(path, init(call), request.signal, call.anonymous ? undefined : ended);
    } finally {
      request.done();
    }
  };

  async function* stream(
    path: string,
    call: Call & { onResponse?: (headers: Headers) => void },
    options?: SseOptions,
  ): AsyncGenerator<SseEvent[], void, undefined> {
    const request = track(call.signal);
    const { signal } = request;
    try {
      const sent = init(call);
      const response = await guard(signal, () => fetch(path, { ...sent, signal }));
      call.onResponse?.(response.headers);
      if (!response.ok) {
        ended(response.status);
        throw refused(response.status, response.headers, await response.json().catch(() => undefined));
      }
      if (response.status === 204 || !response.body) return;
      try {
        for await (const batch of sseBatches(response.body, options)) {
          if (signal.aborted) throw cancelled();
          yield batch;
        }
      } catch (error) {
        if (signal.aborted) throw cancelled();
        throw error instanceof ZipThinkError ? error : new ZipThinkError("offline");
      }
      if (signal.aborted) throw cancelled();
    } finally {
      request.done();
    }
  }

  const get = <T>(path: string, { signal }: CallOptions = {}) => send<T>(`${PREFIX}${path}`, { signal });
  const post = <T>(path: string, body?: unknown, call: Call = {}) =>
    send<T>(`${PREFIX}${path}`, { ...call, method: "POST", body });

  return Object.assign(hooks, localMethods(send), {
    /** Give it the `csrf_token` of `signIn` or `getSession`; writes need it. */
    setCsrf(token: string): void {
      csrf = token;
    },
    reset,
    signIn: async (code: string, { signal }: CallOptions = {}) =>
      post<Schemas["Session"]>("/session", { code }, { signal, anonymous: true }),
    /** A 401 here only says that nobody is signed in. */
    getSession: async ({ signal }: CallOptions = {}) =>
      send<Schemas["Session"]>(`${PREFIX}/session`, { signal, anonymous: true }),
    signOut: async ({ signal }: CallOptions = {}) =>
      send<void>(`${PREFIX}/session`, { method: "DELETE", signal }),
    listAccounts: async (call?: CallOptions) => get<Schemas["AccountList"]>("/accounts", call),
    startAccountLogin: async (
      id: Schemas["AccountProviderId"],
      method: Schemas["AccountLoginMethod"],
      { signal }: CallOptions = {},
    ) => post<Schemas["AccountLoginStart"]>(`/accounts/${segment(id)}/login`, { method }, { signal }),
    submitAccountCode: async (
      id: Schemas["AccountProviderId"],
      body: Schemas["AccountCodeRequest"],
      { signal }: CallOptions = {},
    ) => post<void>(`/accounts/${segment(id)}/login/code`, body, { signal }),
    cancelAccountLogin: async (id: Schemas["AccountProviderId"], { signal }: CallOptions = {}) =>
      send<void>(`${PREFIX}/accounts/${segment(id)}/login`, { method: "DELETE", signal }),
    disconnectAccount: async (id: Schemas["AccountProviderId"], { signal }: CallOptions = {}) =>
      send<void>(`${PREFIX}/accounts/${segment(id)}`, { method: "DELETE", signal }),
    /**
     * Runs a prompt through shorten, think, and expand and yields typed events
     * as they arrive. Throws `truncated` if the stream ends before `done` or
     * `failed`.
     */
    async *think(
      body: Schemas["ThinkRequest"],
      { signal, onResponse }: CallOptions & { onResponse?: (headers: Headers) => void } = {},
    ): AsyncGenerator<ThinkStreamEvent, void, undefined> {
      const call = { method: "POST", body, signal, onResponse } as const;
      for await (const batch of stream(`${PREFIX}/think`, call, { isTerminal: endsThink })) {
        for (const raw of batch) {
          const parsed = parseThinkEvent(raw);
          if (parsed) yield parsed;
        }
      }
    },
    getOperations: async (call?: CallOptions) => get<Schemas["OperationSnapshot"]>("/operations", call),
    listAccess: () => get<Schemas["AccessList"]>("/access"),
    changeAccess: (change: Schemas["AccessChange"]) => post<Schemas["AccessResult"]>("/access", change),
    listConnections: async (call?: CallOptions) => get<Schemas["ConnectionList"]>("/connections", call),
    getCapabilities: async (call?: CallOptions) => get<Schemas["Capabilities"]>("/capabilities", call),
    listTraces: async (filters: TraceQuery = {}, call?: CallOptions) =>
      get<Schemas["TracePage"]>(`/traces${query(filters)}`, call),
    getTrace: async (id: string, call?: CallOptions) =>
      get<Schemas["TraceDetail"]>(`/traces/${segment(id)}`, call),
    getTraceContent: async (
      id: string,
      { stage, cursor }: { stage: ContentStage; cursor?: string | null },
      call?: CallOptions,
    ) => get<Schemas["ContentPage"]>(`/traces/${segment(id)}/content${query({ stage, cursor })}`, call),
    deleteTraceContent: async (id: string, { signal }: CallOptions = {}) =>
      send<Schemas["ContentDeleted"]>(`${PREFIX}/traces/${segment(id)}/content`, { method: "DELETE", signal }),
    getPrivacy: async (call?: CallOptions) => get<Schemas["Privacy"]>("/privacy", call),
    listSuites: async (call?: CallOptions) => get<Schemas["SuiteCatalog"]>("/suites", call),
    createComparison: async (
      body: Schemas["ComparisonRequest"],
      { idempotencyKey, signal }: CallOptions & { idempotencyKey: string },
    ) => post<Schemas["ComparisonCreated"]>("/compare", body, { idempotencyKey, signal }),
    getComparison: async (id: string, call?: CallOptions) =>
      get<Schemas["Comparison"]>(`/compare/${segment(id)}`, call),
    /**
     * The events after `after`, in the batches that arrived together. The stream
     * may end before the job does: `getComparison` has the job's state.
     */
    async *followComparisonEvents(id: string, after: number, { signal }: CallOptions = {}) {
      const path = `${PREFIX}/compare/${segment(id)}/events${query({ after })}`;
      for await (const batch of stream(path, { signal })) {
        yield batch.map((event) => JSON.parse(event.data) as Schemas["ComparisonEvent"]);
      }
    },
    cancelComparison: async (id: string, { signal }: CallOptions = {}) =>
      post<Schemas["Comparison"]>(`/compare/${segment(id)}/cancel`, undefined, { signal }),
    getReport: async (id: string, call?: CallOptions) =>
      get<Schemas["Report"]>(`/reports/${segment(id)}`, call),
    listReviews: async (call?: CallOptions) => get<Schemas["ReviewList"]>("/reviews", call),
    submitReview: async (id: string, body: Schemas["ReviewSubmission"], { signal }: CallOptions = {}) =>
      post<Schemas["Reviewed"]>(`/reviews/${segment(id)}`, body, { signal }),
    getPlayground: async (call?: CallOptions) => get<Schemas["PlaygroundTargets"]>("/playground", call),
    previewPlayground: async (body: Schemas["PlaygroundDraft"], { signal }: CallOptions = {}) =>
      post<Schemas["PlaygroundPreview"]>("/playground/preview", body, { signal }),
    /**
     * Sends a previewed draft once and yields the answer's events. An answer that
     * ends without its last event throws `truncated`.
     */
    runPlayground(body: Schemas["PlaygroundSubmission"], { idempotencyKey, signal, onResponse }: RunOptions) {
      const call = { method: "POST", body, idempotencyKey, signal, onResponse } as const;
      return stream(`${PREFIX}/playground/runs`, call, { isTerminal: endsAnswer });
    },
  });
}
