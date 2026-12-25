import { useState, type FormEvent } from "react";

import { QueryStatus } from "../app/QueryStatus";
import { useSession } from "../app/SessionProvider";
import { isOn, useBypass } from "../app/bypass";
import { useQuery } from "../app/query";
import { Link, navigate } from "../app/router";
import { problem, short, VERSION, type Listed } from "./model";

export function PolicyList() {
  const { api } = useSession();
  const list = useQuery<Listed>(
    "/zipthink/v1/policies",
    (signal) => api.request("/zipthink/v1/policies", { signal }),
    { fresh: true },
  );
  const [name, setName] = useState("");
  const open = (event: FormEvent) => {
    event.preventDefault();
    navigate(`/policies/${name}`);
  };
  return (
    <>
      <BypassSwitch />
      <h2>Workload policies</h2>
      {list.error?.kind === "denied" ? (
        <p className="notice">You may not view or change policies in this project.</p>
      ) : list.status !== "ok" ? (
        <QueryStatus error={list.error} retry={list.reload} />
      ) : (
        <>
          {list.data.policies.length === 0 ? (
            <p>No workload policy yet. The installation policy applies.</p>
          ) : (
            <div className="table">
              <table>
                <thead>
                  <tr>
                    <th scope="col">Policy</th>
                    <th scope="col">Active revision</th>
                    <th scope="col">State</th>
                  </tr>
                </thead>
                <tbody>
                  {list.data.policies.map((policy) => (
                    <tr key={policy.id}>
                      <th scope="row">
                        <Link href={`/policies/${policy.id}`}>{policy.id}</Link>
                      </th>
                      <td>{policy.active ? short(policy.active) : "none"}</td>
                      <td>{policy.problem ? "cannot be served" : "ok"}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
          {list.data.version === VERSION && (
            <form onSubmit={open}>
              <label className="field">
                New policy name (a-z, 0-9, - and _)
                <input
                  value={name}
                  required
                  pattern="[a-z0-9_\-]{1,64}"
                  onChange={(event) => setName(event.target.value)}
                />
              </label>
              <button type="submit">Open editor</button>
            </form>
          )}
        </>
      )}
    </>
  );
}

/** The switch. What it shows is what the server last said. */
function BypassSwitch() {
  const { api } = useSession();
  const { bypass, read } = useBypass();
  const [reason, setReason] = useState("operator_request");
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const flip = async (event: FormEvent) => {
    event.preventDefault();
    if (!bypass) return;
    setBusy(true);
    setMessage("");
    try {
      await api.request("/zipthink/v1/bypass", {
        method: "PUT",
        body: { enabled: !isOn(bypass), reason_code: reason, revision: bypass.revision },
      });
    } catch (error) {
      setMessage(problem(error));
    }
    await read();
    setBusy(false);
  };
  return (
    <section aria-labelledby="bypass-title">
      <h2 id="bypass-title">Emergency bypass</h2>
      <p>While on, every request goes to the provider unchanged, whatever a policy says.</p>
      {bypass ? (
        <form onSubmit={(event) => void flip(event)}>
          <label className="field">
            Reason code
            <input value={reason} required onChange={(event) => setReason(event.target.value)} />
          </label>
          <button type="submit" disabled={busy}>
            {isOn(bypass) ? "Turn bypass off" : "Turn bypass on"}
          </button>
        </form>
      ) : (
        <p>Its state is unknown, so it cannot be changed here.</p>
      )}
      <p role="status">{message}</p>
    </section>
  );
}
