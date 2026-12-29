// Detects when a newer build is served at `/` and either reloads once on the
// sign-in screen or shows a button without discarding in-memory state.

import { useCallback, useEffect, useRef, useState } from "react";

import { SESSION_ENDED_EVENT, useSession } from "./SessionProvider";

export const UPDATE_CHECK_INTERVAL_MS = 60_000;
export const RELOAD_STATE_KEY = "zipthinkReloadedBuild";

let reloadedBuildInMemory: string | null = null;

/** Clears the in-memory reload guard (tests only). */
export function resetReloadGuardForTest(): void {
  reloadedBuildInMemory = null;
}

export function normalizeScriptSrc(src: string, origin: string = window.location.origin): string {
  try {
    const url = new URL(src, origin);
    return url.pathname + url.search;
  } catch {
    return src;
  }
}

export function extractModuleScriptSrc(html: string): string | null {
  try {
    const parsed = new DOMParser().parseFromString(html, "text/html");
    return parsed.querySelector('script[type="module"][src]')?.getAttribute("src") ?? null;
  } catch {
    return null;
  }
}

export function currentModuleScriptSrc(doc: Document = document): string | null {
  return doc.querySelector('script[type="module"][src]')?.getAttribute("src") ?? null;
}

function hasAttemptedReload(build: string): boolean {
  if (reloadedBuildInMemory === build) return true;
  const state = window.history.state;
  return (
    state !== null &&
    typeof state === "object" &&
    (state as Record<string, unknown>)[RELOAD_STATE_KEY] === build
  );
}

function recordReloadAttempt(build: string): void {
  reloadedBuildInMemory = build;
  const prev = window.history.state;
  const next =
    prev !== null && typeof prev === "object" && !Array.isArray(prev)
      ? { ...(prev as Record<string, unknown>), [RELOAD_STATE_KEY]: build }
      : { [RELOAD_STATE_KEY]: build };
  try {
    window.history.replaceState(next, "", window.location.href);
  } catch {
    // Ignore history API errors.
  }
}

/** Fetches `/` without cache and returns the new script path if it differs. */
export async function checkForNewBuild(
  runningSrc: string | null = currentModuleScriptSrc(),
): Promise<string | null> {
  if (!runningSrc) return null;
  try {
    const response = await fetch("/", { cache: "no-store" });
    if (!response.ok) return null;
    const html = await response.text();
    const nextSrc = extractModuleScriptSrc(html);
    if (!nextSrc) return null;
    const current = normalizeScriptSrc(runningSrc);
    const next = normalizeScriptSrc(nextSrc);
    return next === current ? null : next;
  } catch {
    return null;
  }
}

export function UpdatePill({
  reload = () => window.location.reload(),
}: {
  reload?: () => void;
}) {
  const { state } = useSession();
  const [updateBuild, setUpdateBuild] = useState<string | null>(null);
  const phaseRef = useRef(state.phase);
  phaseRef.current = state.phase;
  const inFlightRef = useRef(false);

  const check = useCallback(async () => {
    if (inFlightRef.current) return;
    inFlightRef.current = true;
    try {
      const next = await checkForNewBuild();
      if (!next) return;
      if (phaseRef.current === "signed_out" && !hasAttemptedReload(next)) {
        recordReloadAttempt(next);
        reload();
        return;
      }
      setUpdateBuild(next);
    } finally {
      inFlightRef.current = false;
    }
  }, [reload]);

  useEffect(() => {
    const onVisibility = () => {
      if (document.visibilityState === "visible") void check();
    };
    const onSessionEnded = () => {
      void check();
    };
    const interval = setInterval(() => {
      if (document.visibilityState === "visible") void check();
    }, UPDATE_CHECK_INTERVAL_MS);
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener(SESSION_ENDED_EVENT, onSessionEnded);
    return () => {
      clearInterval(interval);
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener(SESSION_ENDED_EVENT, onSessionEnded);
    };
  }, [check]);

  if (!updateBuild) return null;
  return (
    <button type="button" className="update-pill" onClick={() => reload()}>
      New version ready. Reload
    </button>
  );
}
