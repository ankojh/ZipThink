// Deleted content must leave every view. Other tabs are told only the trace ID,
// so the worst a forged message can do is cause a read.

import { useCallback, useEffect } from "react";

import { useCache, type QueryCache } from "../app/query";

const channel = (project: string) => `zipthink:deleted:${project}`;

function drop(cache: QueryCache) {
  cache.invalidate("/zipthink/v1/traces");
  cache.invalidate("/zipthink/v1/privacy");
}

export function useDeletedListener(project: string): void {
  const cache = useCache();
  useEffect(() => {
    if (typeof BroadcastChannel === "undefined") return;
    const listening = new BroadcastChannel(channel(project));
    listening.onmessage = ({ data }) => {
      if (typeof data === "string" && /^[A-Za-z0-9._:-]{1,128}$/.test(data)) drop(cache);
    };
    return () => listening.close();
  }, [cache, project]);
}

/** Call only after the server confirmed the deletion. */
export function useAnnounceDeleted(project: string): (traceId: string) => void {
  const cache = useCache();
  return useCallback(
    (traceId: string) => {
      drop(cache);
      if (typeof BroadcastChannel === "undefined") return;
      const sending = new BroadcastChannel(channel(project));
      sending.postMessage(traceId);
      sending.close();
    },
    [cache, project],
  );
}
