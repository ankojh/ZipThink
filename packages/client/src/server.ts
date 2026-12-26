// The server client: a project key, for Node and other servers. Never import it
// from code that reaches a browser.

import { cancelled, refused, traceIdOf } from "./errors.js";
import { callInit, exchange, guard, type Call, type CallOptions } from "./http.js";
import { localMethods } from "./local.js";
import type { NativePath, Schemas } from "./types.js";

export { exportPolicyPath } from "./local.js";
export type { CallOptions, RawDocument } from "./http.js";

export interface ServerOptions {
  /** `https:`, or `http:` to this machine. */
  baseUrl: string;
  projectKey: string;
}

export interface NativeRun {
  path: NativePath;
  /** Text and bytes are sent as they are; an object is written as JSON once. */
  body: string | Uint8Array | ArrayBuffer | object;
  headers?: Record<string, string>;
}

export interface NativeAnswer {
  traceId: string | undefined;
  /** The provider's response, not read: status, headers and bytes are its own. */
  response: Response;
}

export type ServerClient = ReturnType<typeof createServerClient>;

const CODES: ReadonlySet<unknown> = new Set<Schemas["SafeError"]["code"]>([
  "malformed_request", "invalid_id", "unauthenticated", "denied", "not_found", "conflict",
  "too_large", "unsupported_version", "unsupported", "budget_exceeded", "capacity", "cancelled",
  "deadline", "upstream_rejected", "upstream_rate_limited", "upstream_unavailable", "transport",
  "store_unavailable", "internal",
]);

/** A refusal is far smaller than this, so a longer body is the provider's. */
const MAX_REFUSAL = 64 * 1024;

async function smallJson(response: Response): Promise<unknown> {
  const reader = response.body?.getReader();
  if (!reader) return undefined;
  const text = new TextDecoder();
  let read = "";
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    size += value.length;
    if (size > MAX_REFUSAL) {
      void reader.cancel().catch(() => {});
      return undefined;
    }
    read += text.decode(value, { stream: true });
  }
  try {
    return JSON.parse(read + text.decode()) as unknown;
  } catch {
    return undefined;
  }
}

function baseOf(value: string): string {
  const url = new URL(value);
  const loopback = /^(localhost|127(\.\d{1,3}){3}|\[::1\])$/.test(url.hostname);
  if (url.protocol !== "https:" && !(url.protocol === "http:" && loopback)) {
    throw new Error("baseUrl must be https, or http to this machine");
  }
  if (url.username || url.password || url.search || url.hash) {
    throw new Error("baseUrl holds only an origin and a path");
  }
  return url.origin + url.pathname.replace(/\/+$/, "");
}

export function createServerClient({ baseUrl, projectKey }: ServerOptions) {
  const scope = globalThis as { window?: unknown; document?: unknown };
  if (scope.window !== undefined && scope.document !== undefined) {
    throw new Error("the server client holds a project key: never use it in a browser");
  }
  if (!/^[\x21-\x7e]+$/.test(projectKey)) throw new Error("projectKey is missing or malformed");
  const base = baseOf(baseUrl);
  // The key stays in this closure: no property holds it, so nothing prints it.

  const send = async <T>(path: string, call: Call = {}): Promise<T> => {
    const init = callInit(call, { "x-api-key": projectKey });
    return exchange<T>(base + path, { ...init, credentials: "omit" }, call.signal);
  };

  return {
    ...localMethods(send),
    /**
     * One native request. Only a ZipThink refusal throws; a provider's error is
     * returned as its response. `signal` cancels the run, also while streaming.
     */
    async run({ path, body, headers }: NativeRun, { signal }: CallOptions = {}): Promise<NativeAnswer> {
      const sent = new Headers(headers);
      sent.delete("authorization");
      sent.set("x-api-key", projectKey);
      if (!sent.has("content-type")) sent.set("content-type", "application/json");
      const bytes =
        typeof body === "string" || body instanceof Uint8Array || body instanceof ArrayBuffer
          ? (body as string | Uint8Array<ArrayBuffer> | ArrayBuffer)
          : JSON.stringify(body);
      const init: RequestInit = { method: "POST", headers: sent, body: bytes, redirect: "error", credentials: "omit" };
      const response = await guard(signal, () => fetch(base + path, { ...init, signal }));
      const traceId = traceIdOf(response.headers);
      if (!response.ok && traceId && response.headers.get("content-type")?.includes("json")) {
        const data = await guard(signal, () => smallJson(response.clone()));
        const error = (data as { error?: { code?: unknown; trace_id?: unknown } } | undefined)?.error;
        if (CODES.has(error?.code) && error?.trace_id === traceId) {
          void response.body?.cancel().catch(() => {});
          throw refused(response.status, response.headers, data);
        }
      }
      if (signal?.aborted) throw cancelled();
      return { traceId, response };
    },
  };
}
