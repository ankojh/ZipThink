import type { ApiError, FailureKind } from "./api";

const MESSAGES: Record<FailureKind, string> = {
  offline: "The gateway cannot be reached. Check that zipthink serve is running.",
  unauthenticated: "Your session ended. Sign in again.",
  denied: "The gateway refused this request. Reload the page from the address it printed.",
  not_found: "The gateway has nothing at this address.",
  failed: "The gateway could not answer.",
};

/** The loading and failed states of a query, announced to screen readers. */
export function QueryStatus({ error, retry }: { error?: ApiError; retry?: () => void }) {
  if (!error) return <p role="status">Loading…</p>;
  return (
    <div role="alert" className="notice error">
      <p>{MESSAGES[error.kind]}</p>
      {retry && (
        <button type="button" onClick={retry}>
          Try again
        </button>
      )}
    </div>
  );
}
