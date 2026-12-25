// A small cache of GET results. One cache belongs to one sign-in and project:
// the session provider drops it, and every component under it, when either
// changes, so nothing read for one can show under another.

import { createContext, useCallback, useContext, useSyncExternalStore } from "react";

import { ZipThinkError } from "@zipthink/client";

export type QueryState<T> =
  | { status: "loading"; data?: undefined; error?: undefined }
  | { status: "ok"; data: T; error?: undefined }
  | { status: "error"; data?: undefined; error: ZipThinkError };

type Fetcher<T> = (signal: AbortSignal) => Promise<T>;

interface Entry {
  fetcher: Fetcher<unknown>;
  state: QueryState<unknown>;
  listeners: Set<() => void>;
  controller: AbortController;
}

const LOADING: QueryState<never> = { status: "loading" };

export class QueryCache {
  #entries = new Map<string, Entry>();

  get(key: string): QueryState<unknown> {
    return this.#entries.get(key)?.state ?? LOADING;
  }

  /**
   * Fetches unless the key is cached. The last watcher to leave a pending request
   * cancels it, and with `fresh` also forgets a good answer.
   */
  watch(key: string, fetcher: Fetcher<unknown>, listener: () => void, fresh = false): () => void {
    const entry = this.#entries.get(key) ?? this.#load(key, fetcher, new Set());
    entry.listeners.add(listener);
    return () => {
      const current = this.#entries.get(key);
      if (!current) return;
      current.listeners.delete(listener);
      if (current.listeners.size === 0 && (fresh || current.state.status !== "ok")) {
        current.controller.abort();
        this.#entries.delete(key);
      }
    };
  }

  reload(key: string, fetcher: Fetcher<unknown>): void {
    const old = this.#entries.get(key);
    old?.controller.abort();
    const entry = this.#load(key, fetcher, old?.listeners ?? new Set());
    for (const listener of entry.listeners) listener();
  }

  /**
   * Drops every answer under `prefix` at once, so that nothing keeps showing it:
   * a watched key is read again and any other is forgotten.
   */
  invalidate(prefix: string): void {
    for (const [key, entry] of this.#entries) {
      if (!key.startsWith(prefix)) continue;
      if (entry.listeners.size > 0) this.reload(key, entry.fetcher);
      else {
        entry.controller.abort();
        this.#entries.delete(key);
      }
    }
  }

  /** Cancels everything and forgets it. */
  clear(): void {
    for (const entry of this.#entries.values()) entry.controller.abort();
    this.#entries.clear();
  }

  #load(key: string, fetcher: Fetcher<unknown>, listeners: Set<() => void>): Entry {
    const controller = new AbortController();
    const entry: Entry = { fetcher, state: LOADING, listeners, controller };
    this.#entries.set(key, entry);
    const finish = (state: QueryState<unknown>) => {
      // A replaced or cleared request may not write.
      if (this.#entries.get(key) !== entry || entry.controller.signal.aborted) return;
      entry.state = state;
      for (const listener of entry.listeners) listener();
    };
    fetcher(entry.controller.signal).then(
      (data) => finish({ status: "ok", data }),
      (error: unknown) =>
        finish({
          status: "error",
          error: error instanceof ZipThinkError ? error : new ZipThinkError("failed"),
        }),
    );
    return entry;
  }
}

export const QueryContext = createContext<QueryCache | null>(null);

export function useCache(): QueryCache {
  const cache = useContext(QueryContext);
  if (!cache) throw new Error("useCache needs a signed-in tree");
  return cache;
}

/**
 * `key` names everything the fetcher reads, such as the path with its filters.
 * Only usable in the signed-in tree, so the project is already part of it.
 * `fresh` is for data that grows: it is read again each time a view asks anew.
 */
export function useQuery<T>(
  key: string,
  fetcher: Fetcher<T>,
  { fresh = false }: { fresh?: boolean } = {},
): QueryState<T> & { reload: () => void } {
  const cache = useCache();
  const subscribe = useCallback(
    (listener: () => void) => cache.watch(key, fetcher, listener, fresh),
    // The key stands for the fetcher.
    [cache, key],
  );
  const state = useSyncExternalStore(subscribe, () => cache.get(key)) as QueryState<T>;
  return { ...state, reload: () => cache.reload(key, fetcher) };
}
