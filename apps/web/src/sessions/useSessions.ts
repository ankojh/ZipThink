// The runs list and its place in history. The URL holds only the filters, the
// opaque cursor and the trace ID of the row last opened.

import type { TraceQuery } from "@zipthink/client";

import { useSession } from "../app/SessionProvider";
import { useQuery } from "../app/query";
import { useSearch } from "../app/router";
import { DELIVERY, SUCCESS } from "../traces/format";
import type { RunPage } from "../traces/types";

/** The API's trace filters that this view offers. Times are UTC milliseconds. */
export const FILTERS = ["model", "policy", "delivery", "outcome", "from", "to"] as const;
export type Filters = Partial<Record<(typeof FILTERS)[number], string>>;

const MODEL = /^[A-Za-z0-9._:\/@-]{1,200}$/;
const VALID: Record<(typeof FILTERS)[number], (value: string) => boolean> = {
  model: (v) => MODEL.test(v),
  policy: (v) => /^[A-Za-z0-9._:-]{1,128}$/.test(v),
  delivery: (v) => Object.hasOwn(DELIVERY, v),
  outcome: (v) => Object.hasOwn(SUCCESS, v),
  from: (v) => /^\d{1,15}$/.test(v),
  to: (v) => /^\d{1,15}$/.test(v),
};

export interface Place {
  filters: Filters;
  cursor?: string;
  /** The trace ID of the row to return to. */
  row?: string;
}

/** Reads a query string, leaving out whatever does not read as its kind. */
export function readPlace(search: string): Place {
  const params = new URLSearchParams(search);
  const filters: Filters = {};
  for (const name of FILTERS) {
    const value = params.get(name);
    if (value !== null && VALID[name](value)) filters[name] = value;
  }
  const cursor = params.get("cursor") ?? "";
  const row = params.get("row") ?? "";
  return {
    filters,
    cursor: /^[0-9a-f]{1,1200}\.[0-9a-f]{64}$/.test(cursor) ? cursor : undefined,
    row: /^[A-Za-z0-9._:-]{1,128}$/.test(row) ? row : undefined,
  };
}

function query({ filters, cursor, row }: Place): string {
  const params = new URLSearchParams();
  for (const name of FILTERS) if (filters[name]) params.set(name, filters[name]);
  if (cursor) params.set("cursor", cursor);
  if (row) params.set("row", row);
  const text = params.toString();
  return text && `?${text}`;
}

export const sessionsUrl = (place: Place) => `/sessions${query(place)}`;

/**
 * The page of runs that the URL names, newest first. The cache belongs to one
 * project and the key to one filter and cursor. Leaving a key cancels its
 * request, and a cancelled or replaced request can no longer write.
 */
export function useSessions() {
  const { api } = useSession();
  const place = readPlace(useSearch());
  const path = `/zipthink/v1/traces${query({ filters: place.filters, cursor: place.cursor })}`;
  const result = useQuery<RunPage>(path, (signal) => {
    const filters = { ...place.filters, cursor: place.cursor } as TraceQuery;
    return api.listTraces(filters, { signal });
  }, {
    fresh: true,
  });
  return { place, result };
}
