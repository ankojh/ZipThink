# Running a prompt through three visible steps

```sh
zipthink serve
```

Open the `open: http://127.0.0.1:8787/#code=...` link printed in the terminal,
connect Claude or Codex, type a prompt, and press **Run** (or Ctrl/Cmd+Enter).

## The three steps

ZipThink runs one numbered list of three steps for every prompt:

1. **Shortened by \<model>** (cheap model) — rewrites your prompt so it is
   shorter while keeping the task clear. If the result is not shorter than your
   original prompt, ZipThink keeps your original and shows: *Not shorter, so your
   original prompt was used.*
2. **Answered by \<model>** (smart model) — answers the shortened prompt briefly.
3. **Written out by \<model>** (cheap model) — expands that brief answer into a
   clear, full response. This is the final answer, with **Copy answer**.

Pickers for **Cheap** and **Smart** list the models from every connected
account. With one account connected, ZipThink uses that account's cheap and
smart defaults. With both connected, it defaults to Claude's cheap model and
Codex's smart model. Your chosen models are remembered in `localStorage` and
dropped if a model is no longer available.

Model output is rendered strictly as plain text with line breaks kept. No HTML
from a model is interpreted by the page.

## What each model receives

Each step has a **What was sent** disclosure showing the exact instructions and
input sent for that step:

- Step 1 (`shorten`) uses `prompts/simple/shorten.1.md` and your prompt.
- Step 2 (`think`) uses `prompts/simple/think.1.md` and the step 1 output (or
  your original prompt when step 1 kept it).
- Step 3 (`expand`) uses `prompts/simple/expand.1.md` and the step 2 output.

Codex also adds its own instructions to every request, which ZipThink cannot
show. The UI notes this on Codex steps: *Codex adds its own instructions, which
ZipThink cannot show. They are included in the token count.*

In one measurement on 2026-12-29 with `codex-cli 0.180.0`, Codex added about
4,100 input tokens for a one-line question; Claude Code added about 1,200. Treat
these as one measurement, not a promise.

## Costs and billing

- **Claude** connects through Anthropic Console and is billed there.
- **Codex** uses your ChatGPT plan.
- Small prompts can cost more this way than asking the smart model directly,
  because three calls are made. No savings have been measured for this flow.
- ZipThink's spending caps and policies do not cover these runs.

If a provider omits a token count or timing, ZipThink leaves that figure out
rather than showing zero.

## Connecting and disconnecting

Click **Connect Claude** or **Connect Codex** on the home screen (or in the
header chip once one account is connected). Sign-in happens through each
provider's own CLI (`claude` or `codex`) on this computer; ZipThink never sees
your password.

- **Claude.** A browser tab opens the Anthropic Console sign-in page. If Claude
  prints a code instead of redirecting, paste it into the form on the page and
  press **Continue**.
- **Codex.** A browser tab opens the ChatGPT sign-in page and waits for
  completion. The page checks every 2 seconds while it is visible.

If a CLI is not found on `PATH`, the screen shows the install command and a
**Check again** button. `zipthink doctor --offline` also reports whether
`claude` and `codex` are found and their versions.

Click **Disconnect** in an account chip to sign out and remove that provider's
credential folder from ZipThink's data directory.

### Signing in from another computer

`zipthink serve` listens on loopback (`127.0.0.1:8787`) and Codex's browser
callback listens on `127.0.0.1:1455`. When running ZipThink on a remote machine,
forward both ports over SSH:

```sh
ssh -L 8787:127.0.0.1:8787 -L 1455:127.0.0.1:1455 <host>
```

If the Codex browser page still does not load, click **Page did not load? Use a
code** to switch to the device-code flow and enter the shown code on ChatGPT's
page (ChatGPT may require enabling device codes in its security settings).

## What is kept

- **Credentials:** Each provider gets its own credential folder under ZipThink's
  data directory (`data/accounts/claude` and `data/accounts/codex`), separate
  from your personal `~/.claude` and `~/.codex` folders.
- **Prompts and answers:** Kept in memory only. Never written to
  `localStorage`, `sessionStorage`, a URL, or the database. Closing or
  reloading the tab clears them.
- **Model choices:** Stored in `localStorage` under `zipthink.models.v1`.
- **Browser session:** In memory on the server for up to 7 days (use does not
  extend it), up to 8 concurrent sessions.

## Limits and failure messages

- **Prompt size:** Prompts must be non-empty and under 200,000 bytes (HTTP 413
  if larger).
- **Concurrency:** Up to 2 runs may be active at once (HTTP 429 if full).
- **Local-only policy:** If `privacy.local_only` is enabled, provider sign-in
  shows **Blocked** and runs return HTTP 403.
- **Stopping:** Clicking **Stop**, reloading, leaving the page, or signing out
  aborts the request. ZipThink kills the Claude process group or sends
  `turn/interrupt` to Codex so no later step starts. Partial output stays
  visible and the step is marked **Stopped**.
- **Step failures:** Finished steps stay readable, the failed step shows the
  error message, later steps say **Not run**, and your prompt stays in the box.
  - `not_connected`: That account is signed out. Click the inline **Connect**
    button; your prompt and finished steps stay intact while you sign in.
  - `provider_error`, `truncated`, `offline`: The run failed or the connection
    closed before finishing.
  - `timeout`: A step took too long and was stopped.
