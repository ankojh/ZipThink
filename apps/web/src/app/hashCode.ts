/**
 * Reads `#code=` from the current URL fragment and strips it with
 * `history.replaceState` so it never stays in the address bar or history.
 */
export function takeHashCode(): string | null {
  const raw = window.location.hash;
  if (!raw || raw === "#") return null;
  const params = new URLSearchParams(raw.slice(1));
  if (!params.has("code")) return null;
  const code = params.get("code")?.trim() || null;
  params.delete("code");
  const rest = params.toString();
  const next = window.location.pathname + window.location.search + (rest ? `#${rest}` : "");
  window.history.replaceState(window.history.state, "", next);
  return window.location.protocol === "https:" ? null : code;
}
