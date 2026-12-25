// One error class. It holds no response text, only the gateway's stable codes.

import type { Schemas } from "./types.js";

export type ErrorKind =
  | "offline"
  | "unauthenticated"
  | "denied"
  | "not_found"
  | "conflict"
  | "rate_limited"
  | "failed"
  | "truncated"
  | "unsupported_version";

export interface ErrorDetails {
  status?: number;
  /** Such as `unsupported`. */
  code?: string;
  /** The first rejected input, such as `storage` or `cursor`. */
  field?: string;
  /** Why that input was rejected, such as `required_for_paid`. */
  reason?: string;
  traceId?: string;
  /** Whether the request may have reached a provider. */
  delivery?: Schemas["SafeError"]["delivery"];
  /** Seconds, from `Retry-After`. */
  retryAfter?: number;
}

/** A call that got no usable answer. Nothing is retried for you. */
export class ZipThinkError extends Error {
  readonly kind: ErrorKind;
  readonly status: number;
  readonly code?: string;
  readonly field?: string;
  readonly reason?: string;
  readonly traceId?: string;
  readonly delivery?: ErrorDetails["delivery"];
  readonly retryAfter?: number;

  constructor(kind: ErrorKind, details: ErrorDetails = {}) {
    super(kind);
    this.name = "ZipThinkError";
    this.kind = kind;
    this.status = details.status ?? 0;
    this.code = details.code;
    this.field = details.field;
    this.reason = details.reason;
    this.traceId = details.traceId;
    this.delivery = details.delivery;
    this.retryAfter = details.retryAfter;
  }
}

const KINDS: Partial<Record<number, ErrorKind>> = {
  401: "unauthenticated",
  403: "denied",
  404: "not_found",
  409: "conflict",
  429: "rate_limited",
};

const DELIVERY = ["not_sent", "unknown", "incomplete", "completed"] as const;

/** A short lowercase identifier, so that nothing else can reach a screen or a log. */
const stable = (value: unknown) =>
  typeof value === "string" && /^[a-z0-9_.-]{1,64}$/.test(value) ? value : undefined;

/** A field may name one item of a list, such as `exact_spans[1]`. */
const stableField = (value: unknown) => {
  if (typeof value !== "string") return undefined;
  return stable(value.replace(/\[\d{1,3}\]$/, "")) && value;
};

export const traceIdOf = (headers: Headers): string | undefined => {
  const value = headers.get("x-zipthink-trace-id");
  return value && /^[A-Za-z0-9._:-]{1,128}$/.test(value) ? value : undefined;
};

/** The error of a refused answer whose body, if it read as JSON, is `body`. */
export function refused(status: number, headers: Headers, body: unknown): ZipThinkError {
  const error = (body as { error?: Record<string, unknown> } | null | undefined)?.error;
  const first = (error?.fields as { field?: unknown; reason?: unknown }[] | undefined)?.[0];
  const after = headers.get("retry-after");
  return new ZipThinkError(KINDS[status] ?? "failed", {
    status,
    code: stable(error?.code),
    field: stableField(first?.field),
    reason: stable(first?.reason),
    traceId: traceIdOf(headers),
    delivery: DELIVERY.find((known) => known === error?.delivery),
    retryAfter: after && /^\d{1,9}$/.test(after) ? Number(after) : undefined,
  });
}

export const cancelled = () => new DOMException("cancelled", "AbortError");
