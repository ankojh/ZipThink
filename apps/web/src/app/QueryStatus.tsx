import type { ApiError, FailureKind } from "./api";

const MESSAGES: Record<FailureKind, string> = {
  offline: "The gateway cannot be reached. Check that zipthink serve is running.",
  unauthenticated: "Your session ended. Sign in again.",
  denied: "The gateway refused this request. Reload the page from the address it printed.",
  not_found: "The gateway has nothing at this address.",
  failed: "The gateway could not answer.",
};

/** History that is turned off, which is neither an empty list nor a failure. */
export const storageOff = (error: ApiError) =>
  error.code === "unsupported" && error.field === "storage";

/** The loading and failed states of a query, announced to screen readers. */
export function QueryStatus({ error, retry }: { error?: ApiError; retry?: () => void }) {
  if (!error) return <p role="status">Loading…</p>;
  if (storageOff(error)) {
    return (
      <div role="status" className="notice">
        <p>
          History is turned off: <code>privacy.storage</code> is <code>none</code>. To see runs, set
          it to <code>metadata</code> and restart zipthink serve.
        </p>
      </div>
    );
  }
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
