import { ZipThinkError, type Schemas } from "@zipthink/client";

export type ProviderId = Schemas["AccountProviderId"];
export type AccountStatus = Schemas["AccountStatus"];
export type AccountLoginStart = Schemas["AccountLoginStart"];

/** Order shown in the header accounts pill and disclosure panel. */
export const ACCOUNT_PILL_ORDER: readonly ProviderId[] = ["claude", "codex"];

/** Order shown on the Connect sheet (Codex first, then Claude). */
export const CONNECT_ORDER: readonly ProviderId[] = ["codex", "claude"];

export const PROVIDER_META: Record<
  ProviderId,
  { name: string; subtitle: string; installCmd: string; connectLabel: string }
> = {
  claude: {
    name: "Claude",
    subtitle: "Opens Anthropic Console. Billed to your Console account.",
    installCmd: "npm install -g @anthropic-ai/claude-code",
    connectLabel: "Connect Claude",
  },
  codex: {
    name: "Codex",
    subtitle: "Opens ChatGPT. Uses your ChatGPT plan.",
    installCmd: "npm install -g @openai/codex",
    connectLabel: "Connect Codex",
  },
};

/** Returns a list of accounts sorted according to `order`. */
export function sortAccounts(
  accounts: readonly AccountStatus[],
  order: readonly ProviderId[],
): AccountStatus[] {
  return [...accounts].sort((a, b) => {
    const ai = order.indexOf(a.id);
    const bi = order.indexOf(b.id);
    return (ai === -1 ? order.length : ai) - (bi === -1 ? order.length : bi);
  });
}

/** Lowercase state phrase for the accounts pill accessible name. */
export function accountStateWords(state: AccountStatus["state"]): string {
  switch (state) {
    case "signed_in":
      return "connected";
    case "signed_out":
      return "not connected";
    case "signing_in":
      return "signing in";
    case "not_installed":
      return "not installed";
    case "blocked":
      return "blocked";
  }
}

/** Human-readable state label inside the accounts panel. */
export function accountStateLabel(state: AccountStatus["state"]): string {
  switch (state) {
    case "signed_in":
      return "Connected";
    case "signed_out":
      return "Not connected";
    case "signing_in":
      return "Signing in…";
    case "not_installed":
      return "Not installed";
    case "blocked":
      return "Blocked";
  }
}

/** Accessible name for the header accounts pill button. */
export function accountsPillLabel(accounts: readonly AccountStatus[]): string {
  const ordered = sortAccounts(accounts, ACCOUNT_PILL_ORDER);
  const parts = ordered.map(
    (account) => `${PROVIDER_META[account.id].name} ${accountStateWords(account.state)}`,
  );
  return `Accounts: ${parts.join(", ")}`;
}

/** True when a provider error message indicates an expired sign-in attempt. */
export function isTimedOutAccountError(error?: string | null): boolean {
  return Boolean(error && /did not finish in time|timed out/i.test(error));
}

/** Formats a provider row error, naming the provider and Connect action on timeout. */
export function formatAccountRowError(provider: ProviderId, error: string): string {
  if (isTimedOutAccountError(error)) {
    const meta = PROVIDER_META[provider];
    return `${meta.name} sign-in timed out. Select ${meta.connectLabel} to start again.`;
  }
  return error;
}

/** Maps safe gateway error reasons to plain user-facing text. */
export function describeAccountError(error: unknown): string {
  if (!(error instanceof ZipThinkError)) {
    return "Could not complete the request. Try again.";
  }
  switch (error.reason) {
    case "blocked":
      return "Accounts are blocked because privacy.local_only is enabled.";
    case "not_installed":
      return "The command-line app is not installed on this computer.";
    case "unsupported":
      return "That sign-in method is not supported for this provider.";
    case "invalid":
      return "Paste the code shown by the provider.";
    case "not_active":
      return "This sign-in attempt is no longer active. Start again.";
    case "rejected":
      return "The code was not accepted. Start again to try a new code.";
    case "unexpected_host":
      return "The sign-in address used an unexpected host and was refused.";
    case "timed_out":
      return "Sign-in did not finish in time. Try again.";
    case "process_failed":
      return "The command-line app did not complete the request.";
    default:
      if (error.kind === "offline") return "Cannot reach zipthink serve. Check that it is running.";
      return "Could not complete the request. Try again.";
  }
}

/** Ensures a login URL matches the provider's exact HTTPS host before opening or linking. */
export function isSafeLoginUrl(provider: ProviderId, raw: string): boolean {
  try {
    const parsed = new URL(raw);
    if (parsed.protocol !== "https:") return false;
    if (parsed.username || parsed.password || parsed.port) return false;
    const expected = provider === "claude" ? "platform.claude.com" : "auth.openai.com";
    return parsed.hostname === expected;
  } catch {
    return false;
  }
}
