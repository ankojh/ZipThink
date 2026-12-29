import { useCallback, useEffect, useRef, useState } from "react";

import { Page } from "../app/Page";
import { Link } from "../app/router";
import { useSession } from "../app/SessionProvider";
import { HomeShell } from "./HomeShell";
import { ThinkPanel } from "./ThinkPanel";
import {
  describeAccountError,
  isSafeLoginUrl,
  PROVIDER_META,
  type AccountLoginStart,
  type AccountStatus,
  type ProviderId,
} from "./accounts";

interface ActiveLoginView {
  provider: ProviderId;
  method: "browser" | "code";
  loginId: string;
  url?: string;
  userCode?: string;
  popupBlocked?: boolean;
}

const POLL_INTERVAL_MS = 2000;

/**
 * Local home screen: connects Claude and Codex via their official CLIs, shows
 * live sign-in progress, renders account chips in the header, and hosts the
 * prompt and live 3-step run screen once an account is connected.
 */
export function HomePage() {
  const { api } = useSession();
  const [accounts, setAccounts] = useState<AccountStatus[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busy, setBusy] = useState<ProviderId | "check" | null>(null);
  const [loginView, setLoginView] = useState<ActiveLoginView | null>(null);
  const [claudeCode, setClaudeCode] = useState("");
  const [copied, setCopied] = useState(false);
  const [panelEverShown, setPanelEverShown] = useState(false);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const loadAccounts = useCallback(async () => {
    try {
      const answer = await api.listAccounts();
      if (!mounted.current) return;
      setAccounts(answer.accounts);
      setLoadError(null);
      setLoginView((prev) => {
        if (prev) {
          const current = answer.accounts.find((a) => a.id === prev.provider);
          if (!current || current.state !== "signing_in") return null;
          return prev;
        }
        const signing = answer.accounts.find((a) => a.state === "signing_in");
        if (signing && signing.login_id) {
          return {
            provider: signing.id,
            method: "browser",
            loginId: signing.login_id,
          };
        }
        return null;
      });
    } catch (error) {
      if (!mounted.current) return;
      setLoadError(describeAccountError(error));
    }
  }, [api]);

  useEffect(() => {
    void loadAccounts();
  }, [loadAccounts]);

  const anySigningIn =
    loginView !== null || (accounts?.some((a) => a.state === "signing_in") ?? false);

  useEffect(() => {
    if (!anySigningIn) return;
    let timer: ReturnType<typeof setInterval> | undefined;
    const tick = () => {
      if (document.visibilityState === "visible") {
        void loadAccounts();
      }
    };
    const onVisibility = () => {
      if (document.visibilityState === "visible") void loadAccounts();
    };
    timer = setInterval(tick, POLL_INTERVAL_MS);
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      if (timer) clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, [anySigningIn, loadAccounts]);

  const startLogin = useCallback(
    async (provider: ProviderId, method: "browser" | "code") => {
      setActionError(null);
      setCopied(false);
      // Open the tab synchronously inside the click handler before awaiting the server.
      const tab = method === "browser" ? window.open("", "_blank") : null;
      if (tab) {
        try {
          tab.opener = null;
        } catch {
          // Some browsers restrict setting opener on cross-realm windows.
        }
      }
      setBusy(provider);
      try {
        const started: AccountLoginStart = await api.startAccountLogin(provider, method);
        if (!isSafeLoginUrl(provider, started.url)) {
          if (tab && !tab.closed) tab.close();
          await api.cancelAccountLogin(provider).catch(() => {});
          if (mounted.current) {
            setActionError("The sign-in address used an unexpected host and was refused.");
          }
          return;
        }
        let popupBlocked = false;
        if (method === "browser") {
          if (tab && !tab.closed) {
            try {
              tab.location.replace(started.url);
            } catch {
              popupBlocked = true;
            }
          } else {
            popupBlocked = true;
          }
        }
        if (!mounted.current) return;
        setClaudeCode("");
        setLoginView({
          provider,
          method,
          loginId: started.login_id,
          url: started.url,
          userCode: started.user_code ?? undefined,
          popupBlocked,
        });
        void loadAccounts();
      } catch (error) {
        if (tab && !tab.closed) tab.close();
        if (mounted.current) setActionError(describeAccountError(error));
      } finally {
        if (mounted.current) setBusy(null);
      }
    },
    [api, loadAccounts],
  );

  const cancelLogin = useCallback(
    async (provider: ProviderId) => {
      setActionError(null);
      setBusy(provider);
      try {
        await api.cancelAccountLogin(provider);
        if (!mounted.current) return;
        setLoginView(null);
        setClaudeCode("");
        await loadAccounts();
      } catch (error) {
        if (mounted.current) setActionError(describeAccountError(error));
      } finally {
        if (mounted.current) setBusy(null);
      }
    },
    [api, loadAccounts],
  );

  const submitClaudeCode = useCallback(
    async (event: React.FormEvent) => {
      event.preventDefault();
      if (!loginView || loginView.provider !== "claude") return;
      const trimmed = claudeCode.trim();
      if (!trimmed) {
        setActionError("Paste the code shown by Claude.");
        return;
      }
      setActionError(null);
      setBusy("claude");
      try {
        await api.submitAccountCode("claude", {
          login_id: loginView.loginId,
          code: trimmed,
        });
        if (!mounted.current) return;
        setClaudeCode("");
        setLoginView(null);
        await loadAccounts();
      } catch (error) {
        if (!mounted.current) return;
        setActionError(describeAccountError(error));
        setLoginView(null);
        setClaudeCode("");
        await loadAccounts();
      } finally {
        if (mounted.current) setBusy(null);
      }
    },
    [api, claudeCode, loadAccounts, loginView],
  );

  const disconnect = useCallback(
    async (provider: ProviderId) => {
      setActionError(null);
      setBusy(provider);
      try {
        await api.disconnectAccount(provider);
        if (mounted.current) await loadAccounts();
      } catch (error) {
        if (mounted.current) setActionError(describeAccountError(error));
      } finally {
        if (mounted.current) setBusy(null);
      }
    },
    [api, loadAccounts],
  );

  const checkAgain = useCallback(async () => {
    setActionError(null);
    setBusy("check");
    try {
      await loadAccounts();
    } finally {
      if (mounted.current) setBusy(null);
    }
  }, [loadAccounts]);

  const copyCode = useCallback(async (code: string) => {
    try {
      await navigator.clipboard.writeText(code);
      setCopied(true);
    } catch {
      setCopied(false);
    }
  }, []);

  const headerRight = accounts ? (
    <div className="account-chips" aria-label="Accounts">
      {accounts.map((account) => {
        const meta = PROVIDER_META[account.id];
        const connected = account.state === "signed_in";
        return (
          <span className="account" key={account.id}>
            <span className={connected ? "dot" : "dot off"} aria-hidden="true" />
            <b>{meta.name}</b>
            {connected ? (
              <>
                <span className="chip-status">Connected</span>
                {account.email && <span className="email">{account.email}</span>}
                <button
                  type="button"
                  className="link"
                  disabled={busy === account.id}
                  onClick={() => void disconnect(account.id)}
                >
                  Disconnect
                </button>
              </>
            ) : account.state === "signed_out" ? (
              <button
                type="button"
                className="link"
                disabled={busy === account.id}
                onClick={() => void startLogin(account.id, "browser")}
              >
                Connect
              </button>
            ) : account.state === "signing_in" ? (
              <span className="chip-status">Signing in…</span>
            ) : account.state === "not_installed" ? (
              <span className="chip-status">Not installed</span>
            ) : (
              <span className="chip-status">Blocked</span>
            )}
          </span>
        );
      })}
    </div>
  ) : null;

  const footer = (
    <>
      <span>Nothing is saved. Close the tab and it is gone.</span>
      <Link href="/advanced">Advanced</Link>
    </>
  );

  const anyConnected = accounts?.some((a) => a.state === "signed_in") ?? false;
  const keepPanelMounted = panelEverShown || anyConnected;
  const panelVisible = !loadError && accounts !== null && !loginView && anyConnected;

  useEffect(() => {
    if (anyConnected && !panelEverShown) {
      setPanelEverShown(true);
    }
  }, [anyConnected, panelEverShown]);

  const activeAccount = loginView
    ? accounts?.find((a) => a.id === loginView.provider)
    : undefined;

  return (
    <HomeShell headerRight={headerRight} footer={footer}>
      {loadError ? (
        <Page title="ZipThink">
          <p role="alert" className="error">
            {loadError}
          </p>
          <div>
            <button type="button" className="btn" onClick={() => void checkAgain()}>
              Check again
            </button>
          </div>
        </Page>
      ) : accounts === null ? (
        <>
          <h1>ZipThink</h1>
          <p role="status" className="muted">
            Checking accounts…
          </p>
        </>
      ) : loginView ? (
        <Page title="Finish signing in">
          <p className="muted">
            {!loginView.url
              ? "This sign-in was started earlier. Start again to get a new page."
              : loginView.method === "code"
                ? "Enter the code on ChatGPT's page. This page updates by itself."
                : "The sign-in page is open in another tab. This page updates by itself."}
          </p>
          {actionError && (
            <p role="alert" className="error small">
              {actionError}
            </p>
          )}
          <div className="connect">
            {loginView.provider === "claude" ? (
              <form className="box" onSubmit={(e) => void submitClaudeCode(e)}>
                <h2>Claude</h2>
                {loginView.popupBlocked && loginView.url && (
                  <p className="small">
                    Your browser blocked the new tab.{" "}
                    <a
                      href={loginView.url}
                      target="_blank"
                      rel="noopener noreferrer"
                    >
                      Open the sign-in page
                    </a>
                    .
                  </p>
                )}
                <label className="field small">
                  <span>If Claude shows you a code, paste it here</span>
                  <input
                    autoComplete="off"
                    value={claudeCode}
                    onChange={(e) => setClaudeCode(e.target.value)}
                  />
                </label>
                <div className="bar">
                  <button
                    type="submit"
                    className="btn primary"
                    disabled={busy === "claude"}
                  >
                    Continue
                  </button>
                  {loginView.url ? (
                    <a
                      className="link"
                      href={loginView.url}
                      target="_blank"
                      rel="noopener noreferrer"
                    >
                      Open the page again
                    </a>
                  ) : (
                    <button
                      type="button"
                      className="btn"
                      disabled={busy === "claude"}
                      onClick={() => void startLogin("claude", "browser")}
                    >
                      Start again
                    </button>
                  )}
                  <button
                    type="button"
                    className="link"
                    disabled={busy === "claude"}
                    onClick={() => void cancelLogin("claude")}
                  >
                    Cancel
                  </button>
                </div>
              </form>
            ) : (
              <div className="box">
                <h2>Codex</h2>
                {!loginView.url ? (
                  <div className="bar">
                    <button
                      type="button"
                      className="btn primary"
                      disabled={busy === "codex"}
                      onClick={() => void startLogin("codex", "browser")}
                    >
                      Start again
                    </button>
                    <button
                      type="button"
                      className="link"
                      disabled={busy === "codex"}
                      onClick={() => void cancelLogin("codex")}
                    >
                      Cancel
                    </button>
                  </div>
                ) : loginView.method === "code" && loginView.userCode ? (
                  <>
                    <p className="small muted">
                      Enter this code on ChatGPT&apos;s page. ChatGPT may ask to enable device
                      codes in its security settings.
                    </p>
                    <div className="device-code-row">
                      <code className="device-code">{loginView.userCode}</code>
                      <button
                        type="button"
                        className="btn"
                        onClick={() => void copyCode(loginView.userCode!)}
                      >
                        {copied ? "Copied" : "Copy code"}
                      </button>
                    </div>
                    <div className="bar">
                      <a
                        className="btn primary"
                        href={loginView.url}
                        target="_blank"
                        rel="noopener noreferrer"
                      >
                        Open ChatGPT
                      </a>
                      <button
                        type="button"
                        className="link"
                        disabled={busy === "codex"}
                        onClick={() => void cancelLogin("codex")}
                      >
                        Cancel
                      </button>
                    </div>
                  </>
                ) : (
                  <>
                    {loginView.popupBlocked && (
                      <p className="small">
                        Your browser blocked the new tab.{" "}
                        <a
                          href={loginView.url}
                          target="_blank"
                          rel="noopener noreferrer"
                        >
                          Open the sign-in page
                        </a>
                        .
                      </p>
                    )}
                    <p className="small" role="status">
                      Waiting for ChatGPT…
                    </p>
                    <div className="bar">
                      <a
                        className="link"
                        href={loginView.url}
                        target="_blank"
                        rel="noopener noreferrer"
                      >
                        Open the page again
                      </a>
                      <button
                        type="button"
                        className="link"
                        disabled={busy === "codex"}
                        onClick={() => void startLogin("codex", "code")}
                      >
                        Page did not load? Use a code
                      </button>
                      <button
                        type="button"
                        className="link"
                        disabled={busy === "codex"}
                        onClick={() => void cancelLogin("codex")}
                      >
                        Cancel
                      </button>
                    </div>
                  </>
                )}
                {activeAccount?.error && (
                  <p role="alert" className="error small">
                    {activeAccount.error}
                  </p>
                )}
              </div>
            )}
          </div>
        </Page>
      ) : anyConnected ? null : (
        <Page title="Connect a model to start">
          <p className="muted">One is enough. Connect both to mix them.</p>
          {actionError && (
            <p role="alert" className="error small">
              {actionError}
            </p>
          )}
          <div className="connect">
            {accounts.map((account) => {
              const meta = PROVIDER_META[account.id];
              return (
                <div className="row" key={account.id}>
                  <div>
                    <h2>{meta.name}</h2>
                    {account.state === "not_installed" ? (
                      <>
                        <p className="small muted">Not installed on this computer. Install it with:</p>
                        <code className="install-cmd">{meta.installCmd}</code>
                      </>
                    ) : account.state === "blocked" ? (
                      <p className="small muted">
                        Blocked because <code>privacy.local_only</code> is enabled.
                      </p>
                    ) : (
                      <p className="small muted">{meta.subtitle}</p>
                    )}
                    {account.error && (
                      <p role="alert" className="error small row-error">
                        {account.error}
                      </p>
                    )}
                  </div>
                  {account.state === "not_installed" ? (
                    <button
                      type="button"
                      className="btn"
                      disabled={busy === "check"}
                      onClick={() => void checkAgain()}
                    >
                      Check again
                    </button>
                  ) : account.state === "blocked" ? null : (
                    <button
                      type="button"
                      className="btn primary"
                      disabled={busy === account.id}
                      onClick={() => void startLogin(account.id, "browser")}
                    >
                      {meta.connectLabel}
                    </button>
                  )}
                </div>
              );
            })}
          </div>
          <p className="small muted">
            You sign in on their page, through their own command-line app on this computer.
            ZipThink never sees your password.
          </p>
        </Page>
      )}
      {keepPanelMounted && accounts !== null && (
        <div hidden={!panelVisible}>
          <ThinkPanel
            accounts={accounts}
            accountError={actionError}
            visible={panelVisible}
            onConnect={(provider) => void startLogin(provider, "browser")}
          />
        </div>
      )}
    </HomeShell>
  );
}
