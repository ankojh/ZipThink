// Deleting captured content: one confirmation for the selection, and an outcome
// that claims only what the server answered.

import { useRef, useState } from "react";

import { ApiError } from "../app/api";
import { useSession } from "../app/SessionProvider";
import { useAnnounceDeleted } from "./deleted";

interface Outcome {
  id: string;
  ok: boolean;
  text: string;
}

export function DeleteContent({ ids, offer }: { ids: string[]; offer: boolean }) {
  const { api, state } = useSession();
  const announce = useAnnounceDeleted(state.phase === "signed_in" ? state.project : "");
  const dialog = useRef<HTMLDialogElement>(null);
  const [asked, setAsked] = useState<string[]>([]);
  const [outcomes, setOutcomes] = useState<Outcome[]>([]);
  const [busy, setBusy] = useState(false);

  const remove = async (id: string): Promise<Outcome> => {
    const unknown = "Not confirmed: the result is unknown. Reload to see the state.";
    try {
      const answer = await api.request<{ access?: string; cleanup_pending?: number }>(
        `/zipthink/v1/traces/${encodeURIComponent(id)}/content`,
        { method: "DELETE" },
      );
      if (answer.access !== "denied") return { id, ok: false, text: unknown };
      announce(id);
      const pending =
        answer.cleanup_pending === 0
          ? "No removal of stored bytes is pending."
          : "Removal of stored bytes is still pending.";
      return { id, ok: true, text: `Access is removed. ${pending} Backups are not changed.` };
    } catch (error) {
      const rejected = error instanceof ApiError && error.status >= 400 && error.status < 500;
      return {
        id,
        ok: false,
        text: rejected ? `Not deleted: the gateway refused (${error.status}).` : unknown,
      };
    }
  };

  const confirm = async () => {
    dialog.current?.close();
    setBusy(true);
    setOutcomes([]);
    const done: Outcome[] = [];
    for (const id of asked) done.push(await remove(id));
    setOutcomes(done);
    setBusy(false);
  };

  return (
    <>
      {offer && (
        <p>
          <button
            type="button"
            disabled={busy || ids.length === 0}
            onClick={() => {
              setAsked(ids);
              dialog.current?.showModal();
            }}
          >
            Delete captured content…
          </button>
        </p>
      )}
      <dialog ref={dialog} aria-labelledby="delete-title">
        <h2 id="delete-title">Delete captured content?</h2>
        <p>
          This removes access to the content of {asked.length === 1 ? "this trace" : "these traces"}{" "}
          and cannot be undone. Run records stay. Copies in backups are not removed.
        </p>
        <ul>
          {asked.map((id) => (
            <li key={id}>
              <code>{id}</code>
            </li>
          ))}
        </ul>
        <p className="actions">
          {/* First, so that it takes focus: Enter does not delete. */}
          <button type="button" onClick={() => dialog.current?.close()}>
            Cancel
          </button>
          <button type="button" className="error" onClick={() => void confirm()}>
            Delete content
          </button>
        </p>
      </dialog>
      {outcomes.map((outcome) => (
        <p
          key={outcome.id}
          role={outcome.ok ? "status" : "alert"}
          className={outcome.ok ? "notice" : "notice error"}
        >
          Trace <code>{outcome.id}</code>: {outcome.text}
        </p>
      ))}
    </>
  );
}

export interface Privacy {
  storage: "none" | "metadata";
  capture: boolean;
  content_ttl_ms: number | null;
  cleanup_pending: number;
  can_delete: boolean;
}
