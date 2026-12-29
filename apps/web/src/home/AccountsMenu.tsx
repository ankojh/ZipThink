import { useCallback, useEffect, useId, useRef, useState, type KeyboardEvent } from "react";

import {
  ACCOUNT_PILL_ORDER,
  accountStateLabel,
  accountsPillLabel,
  formatAccountRowError,
  PROVIDER_META,
  sortAccounts,
  type AccountStatus,
  type ProviderId,
} from "./accounts";

const FOCUSABLE_SELECTOR =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

interface AccountsMenuProps {
  accounts: AccountStatus[];
  busy: ProviderId | "check" | null;
  onConnect: (provider: ProviderId) => void;
  onDisconnect: (provider: ProviderId) => void;
  onCheckAgain: () => void;
}

/**
 * Header pill showing Claude and Codex status lamps, opening a small rounded
 * disclosure panel with full states, emails (only shown here), and actions.
 */
export function AccountsMenu({
  accounts,
  busy,
  onConnect,
  onDisconnect,
  onCheckAgain,
}: AccountsMenuProps) {
  const [open, setOpen] = useState(false);
  const panelId = useId();
  const wrapRef = useRef<HTMLDivElement>(null);
  const pillRef = useRef<HTMLButtonElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);
  const ordered = sortAccounts(accounts, ACCOUNT_PILL_ORDER);

  const closePanel = useCallback((returnFocus: boolean) => {
    setOpen(false);
    if (returnFocus) {
      pillRef.current?.focus();
    }
  }, []);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: MouseEvent | PointerEvent) => {
      const target = event.target as Node | null;
      if (!wrapRef.current || (target && wrapRef.current.contains(target))) return;
      const el = target instanceof Element ? target : null;
      const clickedFocusable = el ? el.closest(FOCUSABLE_SELECTOR) !== null : false;
      closePanel(!clickedFocusable);
    };
    const onEscape = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        closePanel(true);
      }
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onEscape);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onEscape);
    };
  }, [open, closePanel]);

  const handleWrapKeyDown = useCallback(
    (event: KeyboardEvent<HTMLDivElement>) => {
      if (!open || event.key !== "Tab") return;
      const panel = panelRef.current;
      if (!panel) return;
      const focusables = Array.from(
        panel.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR),
      );
      const active = document.activeElement as HTMLElement | null;

      if (focusables.length === 0) {
        if (!event.shiftKey && active === pillRef.current) {
          closePanel(true);
          event.preventDefault();
        }
        return;
      }

      const last = focusables[focusables.length - 1]!;
      const first = focusables[0]!;

      if (!event.shiftKey && active === last) {
        event.preventDefault();
        closePanel(true);
      } else if (event.shiftKey && active === first) {
        // Shift+Tab back onto the pill closes cleanly? Leave focus on the pill either way.
        event.preventDefault();
        closePanel(true);
      } else if (event.shiftKey && active === pillRef.current) {
        closePanel(false);
      }
    },
    [open, closePanel],
  );

  return (
    <div className="accounts-wrap" ref={wrapRef} onKeyDown={handleWrapKeyDown}>
      <button
        ref={pillRef}
        type="button"
        className="accounts"
        aria-label={accountsPillLabel(ordered)}
        aria-expanded={open}
        aria-controls={panelId}
        onClick={() => setOpen((prev) => !prev)}
      >
        {ordered.map((account) => {
          const connected = account.state === "signed_in";
          return (
            <span key={account.id}>
              <i className={connected ? "lamp" : "lamp off"} aria-hidden="true" />
              {PROVIDER_META[account.id].name}
            </span>
          );
        })}
      </button>

      {open && (
        <div
          id={panelId}
          ref={panelRef}
          className="accounts-panel"
          role="region"
          aria-label="Accounts"
        >
          {ordered.map((account) => {
            const meta = PROVIDER_META[account.id];
            const connected = account.state === "signed_in";
            return (
              <div className="accounts-row" key={account.id}>
                <div className="accounts-info">
                  <div className="accounts-title">
                    <i className={connected ? "lamp" : "lamp off"} aria-hidden="true" />
                    <b>{meta.name}</b>
                    <span className="accounts-state">{accountStateLabel(account.state)}</span>
                  </div>
                  {connected && account.email && (
                    <span className="accounts-email">{account.email}</span>
                  )}
                  {account.state === "not_installed" && (
                    <code className="install-cmd">{meta.installCmd}</code>
                  )}
                  {account.state === "blocked" && (
                    <span className="accounts-detail">
                      Blocked because <code>privacy.local_only</code> is enabled.
                    </span>
                  )}
                  {account.error && (
                    <p role="alert" className="accounts-error">
                      {formatAccountRowError(account.id, account.error)}
                    </p>
                  )}
                </div>
                <div className="accounts-action">
                  {connected ? (
                    <button
                      type="button"
                      className="go quiet sm"
                      aria-label={`Disconnect ${meta.name}`}
                      disabled={busy === account.id}
                      onClick={() => {
                        closePanel(true);
                        onDisconnect(account.id);
                      }}
                    >
                      Disconnect
                    </button>
                  ) : account.state === "signed_out" ? (
                    <button
                      type="button"
                      className="go sm"
                      aria-label={meta.connectLabel}
                      disabled={busy === account.id}
                      onClick={() => {
                        closePanel(false);
                        onConnect(account.id);
                      }}
                    >
                      Connect
                    </button>
                  ) : account.state === "not_installed" ? (
                    <button
                      type="button"
                      className="go quiet sm"
                      disabled={busy === "check"}
                      onClick={onCheckAgain}
                    >
                      Check again
                    </button>
                  ) : null}
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
