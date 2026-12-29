import { useEffect, useRef, useState, type FormEvent } from "react";

import { ZipThinkError } from "@zipthink/client";
import { Page } from "../app/Page";
import { useSession } from "../app/SessionProvider";
import { HomeShell } from "../home/HomeShell";

const NOTICES = {
  expired: "Your session expired. Sign in again with a new code.",
  signed_out: "You are signed out.",
};

function explain(error: unknown): string {
  const kind = error instanceof ZipThinkError ? error.kind : "failed";
  if (kind === "unauthenticated") {
    return "That code was not accepted: it is wrong, already used or expired. Press Enter in the terminal running zipthink serve for a new one.";
  }
  if (kind === "offline") return "The gateway cannot be reached. Check that zipthink serve is running.";
  if (kind === "denied") return "The gateway refused this page. Open the exact address it printed.";
  return "Sign-in failed. Try again with a new code.";
}

export function LoginView({
  notice,
  initialError,
}: {
  notice?: keyof typeof NOTICES;
  initialError?: unknown;
}) {
  const { signIn } = useSession();
  const [code, setCode] = useState("");
  const [error, setError] = useState<string | null>(() =>
    initialError === undefined ? null : explain(initialError),
  );
  const [busy, setBusy] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  // After the heading has taken focus, a failed code brings it back here.
  const [failures, setFailures] = useState(0);
  useEffect(() => {
    if (failures > 0) input.current?.focus();
  }, [failures]);

  if (location.protocol === "https:") {
    return (
      <HomeShell centered>
        <Page title="Sign in to ZipThink">
          {notice && (
            <p role="status" className="lede">
              {notice === "expired" ? "Your session ended." : NOTICES[notice]}
            </p>
          )}
          <div className="flow">
            <section className="sheet sheet-signin">
              <div className="row signin-actions">
                <a className="go" href="/zipthink/v1/oidc/login">
                  Sign in with your organization
                </a>
              </div>
            </section>
          </div>
        </Page>
      </HomeShell>
    );
  }

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    const entered = code.trim();
    if (!entered || busy) return;
    setBusy(true);
    setError(null);
    setCode("");
    try {
      await signIn(entered);
    } catch (failure) {
      setError(explain(failure));
      setFailures((count) => count + 1);
      setBusy(false);
    }
  };

  return (
    <HomeShell centered>
      <Page title="Sign in to ZipThink">
        {notice && (
          <p role="status" className="lede">
            {NOTICES[notice]}
          </p>
        )}
        <p className="lede">
          Open the link printed by <code>zipthink serve</code>, or enter its one-time code below.
        </p>
        <div className="flow">
          <form className="sheet sheet-signin" onSubmit={submit} method="post">
            <div className="field">
              <label htmlFor="code">Sign-in code</label>
              <input
                id="code"
                ref={input}
                type="password"
                autoComplete="off"
                spellCheck={false}
                value={code}
                onChange={(event) => setCode(event.target.value)}
                aria-invalid={error !== null}
                aria-describedby={error ? "code-error" : undefined}
                required
              />
            </div>
            {error && (
              <p id="code-error" role="alert" className="trouble">
                {error}
              </p>
            )}
            <div className="row signin-actions">
              <button className="go" type="submit" disabled={busy}>
                Sign in
              </button>
            </div>
          </form>
        </div>
      </Page>
    </HomeShell>
  );
}
