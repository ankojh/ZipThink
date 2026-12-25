import { useEffect, useRef, useState, type FormEvent } from "react";

import { ZipThinkError } from "@zipthink/client";
import { Page } from "../app/Page";
import { useSession } from "../app/SessionProvider";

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

export function LoginView({ notice }: { notice?: keyof typeof NOTICES }) {
  const { signIn } = useSession();
  const [code, setCode] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  // After the heading has taken focus, a failed code brings it back here.
  const [failures, setFailures] = useState(0);
  useEffect(() => {
    if (failures > 0) input.current?.focus();
  }, [failures]);

  if (location.protocol === "https:") {
    return <main><Page title="Sign in to ZipThink">
      {notice && <p role="status">{notice === "expired" ? "Your session ended." : NOTICES[notice]}</p>}
      <a href="/zipthink/v1/oidc/login">Sign in with your organization</a>
    </Page></main>;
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
    <main>
      <Page title="Sign in to ZipThink">
        {notice && <p role="status">{NOTICES[notice]}</p>}
        <p>
          Enter the one-time code that <code>zipthink serve</code> printed in your terminal.
        </p>
        <form onSubmit={submit} method="post">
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
          {error && (
            <p id="code-error" role="alert" className="notice error">
              {error}
            </p>
          )}
          <button type="submit">Sign in</button>
        </form>
      </Page>
    </main>
  );
}
