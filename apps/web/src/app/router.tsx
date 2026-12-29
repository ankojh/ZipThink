// History-API routing. Paths stay on this origin.

import { useSyncExternalStore, type AnchorHTMLAttributes, type MouseEvent } from "react";

const CHANGE = "zipthink:navigate";

const SECTION_ROOTS = new Set([
  "/playground",
  "/setup",
  "/sessions",
  "/experiments",
  "/policies",
  "/operations",
  "/settings",
  "/advanced",
]);

/** True when `pathname` is the root of a section (not a single-item address). */
export function isSectionRoot(pathname: string): boolean {
  return SECTION_ROOTS.has(pathname.replace(/(.)\/$/, "$1"));
}

/**
 * In local mode, signing in with a code from a section root replaces the
 * address with `/` so the user lands on the new home screen.
 */
export function shouldLandOnHome(
  pathname: string,
  session: { remote_role?: unknown },
  protocol: string = window.location.protocol,
): boolean {
  if (protocol === "https:" || session.remote_role !== undefined) return false;
  return isSectionRoot(pathname);
}

/**
 * `target` as a path on this origin, else `/`. Use it for every return path
 * that comes from a URL or other input.
 */
export function localPath(target: string): string {
  try {
    const url = new URL(target, window.location.origin);
    const path = url.pathname + url.search + url.hash;
    // `//host` would be read as another origin by the next URL parser.
    return url.origin === window.location.origin && !path.startsWith("//") ? path : "/";
  } catch {
    return "/";
  }
}

export function navigate(target: string, options: { replace?: boolean } = {}): void {
  const path = localPath(target);
  if (options.replace) window.history.replaceState(window.history.state, "", path);
  else window.history.pushState(null, "", path);
  window.dispatchEvent(new Event(CHANGE));
}

function subscribe(listener: () => void): () => void {
  window.addEventListener("popstate", listener);
  window.addEventListener(CHANGE, listener);
  return () => {
    window.removeEventListener("popstate", listener);
    window.removeEventListener(CHANGE, listener);
  };
}

export function usePath(): string {
  return useSyncExternalStore(subscribe, () => window.location.pathname);
}

/** The query string, with its `?`, or empty. */
export function useSearch(): string {
  return useSyncExternalStore(subscribe, () => window.location.search);
}

/** `onClick` runs only when the link is followed in this tab, just before. */
export function Link({
  href,
  onClick,
  ...props
}: AnchorHTMLAttributes<HTMLAnchorElement> & { href: string }) {
  const follow = (event: MouseEvent<HTMLAnchorElement>) => {
    const modified = event.metaKey || event.ctrlKey || event.shiftKey || event.altKey;
    if (event.button !== 0 || modified) return;
    event.preventDefault();
    onClick?.(event);
    navigate(href);
  };
  return <a {...props} href={localPath(href)} onClick={follow} />;
}
