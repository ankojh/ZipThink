import { useCallback, useEffect, useRef, useState } from "react";

import { Page } from "../app/Page";
import { Link } from "../app/router";
import { useSession } from "../app/SessionProvider";
import { AccountsMenu } from "./AccountsMenu";
import { HomeShell } from "./HomeShell";
import { RestingFlow } from "./Taper";
import { ThinkPanel } from "./ThinkPanel";
import {
  CONNECT_ORDER,
  describeAccountError,
  formatAccountRowError,
  isSafeLoginUrl,
  PROVIDER_META,
  sortAccounts,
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
 * live sign-in progress, renders the accounts pill in the header, and hosts the
 * prompt and live 3-step run screen once an account is connected.
 */
export function HomePage() {
  const { api } = useSession();
  const [accounts, setAccounts] = useState<AccountStatus[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [dismissedErrors, setDismissedErrors] = useState<Partial<Record<ProviderId, true>>>({});
  const [busy, setBusy] = useState<ProviderId | "check" | null>(null);
  const [loginView, setLoginView] = useState<ActiveLoginView | null>(null);
  const [claudeCode, setClaudeCode] = useState("");
  const [copied, setCopied] = useState(false);
  const [panelEverShown, setPanelEverShown] = useState(false);
  const [panelIdle, setPanelIdle] = useState(true);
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
      setDismissedErrors((prev) => {
        let changed = false;
        const next: Partial<Record<ProviderId, true>> = { ...prev };
        for (const acct of answer.accounts) {
          if (
            prev[acct.id] &&
            (!acct.error || acct.state === "signing_in" || acct.state === "signed_in")
          ) {
            delete next[acct.id];
            changed = true;
          }
        }
        return changed ? next : prev;
      });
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
      setDismissedErrors((prev) => ({ ...prev, [provider]: true }));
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
    <AccountsMenu
      accounts={accounts}
      busy={busy}
      onConnect={(provider) => void startLogin(provider, "browser")}
      onDisconnect={(provider) => void disconnect(provider)}
      onCheckAgain={() => void checkAgain()}
    />
  ) : null;

  const footer = (
    <>
      <span>Nothing is saved</span>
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
  const connectAccounts = accounts ? sortAccounts(accounts, CONNECT_ORDER) : [];
  const rowErrors = accounts
    ? sortAccounts(accounts, CONNECT_ORDER)
        .filter(
          (a) =>
            a.state !== "signed_in" &&
            a.state !== "signing_in" &&
            Boolean(a.error) &&
            !dismissedErrors[a.id],
        )
        .map((a) => formatAccountRowError(a.id, a.error!))
    : [];
  const panelAccountError = [actionError, ...rowErrors].filter(Boolean).join(" ") || null;

  return (
    <HomeShell
      headerRight={headerRight}
      footer={footer}
      centered={!panelVisible || panelIdle}
    >
      {loadError ? (
        <Page title="ZipThink">
          <div className="flow">
            <section className="sheet sheet-signin">
              <p role="alert" className="trouble">
                {loadError}
              </p>
              <div className="row signin-actions">
                <button type="button" className="go" onClick={() => void checkAgain()}>
                  Check again
                </button>
              </div>
            </section>
          </div>
        </Page>
      ) : accounts === null ? (
        <>
          <h1 className="title">ZipThink</h1>
          <p role="status" className="lede">
            Checking accounts…
          </p>
        </>
      ) : loginView ? (
        <Page title={`Finish signing in to ${PROVIDER_META[loginView.provider].name}`}>
          <p className="lede">
            {!loginView.url
              ? "This sign-in was started earlier. Start again to get a new page."
              : loginView.method === "code"
                ? "This page updates by itself. The sign-in page stays valid for 10 minutes."
                : loginView.popupBlocked
                  ? "Open the sign-in page using the link below. This page updates by itself. The sign-in page stays valid for 10 minutes."
                  : "The page is open in another tab. This page updates by itself. The sign-in page stays valid for 10 minutes."}
          </p>
          <div className="flow">
            {loginView.provider === "claude" ? (
              <form
                className="sheet sheet-signin"
                onSubmit={(e) => void submitClaudeCode(e)}
              >
                {actionError && (
                  <p role="alert" className="trouble">
                    {actionError}
                  </p>
                )}
                {loginView.popupBlocked && loginView.url && (
                  <p className="notice-tint">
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
                <label className="field">
                  <span>If Claude shows you a code, paste it here</span>
                  <input
                    autoComplete="off"
                    value={claudeCode}
                    onChange={(e) => setClaudeCode(e.target.value)}
                  />
                </label>
                <div className="row signin-actions">
                  <button
                    type="submit"
                    className="go"
                    disabled={busy === "claude"}
                  >
                    Continue
                  </button>
                  {loginView.url ? (
                    <a
                      className="plain"
                      href={loginView.url}
                      target="_blank"
                      rel="noopener noreferrer"
                    >
                      Open the page again
                    </a>
                  ) : (
                    <button
                      type="button"
                      className="go quiet"
                      disabled={busy === "claude"}
                      onClick={() => void startLogin("claude", "browser")}
                    >
                      Start again
                    </button>
                  )}
                  <button
                    type="button"
                    className="plain end"
                    disabled={busy === "claude"}
                    onClick={() => void cancelLogin("claude")}
                  >
                    Cancel
                  </button>
                </div>
              </form>
            ) : (
              <section className="sheet sheet-signin">
                {actionError && (
                  <p role="alert" className="trouble">
                    {actionError}
                  </p>
                )}
                {!loginView.url ? (
                  <div className="row signin-actions">
                    <button
                      type="button"
                      className="go"
                      disabled={busy === "codex"}
                      onClick={() => void startLogin("codex", "browser")}
                    >
                      Start again
                    </button>
                    <button
                      type="button"
                      className="plain end"
                      disabled={busy === "codex"}
                      onClick={() => void cancelLogin("codex")}
                    >
                      Cancel
                    </button>
                  </div>
                ) : loginView.method === "code" && loginView.userCode ? (
                  <>
                    <p className="muted">
                      Enter this code on ChatGPT&apos;s page. ChatGPT may ask to enable device
                      codes in its security settings.
                    </p>
                    <div className="device-code-row">
                      <code className="device-code">{loginView.userCode}</code>
                      <button
                        type="button"
                        className="go quiet"
                        onClick={() => void copyCode(loginView.userCode!)}
                      >
                        {copied ? "Copied" : "Copy code"}
                      </button>
                    </div>
                    <div className="row signin-actions">
                      <a
                        className="go"
                        href={loginView.url}
                        target="_blank"
                        rel="noopener noreferrer"
                      >
                        Open ChatGPT
                      </a>
                      <button
                        type="button"
                        className="plain end"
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
                      <p className="notice-tint">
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
                    <p className="waiting-status" role="status">
                      Waiting for ChatGPT…
                    </p>
                    <div className="row signin-actions">
                      <a
                        className="go"
                        href={loginView.url}
                        target="_blank"
                        rel="noopener noreferrer"
                      >
                        Open the page again
                      </a>
                      <button
                        type="button"
                        className="go quiet"
                        disabled={busy === "codex"}
                        onClick={() => void startLogin("codex", "code")}
                      >
                        Page did not load? Use a code
                      </button>
                      <button
                        type="button"
                        className="plain end"
                        disabled={busy === "codex"}
                        onClick={() => void cancelLogin("codex")}
                      >
                        Cancel
                      </button>
                    </div>
                  </>
                )}
                {activeAccount?.error && (
                  <p role="alert" className="trouble">
                    {formatAccountRowError(activeAccount.id, activeAccount.error)}
                  </p>
                )}
              </section>
            )}
          </div>
        </Page>
      ) : anyConnected ? null : (
        <Page title="Connect a model to start">
          <p className="lede">One is enough. With both, they work together.</p>
          <div className="flow">
            <section className="sheet open-below sheet-ways">
              {actionError && (
                <p role="alert" className="trouble ways-error">
                  {actionError}
                </p>
              )}
              <div className="ways">
                {connectAccounts.map((account) => {
                  const meta = PROVIDER_META[account.id];
                  return (
                    <div className="way" key={account.id}>
                      <div>
                        <h2>{meta.name}</h2>
                        {account.state === "not_installed" ? (
                          <>
                            <p>Not installed on this computer. Install it with:</p>
                            <code className="install-cmd">{meta.installCmd}</code>
                          </>
                        ) : account.state === "blocked" ? (
                          <p>
                            Blocked because <code>privacy.local_only</code> is enabled.
                          </p>
                        ) : (
                          <p>{meta.subtitle}</p>
                        )}
                        {account.error && (
                          <p role="alert" className="row-error">
                            {formatAccountRowError(account.id, account.error)}
                          </p>
                        )}
                      </div>
                      {account.state === "not_installed" ? (
                        <button
                          type="button"
                          className="go quiet"
                          disabled={busy === "check"}
                          onClick={() => void checkAgain()}
                        >
                          Check again
                        </button>
                      ) : account.state === "blocked" ? null : (
                        <button
                          type="button"
                          className="go"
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
              <p className="ways-note">
                You sign in on their page. ZipThink never sees your password.
              </p>
            </section>
            <RestingFlow />
          </div>
        </Page>
      )}
      {keepPanelMounted && accounts !== null && (
        <div hidden={!panelVisible}>
          <ThinkPanel
            accounts={accounts}
            accountError={panelAccountError}
            visible={panelVisible}
            onConnect={(provider) => void startLogin(provider, "browser")}
            onIdleChange={setPanelIdle}
          />
        </div>
      )}
    </HomeShell>
  );
}
