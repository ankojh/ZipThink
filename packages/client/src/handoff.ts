// A reader for a `HandoffV1` record (`contracts/v1/handoff.schema.json`).

import { ZipThinkError } from "./errors.js";
import type { Schemas } from "./types.js";

export type Handoff = Schemas["Handoff"];

const REQUIRED = ["decision", "provenance", "recipient_scope", "availability", "status", "unknowns"];

/**
 * The record, if its major version is 1; fields that a later 1.x added are kept.
 * It checks the version and the top-level fields, not the whole schema.
 */
export function readHandoff(value: unknown): Handoff {
  const record = value as Record<string, unknown> | null;
  const version = record?.version;
  if (typeof version !== "string" || !/^1(\.\d{1,4})?$/.test(version)) {
    throw new ZipThinkError("unsupported_version", { field: "version" });
  }
  const missing = REQUIRED.find((name) => record![name] === undefined);
  if (missing) throw new ZipThinkError("failed", { field: missing });
  return record as unknown as Handoff;
}
