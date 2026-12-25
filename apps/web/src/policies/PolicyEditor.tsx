// One workload policy. Three things stay apart: the draft being edited, the
// server's last revisions, and the effective values the server computes.

import { useCallback, useEffect, useRef, useState, type ChangeEvent } from "react";

import { ApiError } from "../app/api";
import { QueryStatus } from "../app/QueryStatus";
import { useSession } from "../app/SessionProvider";
import { Link, useSearch } from "../app/router";
import { useQuery } from "../app/query";
import { ConflictReview, type Theirs } from "./ConflictReview";
import { DiffTable } from "./DiffTable";
import { FieldRow } from "./FieldRow";
import { FIELDS, GROUPS } from "./fields";
import {
  exportPath,
  fromDocument,
  keyOf,
  policyPath,
  problem,
  short,
  toDocument,
  VERSION,
  type Checked,
  type Draft,
  type Listed,
  type Shown,
  type Sourced,
} from "./model";
import { Preview } from "./Preview";

const MAX_FILE_BYTES = 64 * 1024;
const EVERY_MS = 15_000;

interface Loaded {
  base: string | null;
  baseDraft: Draft;
  draft: Draft;
}

interface Refusal {
  /** The draft it was for. */
  key: string;
  field?: string;
  text: string;
}

export function PolicyEditor({ id }: { id: string }) {
  const { api } = useSession();
  const wanted = new URLSearchParams(useSearch()).get("revision");
  const list = useQuery<Listed>(
    "/zipthink/v1/policies",
    (signal) => api.request("/zipthink/v1/policies", { signal }),
    { fresh: true },
  );
  const connections = useQuery<{ items: { alias: string }[] }>("connections", (signal) =>
    api.request("/zipthink/v1/connections", { signal }),
  );
  // `null` for a policy with no revision yet.
  const [server, setServer] = useState<Shown | null>();
  const [edit, setEdit] = useState<Loaded>();
  const [theirs, setTheirs] = useState<Theirs>();
  const [checked, setChecked] = useState<{ key: string; after: Checked; before: Sourced[] }>();
  const [saved, setSaved] = useState<{ key: string; revision: string }>();
  const [refused, setRefused] = useState<Refusal>();
  const [blocked, setBlocked] = useState<string>();
  const [status, setStatus] = useState("");
  const [failed, setFailed] = useState<ApiError>();
  const [busy, setBusy] = useState(false);
  const reads = useRef(0);
  const writing = useRef(false);
  const draftKey = useRef("");
  const key = edit ? keyOf(edit.draft) : "";
  draftKey.current = key;

  const readRevision = useCallback(
    async (revision: string) =>
      fromDocument(await api.request<Record<string, unknown>>(exportPath(id, revision))),
    [api, id],
  );

  /** Reads what the server holds. The draft is never touched here. */
  const read = useCallback(async () => {
    const mine = ++reads.current;
    let shown: Shown | null;
    try {
      shown = await api.request<Shown>(policyPath(id));
    } catch (error) {
      if (!(error instanceof ApiError)) return undefined;
      if (error.kind !== "not_found") {
        if (mine === reads.current) setFailed(error);
        return undefined;
      }
      shown = null;
    }
    // A later read is the one that shows, but a caller still gets its own answer.
    if (mine !== reads.current) return shown;
    setFailed(undefined);
    setServer(shown);
    return shown;
  }, [api, id]);

  useEffect(() => {
    let stopped = false;
    void (async () => {
      const shown = await read();
      if (shown === undefined || stopped) return;
      const base = shown?.active ?? null;
      const from = wanted ?? base ?? shown?.revisions[0]?.revision;
      try {
        const draft = from ? await readRevision(from) : {};
        const baseDraft = base && base !== from ? await readRevision(base) : base ? draft : {};
        if (stopped) return;
        setEdit({ base, baseDraft, draft });
        if (from) setSaved({ key: keyOf(draft), revision: from });
      } catch (error) {
        if (!stopped) setFailed(error instanceof ApiError ? error : new ApiError("failed"));
      }
    })();
    const again = () => {
      if (!writing.current) void read();
    };
    const timer = setInterval(again, EVERY_MS);
    window.addEventListener("focus", again);
    return () => {
      stopped = true;
      clearInterval(timer);
      window.removeEventListener("focus", again);
    };
  }, [read, readRevision, wanted]);

  const active = server?.active ?? null;
  const stale = edit !== undefined && server !== undefined && active !== edit.base;

  useEffect(() => {
    if (!stale || !active) return;
    let stopped = false;
    readRevision(active).then(
      (draft) => !stopped && setTheirs({ revision: active, draft }),
      () => !stopped && setStatus("The new active revision could not be read. Reload the page."),
    );
    return () => {
      stopped = true;
    };
  }, [stale, active, readRevision]);

  const conflict = stale && theirs?.revision === active;
  useEffect(() => {
    if (conflict) window.document.getElementById("conflict-title")?.focus();
  }, [conflict, theirs]);

  // The first refused field takes focus, or the control that sets it here.
  useEffect(() => {
    const path = refused?.field?.replace(/\[\d+\]$/, "");
    if (!path) return;
    const at = (id: string) => window.document.getElementById(id);
    const control = at(`field-${path}`) as HTMLInputElement | null;
    (control && !control.disabled ? control : at(`set-${path}`))?.focus();
  }, [refused]);

  if (list.error?.kind === "denied" || failed?.kind === "denied") {
    return <p className="notice">You may not view or change policies in this project.</p>;
  }
  if (list.status !== "ok") return <QueryStatus error={list.error} retry={list.reload} />;
  if (server === undefined || !edit) {
    return <QueryStatus error={failed} retry={() => window.location.reload()} />;
  }
  const compatible =
    list.data.version === VERSION &&
    Array.isArray(list.data.installation) &&
    (server === null || server.version === VERSION);
  const history = (
    <p className="actions">
      <Link href="/policies">All policies</Link>
      <Link href={`/policies/${id}/revisions`}>Revisions and rollback</Link>
      {/* Only a link: nothing starts here. */}
      <Link href="/experiments/new">
        Start a comparison (it uses the installation policy, not this one)
      </Link>
    </p>
  );
  const badge = (
    <p>
      {active ? (
        <>
          Active revision <code>{short(active)}</code>
        </>
      ) : (
        "No revision is active."
      )}
    </p>
  );
  if (!compatible) {
    return (
      <>
        <p role="alert" className="notice error">
          This gateway is a version this page cannot edit, so changes are turned off. History stays
          readable.
        </p>
        {badge}
        {history}
      </>
    );
  }

  const change = (draft: Draft) => {
    setEdit({ ...edit, draft });
    setRefused(undefined);
    setBlocked(undefined);
    setStatus("");
  };

  const refuse = (error: unknown, forKey: string) => {
    const field = error instanceof ApiError ? error.field : undefined;
    setRefused({ key: forKey, field, text: problem(error) });
  };

  const run = async (step: () => Promise<void>) => {
    setBusy(true);
    setRefused(undefined);
    setStatus("");
    writing.current = true;
    try {
      await step();
    } finally {
      writing.current = false;
      setBusy(false);
    }
  };

  const validate = (body: { type: string; text: string }) =>
    api.request<Checked>(`${policyPath(id)}/validate`, { method: "POST", raw: body });
  const json = (value: unknown) => ({ type: "application/json", text: JSON.stringify(value) });

  const check = () =>
    run(async () => {
      try {
        const after = await validate(json(toDocument(edit.draft)));
        let before = list.data.installation;
        if (active) {
          try {
            const current = await api.request(exportPath(id, active));
            before = (await validate(json(current))).effective;
          } catch {
            // The active revision no longer checks: compare with the installation,
            // so that a draft that mends it can still be checked.
          }
        }
        if (draftKey.current !== key) return;
        setChecked({ key, after, before });
        setStatus("The draft is valid. Nothing was saved.");
      } catch (error) {
        if (draftKey.current === key) refuse(error, key);
      }
    });

  const save = () =>
    run(async () => {
      try {
        const query = `?expected_active=${encodeURIComponent(edit.base ?? "")}`;
        const answer = await api.request<{ revision: string }>(
          `${policyPath(id)}/revisions${query}`,
          { method: "POST", body: toDocument(edit.draft) },
        );
        setSaved({ key, revision: answer.revision });
        setStatus("Saved as a revision. It is not active until you activate it.");
      } catch (error) {
        refuse(error, key);
      }
      await read();
    });

  const current = saved?.key === key ? saved.revision : null;
  const result = checked?.key === key ? checked : undefined;

  const activate = () =>
    run(async () => {
      try {
        await api.request(`${policyPath(id)}/activate`, {
          method: "POST",
          body: { revision: current, expected_active: edit.base },
        });
      } catch (error) {
        if (error instanceof ApiError && error.reason === "promotion_not_approved") {
          setBlocked(problem(error));
        } else refuse(error, key);
        await read();
        return;
      }
      // Only what the server then says is shown as active.
      const shown = await read();
      if (shown?.active === current) {
        setEdit({ base: current, baseDraft: edit.draft, draft: edit.draft });
        setStatus("Activated.");
      }
    });

  const importFile = (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (!file) return;
    if (file.size > MAX_FILE_BYTES) {
      setRefused({ key, text: "The file is larger than 64 KiB. Your draft is unchanged." });
      return;
    }
    void run(async () => {
      try {
        const type = /\.ya?ml$/i.test(file.name) ? "application/yaml" : "application/json";
        const answer = await validate({ type, text: await file.text() });
        if (draftKey.current !== key) return;
        change(fromDocument(answer.document));
        setStatus("Imported into the draft. Check it before saving.");
      } catch (error) {
        refuse(error, key);
      }
    });
  };

  const locked = busy || stale;
  const off = (): string | undefined => {
    if (blocked) return blocked;
    if (stale) return "Review the newer revision first.";
    if (!result) return "Check the draft first.";
    // An answer that does not say counts as not approved.
    if (result.after.needs_approval !== false) {
      return "Not approved: active mode with this strategy needs a promotion approval, and this release has no way to give one.";
    }
    if (!current) return "Save the draft first.";
    return current === active ? "This revision is already active." : undefined;
  };
  const reason = off();
  const error = refused?.key === key ? refused : undefined;
  const errorPath = error?.field?.replace(/\[\d+\]$/, "");
  const known = FIELDS.some((field) => field.path === errorPath);

  return (
    <>
      {badge}
      {server?.problem ? (
        <p role="alert" className="notice error">
          The active revision cannot be served as it is. Activate or roll back to another one.
        </p>
      ) : null}
      {history}
      {stale && !conflict && <p role="status">Reading the newer revision…</p>}
      {conflict && theirs && (
        <ConflictReview
          key={theirs.revision}
          base={edit.baseDraft}
          mine={edit.draft}
          theirs={theirs}
          onReviewed={(merged) => {
            setEdit({ base: theirs.revision, baseDraft: theirs.draft, draft: merged });
            setChecked(undefined);
            setSaved(undefined);
            setRefused(undefined);
            setStatus("Reviewed. Check and save the draft again.");
          }}
        />
      )}
      {error && !known && (
        <p role="alert" className="notice error">
          {error.field && error.field !== "$" ? `${error.field}: ` : ""}
          {error.text}
        </p>
      )}
      <label className="field">
        Import a JSON or YAML file into the draft
        <input type="file" accept=".json,.yaml,.yml" disabled={busy} onChange={importFile} />
      </label>
      <form onSubmit={(event) => event.preventDefault()}>
        {GROUPS.map((group) => (
          <fieldset key={group}>
            <legend>{group}</legend>
            {FIELDS.filter((field) => field.group === group).map((field) => (
              <FieldRow
                key={field.path}
                field={field}
                value={edit.draft[field.path]}
                installation={list.data.installation.find((s) => s.field === field.path)}
                effective={result?.after.effective.find((s) => s.field === field.path)}
                error={errorPath === field.path ? error?.text : undefined}
                connections={connections.data?.items.map((c) => c.alias) ?? []}
                disabled={busy}
                onChange={(value) => {
                  const draft = { ...edit.draft };
                  if (value === undefined) delete draft[field.path];
                  else draft[field.path] = value;
                  change(draft);
                }}
              />
            ))}
          </fieldset>
        ))}
      </form>
      <p className="actions">
        <button type="button" disabled={busy} onClick={() => void check()}>
          Check draft
        </button>
        <button type="button" disabled={locked} onClick={() => void save()}>
          Save revision
        </button>
        <button
          type="button"
          disabled={locked || reason !== undefined}
          aria-describedby="activate-reason"
          onClick={() => void activate()}
        >
          Activate saved revision
        </button>
      </p>
      <p id="activate-reason" className="hint">
        {reason ? `Activate is off. ${reason}` : "Activating changes what new requests use."}
      </p>
      <p role="status">{status}</p>
      {result && (
        <DiffTable
          caption="Effective settings"
          heads={[result.before === list.data.installation ? "Installation" : "Active now", "This draft"]}
          before={result.before}
          after={result.after.effective}
        />
      )}
      <Preview id={id} revision={current} />
    </>
  );
}
