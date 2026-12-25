import { useState } from "react";

import { useQuery } from "../app/query";
import { QueryStatus } from "../app/QueryStatus";
import { Link } from "../app/router";
import { useSession } from "../app/SessionProvider";
import { chatExample, curlExample, reasonText, restartSteps } from "./examples";

export interface Connection {
  alias: string;
  auth_kind: string;
  env_name?: string;
  status: "ready" | "missing_credential" | "disabled";
  reason?: string;
  protocol?: string;
  local?: boolean;
}

export interface Route {
  protocol: string;
  path: string;
  status: Connection["status"];
  env_name?: string;
  reason?: string;
}

const STATUS = {
  ready: "Ready (configured locally; no provider was contacted)",
  missing_credential: "Missing credential",
  disabled: "Disabled",
};
const PROTOCOLS: Record<string, string> = {
  anthropic_messages: "Anthropic Messages",
  openai_chat_completions: "OpenAI Chat Completions",
  openai_responses: "OpenAI Responses",
};

export function ConnectionSetup() {
  const { api } = useSession();
  const connections = useQuery("connections", (signal) =>
    api.request<{ items: Connection[] }>("/zipthink/v1/connections", { signal }),
  );
  const capabilities = useQuery("capabilities", (signal) =>
    api.request<{ protocols: Route[] }>("/zipthink/v1/capabilities", { signal }),
  );
  const [chosen, setChosen] = useState<string | null>(null);

  if (connections.status !== "ok") {
    return <QueryStatus error={connections.error} retry={connections.reload} />;
  }
  if (capabilities.status !== "ok") {
    return <QueryStatus error={capabilities.error} retry={capabilities.reload} />;
  }
  const items = connections.data.items;
  const routes = capabilities.data.protocols;
  // The address actually served: `localhost` and other names are refused.
  const origin = window.location.origin;
  const keyName =
    routes.find((route) => route.protocol === "anthropic_messages")?.env_name ??
    "ZIPTHINK_API_KEY";
  const selected = items.find((item) => item.alias === chosen && item.status === "ready");

  return (
    <>
      <section aria-labelledby="clients">
        <h2 id="clients">Client base URL</h2>
        <ul className="plain">
          {routes.map((route) => (
            <li key={route.protocol}>
              <strong>{PROTOCOLS[route.protocol] ?? route.protocol}</strong>
              {route.status === "ready" ? (
                <>
                  : base URL <code>{origin}</code>, request path <code>{route.path}</code>
                </>
              ) : (
                <>
                  : unavailable. {reasonText(route.reason)}
                  {route.status === "missing_credential" && route.env_name && (
                    <> {restartSteps(route.env_name)}</>
                  )}
                </>
              )}
            </li>
          ))}
        </ul>
      </section>

      <fieldset>
        <legend>Choose a connection</legend>
        {items.length === 0 && <p>The configuration lists no connection.</p>}
        {items.map((item) => (
          <div className="connection" key={item.alias}>
            <label>
              <input
                type="radio"
                name="connection"
                value={item.alias}
                checked={selected?.alias === item.alias}
                disabled={item.status !== "ready"}
                aria-describedby={`status-${item.alias}`}
                onChange={() => setChosen(item.alias)}
              />
              {item.alias}
            </label>
            <div id={`status-${item.alias}`} className="detail">
              <p>
                {STATUS[item.status]}
                {item.local && item.status === "ready" && "; the local runtime was not checked"}
                {item.reason && <>: {reasonText(item.reason)}</>}
              </p>
              {item.env_name && (
                <p>
                  Credential variable: <code>{item.env_name}</code>
                  {item.status === "missing_credential" && <>. {restartSteps(item.env_name)}</>}
                </p>
              )}
            </div>
          </div>
        ))}
        <p className="hint">
          This choice only shows setup help. The gateway sends Messages requests to the connection
          named by <code>selected</code> in its configuration, and Chat Completions and Responses
          requests to the one named by <code>openai</code>. A local connection named there serves
          Chat Completions only.
        </p>
      </fieldset>

      {selected?.local && (
        <section aria-labelledby="local">
          <h2 id="local">Request through {selected.alias}</h2>
          <p>
            Replace the model with one listed on this connection. The request goes to the runtime on
            this machine, which must be running the approved model. It is not priced.
          </p>
          <pre tabIndex={0}>
            <code>{chatExample(origin, keyName, "YOUR_MODEL_ID", false)}</code>
          </pre>
        </section>
      )}

      {selected && !selected.local && selected.auth_kind !== "none" && (
        <section aria-labelledby="live">
          <h2 id="live">Request through {selected.alias}</h2>
          <p>Replace the model with one listed on this connection. This request can cost money.</p>
          <pre tabIndex={0}>
            <code>
              {selected.protocol === "openai_chat_completions"
                ? chatExample(origin, keyName, "YOUR_MODEL_ID")
                : curlExample(origin, keyName, "YOUR_MODEL_ID")}
            </code>
          </pre>
        </section>
      )}

      <section aria-labelledby="mock">
        <h2 id="mock">Offline mock example</h2>
        <p>
          <Link href="/playground">Try the built-in example in the playground</Link>. It needs no
          terminal, no key and no spend limit.
        </p>
        {selected && !selected.local && selected.auth_kind === "none" && (
          <p role="status">
            <strong>{selected.alias}</strong> chosen. It runs inside the gateway and calls no model.
          </p>
        )}
        <p>
          With a <code>mock</code> connection selected (as <code>zipthink init</code> writes it),
          this request needs <code>{keyName}</code> set for both the server and this shell, and both{" "}
          <code>spending.project_limit_usd</code> and <code>policy.limits.max_spend_usd</code> above
          zero, for example <code>"1.00"</code>. Mock prices are synthetic and no money moves. The
          limits also apply to a paid connection, so review them before you select one.
        </p>
        <pre tabIndex={0}>
          <code>{curlExample(origin, keyName, "mock-small")}</code>
        </pre>
      </section>
    </>
  );
}
