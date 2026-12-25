// The draft is the workload document. A field that is absent is inherited, which
// is not the same as false, zero or an empty list. Nothing here merges layers:
// effective values are the server's.

import { ApiError } from "../app/api";
import { FIELDS, type Path } from "./fields";

export type Value = string | boolean | string[];
export type Draft = Partial<Record<Path, Value>>;

/** The policy document version this page can edit. */
export const VERSION = 1;

export interface Sourced {
  field: string;
  value: unknown;
  layer: string;
}

export interface Checked {
  revision: string;
  needs_approval?: boolean;
  effective: Sourced[];
  document: Record<string, unknown>;
}

export interface Revision {
  revision: string;
  actor: string;
  reason_code: string;
  created_at_unix_ms: number;
}

export interface Shown {
  version: number;
  active: string | null;
  problem: unknown;
  revisions: Revision[];
  history: { audit_id: string; action: string; revision: string }[];
}

export interface Listed {
  version: number;
  installation: Sourced[];
  policies: { id: string; active: string | null; problem: unknown }[];
}

export const policyPath = (id: string) => `/zipthink/v1/policies/${encodeURIComponent(id)}`;

export const exportPath = (id: string, revision: string) =>
  `${policyPath(id)}/export?revision=${encodeURIComponent(revision)}`;

export function fromDocument(document: Record<string, unknown>): Draft {
  const draft: Draft = {};
  for (const { path, kind } of FIELDS) {
    const [first, second] = path.split(".") as [string, string?];
    let value = document[first];
    if (second) value = (value as Record<string, unknown> | undefined)?.[second];
    if (value === undefined) continue;
    if (typeof value === "boolean") draft[path] = value;
    else if (!Array.isArray(value)) draft[path] = String(value);
    else if (kind === "aliasList" && value.length > 0) draft[path] = value.join(", ");
    else draft[path] = value.map(String);
  }
  return draft;
}

/**
 * What is sent. A value that does not read as its kind is sent as typed, so the
 * server refuses it rather than this page turning it into zero or an empty list.
 */
export function toDocument(draft: Draft): Record<string, unknown> {
  const document: Record<string, unknown> = { version: VERSION };
  for (const { path, kind } of FIELDS) {
    let value: unknown = draft[path];
    if (value === undefined) continue;
    if (kind === "integer" && /^\d{1,9}$/.test(value as string)) value = Number(value);
    if (kind === "aliasList" && typeof value === "string" && value.trim() !== "") {
      value = value.split(",").map((item) => item.trim()).filter(Boolean);
    }
    const [first, second] = path.split(".") as [string, string?];
    if (second) document[first] = { ...(document[first] as object), [second]: value };
    else document[first] = value;
  }
  return document;
}

export const keyOf = (draft: Draft) => JSON.stringify(toDocument(draft));

export function show(value: unknown): string {
  if (value === undefined) return "inherited";
  if (Array.isArray(value)) return value.length ? value.join(", ") : "empty list";
  return value === "" ? "empty" : String(value);
}

export const short = (revision: string) => revision.slice(0, 19);

const REASONS: Record<string, string> = {
  promotion_not_approved:
    "Not approved: active mode with this strategy needs a promotion approval, and this release has no way to give one.",
  stale: "The active revision changed meanwhile. Look at it and try again.",
};

/** A refused or failed call, in words and without any response text. */
export function problem(error: unknown): string {
  if (!(error instanceof ApiError)) return "The gateway could not answer.";
  if (error.kind === "offline") {
    return "The connection failed, so the result is unknown. Reload to see the state.";
  }
  if (error.kind === "denied") return "You may not do this.";
  if (error.reason) return REASONS[error.reason] ?? `Refused: ${error.reason.replaceAll("_", " ")}.`;
  return "The gateway could not answer.";
}
