import { useEffect, useState, type FormEvent } from "react";
import type { Schemas } from "@zipthink/client";
import { useSession } from "../app/SessionProvider";
import { Page } from "../app/Page";

type Change = Schemas["AccessChange"];
type Entry = Schemas["AccessEntry"];

export function Access() {
  const { api } = useSession();
  const [entries, setEntries] = useState<Entry[]>([]);
  const [service, setService] = useState(false);
  const [secret, setSecret] = useState<string | null>(null);
  const [error, setError] = useState(false);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    api
      .listAccess()
      .then((result) => setEntries(result.entries))
      .catch(() => setError(true));
  }, [api]);

  const save = async (change: Change) => {
    setSecret(null);
    setError(false);
    setBusy(true);
    try {
      const answer = await api.changeAccess(change);
      setSecret(answer.secret);
      setEntries((await api.listAccess()).entries);
    } catch {
      setError(true);
    } finally {
      setBusy(false);
    }
  };

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    void save({
      subject: String(form.get("subject")).trim(),
      service,
      role: service ? "operator" : (form.get("role") as Change["role"]),
      content: !service && form.has("content"),
      expires: Math.floor(Date.now() / 1000) + Number(form.get("days")) * 86400,
    });
  };

  return (
    <Page title="Project access">
      <p>Saving an existing name replaces its current access immediately.</p>
      <form onSubmit={submit}>
        <fieldset disabled={busy}>
          <label>
            <input type="checkbox" checked={service} onChange={(e) => setService(e.target.checked)} /> Service
            token
          </label>
          <label>
            {service ? "Token name" : "OIDC subject"} <input name="subject" required maxLength={255} />
          </label>
          {!service && (
            <>
              <label>
                Role{" "}
                <select name="role">
                  {["viewer", "reviewer", "operator", "admin"].map((role) => (
                    <option key={role}>{role}</option>
                  ))}
                </select>
              </label>
              <label>
                <input type="checkbox" name="content" /> Allow captured content
              </label>
            </>
          )}
          <label>
            Valid days <input name="days" type="number" required min={1} max={365} defaultValue={30} />
          </label>
          <button>{service ? "Issue or rotate token" : "Save membership"}</button>
        </fieldset>
      </form>
      {secret && (
        <p>
          Copy this token now. It will not appear again. <code>{secret}</code>{" "}
          <button onClick={() => setSecret(null)}>Dismiss</button>
        </p>
      )}
      {error && <p role="alert">Could not confirm access. Reload to see current permissions.</p>}
      <table>
        <thead>
          <tr>
            <th>Name</th>
            <th>Role</th>
            <th>Content</th>
            <th>Expiry</th>
            <th>Action</th>
          </tr>
        </thead>
        <tbody>
          {entries.map(({ revision, ...entry }) => (
            <tr key={JSON.stringify([entry.service, entry.subject])}>
              <td>
                {entry.subject} ({entry.service ? "token" : "member"}, v{revision})
              </td>
              <td>{entry.role}</td>
              <td>{entry.content ? "Allowed" : "Denied"}</td>
              <td>{entry.expires ? new Date(entry.expires * 1000).toLocaleString() : "Revoked"}</td>
              <td>
                {entry.expires > Date.now() / 1000 && (
                  <button disabled={busy} onClick={() => void save({ ...entry, expires: 0 })}>
                    Revoke
                  </button>
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </Page>
  );
}
