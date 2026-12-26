// The one place that calls `fetch` for a JSON route.

import { cancelled, refused, ZipThinkError } from "./errors.js";

export interface CallOptions {
  signal?: AbortSignal;
}

/** A policy as text that the server parses. */
export interface RawDocument {
  type: "application/json" | "application/yaml" | (string & {});
  text: string;
}

export interface Call extends CallOptions {
  method?: "GET" | "POST" | "PUT" | "DELETE";
  body?: unknown;
  raw?: RawDocument;
  /** A 401 answers this call only and does not end the signed-in session. */
  anonymous?: boolean;
  /** Sent as `Idempotency-Key`: the same key is the same submission. */
  idempotencyKey?: string;
}

export type Send = <T>(path: string, call?: Call) => Promise<T>;

export const PREFIX = "/zipthink/v1";

/** One path segment. A dot segment would name another route. */
export function segment(id: string): string {
  if (id === "" || id === "." || id === "..") throw new ZipThinkError("not_found");
  return encodeURIComponent(id);
}

export function query(values: object): string {
  const params = new URLSearchParams();
  for (const [name, value] of Object.entries(values)) {
    if (value !== undefined && value !== null) params.set(name, String(value));
  }
  const text = params.toString();
  return text && `?${text}`;
}

export function callInit(
  { method = "GET", body, raw, idempotencyKey }: Call,
  headers: Record<string, string>,
): RequestInit {
  if (body !== undefined) headers["content-type"] = "application/json";
  if (raw) headers["content-type"] = raw.type;
  if (idempotencyKey) headers["idempotency-key"] = idempotencyKey;
  return {
    method,
    headers,
    body: raw ? raw.text : body === undefined ? undefined : JSON.stringify(body),
    redirect: "error",
  };
}

/** A fetch failure is `offline`, unless the caller cancelled. */
export async function guard<T>(signal: AbortSignal | undefined, step: () => Promise<T>): Promise<T> {
  if (signal?.aborted) throw cancelled();
  try {
    return await step();
  } catch {
    throw signal?.aborted ? cancelled() : new ZipThinkError("offline");
  }
}

/**
 * The JSON of one answer. A cancelled call rejects with an `AbortError`, even if
 * its answer had already arrived.
 */
export async function exchange<T>(
  url: string,
  init: RequestInit,
  signal: AbortSignal | undefined,
  onRefused?: (status: number) => void,
): Promise<T> {
  const [response, data] = await guard(signal, async () => {
    const response = await fetch(url, { ...init, signal });
    let data: unknown;
    if (!response.ok) data = await response.json().catch(() => undefined);
    else if (response.status !== 204) data = await response.json();
    return [response, data] as const;
  });
  if (signal?.aborted) throw cancelled();
  if (!response.ok) {
    onRefused?.(response.status);
    throw refused(response.status, response.headers, data);
  }
  return data as T;
}
