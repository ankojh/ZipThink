import { ZipThinkError, type Schemas } from "@zipthink/client";

export type ProviderId = Schemas["AccountProviderId"];
export type AccountStatus = Schemas["AccountStatus"];
export type AccountLoginStart = Schemas["AccountLoginStart"];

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
