// Captured content of one stage, held in this component's memory only: never in
// the query cache, the URL or browser storage. It is read when asked for and
// dropped when the reader may no longer have it.

import { useCallback, useEffect, useRef, useState } from "react";

import { useSession } from "../app/SessionProvider";
import type { ContentPage, Stage } from "../traces/types";

/** How often shown content is asked for again, to learn that it was withdrawn. */
const RECHECK_MS = 5_000;

export interface Content {
  pages: ContentPage[];
  busy: boolean;
  /** The last read was refused or failed, and nothing is held. */
  unavailable: boolean;
}

const CLOSED: Content = { pages: [], busy: false, unavailable: false };

export function useContent(traceId: string, stage: Stage) {
  const { api } = useSession();
  const [content, setContent] = useState(CLOSED);
  // A read belongs to one opening. Whatever ends it moves to the next, so a
  // late answer has nowhere to go.
  const opening = useRef({ controller: new AbortController(), version: "" });
  const path = `/zipthink/v1/traces/${encodeURIComponent(traceId)}/content?stage=${stage}`;

  const drop = useCallback((unavailable: boolean) => {
    opening.current.controller.abort();
    opening.current = { controller: new AbortController(), version: "" };
    setContent({ ...CLOSED, unavailable });
  }, []);
  const close = useCallback(() => drop(false), [drop]);
  useEffect(() => close, [close, path]);

  /** One page, or `null` after dropping everything because it cannot be had. */
  const read = async (cursor: string | null) => {
    const mine = opening.current;
    const url = cursor ? `${path}&cursor=${encodeURIComponent(cursor)}` : path;
    try {
      const page = await api.request<ContentPage>(url, { signal: mine.controller.signal });
      if (mine !== opening.current) return null;
      // Pages of different versions never belong together.
      if (mine.version && page.version !== mine.version) {
        drop(true);
        return null;
      }
      mine.version = page.version;
      return page;
    } catch {
      if (mine === opening.current) drop(true);
      return null;
    }
  };

  const load = async () => {
    const cursor = content.pages.at(-1)?.next_cursor ?? null;
    setContent((held) => ({ ...held, busy: true, unavailable: false }));
    const page = await read(cursor);
    if (page) setContent((held) => ({ ...held, pages: [...held.pages, page], busy: false }));
  };

  const open = content.busy || content.pages.length > 0;
  const expires = content.pages[0]?.expires_at_unix_ms;
  useEffect(() => {
    if (!open) return;
    const check = () => void read(null);
    const timer = setInterval(check, RECHECK_MS);
    window.addEventListener("focus", check);
    return () => {
      clearInterval(timer);
      window.removeEventListener("focus", check);
    };
    // `read` reads only refs and the path.
  }, [open, path]);
  useEffect(() => {
    if (expires === undefined) return;
    const left = Math.min(Math.max(expires - Date.now(), 0), 2 ** 31 - 1);
    const timer = setTimeout(() => drop(true), left);
    return () => clearTimeout(timer);
  }, [expires, drop]);

  return { ...content, load, close };
}
