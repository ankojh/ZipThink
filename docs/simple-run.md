# Running a prompt through three visible steps

Follow the [quickstart](../README.md#quickstart). If you already installed and
initialized ZipThink, run `zipthink serve`. Open the link after `open:` in the terminal.
It works once and expires after five minutes. Press Enter in the foreground
terminal for a new link.

Connect Claude or Codex, type a prompt and press **Run** or Ctrl/Cmd+Enter.
The three-step screen is available in local mode only.

## What each model receives

Open **What was sent** on a step to see the instructions and input ZipThink
passed to the CLI. ZipThink trims whitespace from both ends of your prompt.

1. **Shorten.** The cheap model gets your original prompt and the instructions
   in `prompts/simple/shorten.1.md`. If the result is blank or at least as long
   as the original in UTF-8 bytes, ZipThink shows **kept it as it is** with
   *already short* and omits token counts.
2. **Answer.** The smart model gets the shorter prompt (or the original when
   ZipThink kept it) and `prompts/simple/think.1.md`. It writes a brief answer.
3. **Write out.** The cheap model gets **your original prompt and the short
   answer from step 2**, along with `prompts/simple/expand.1.md`. Use **Copy
   answer** to copy the finished response, or **Ask something else** to start
   over with an empty prompt.

After a run starts, ZipThink folds a prompt longer than 9 lines down to 6, and
folds a completed shortened prompt or short answer longer than 18 lines down to
14, with **Show all** and **Show less**. Focusing a folded prompt after the run
unfolds it for editing. Streaming text stays open while it streams, and the
final answer is never folded.

ZipThink displays model output as plain text. Codex adds its own instructions
that ZipThink cannot show. They count toward input tokens.

The **Cheap** and **Smart** menus list models from connected accounts. With
one account, both defaults come from that account. With both connected, the
defaults are Claude for Cheap and Codex for Smart. Saved choices take
precedence while the models remain available.

## Costs and billing

- Claude uses Anthropic Console and is billed there. Codex uses your ChatGPT plan.
- A full run makes three calls. For small prompts this can cost more than asking
  the smart model directly. No savings have been measured for this flow.
- ZipThink's gateway spending caps and routing policies do not cover these runs.
  The local-only setting still blocks them.

ZipThink measures each completed step's elapsed time and shows token counts
when the CLI reports usage. In one measurement on 2026-12-29, a one-line
question used about 4,100 input tokens with `codex-cli 0.180.0` and about
1,200 with Claude Code. Counts vary with the request and CLI.

## Connect an account

Click **Connect Claude** or **Connect Codex** on the home screen, or open the
accounts pill (**Claude** / **Codex**) in the header and click **Connect**.
Sign-in uses the provider's CLI on the computer running ZipThink. Enter your
password only on the provider's page.

- **Claude** opens Anthropic Console. If Claude shows a code, paste it into
  ZipThink and press **Continue**.
- **Codex** opens ChatGPT. Finish signing in there and return to ZipThink.

During sign-in, ZipThink checks the account every two seconds while the page
is visible. If the browser blocks the new tab, click **Open the sign-in page**.

If a CLI is missing, the initial connection screen shows the install command.
Install it on the server and click **Check again**. If you changed the server's
`PATH`, restart ZipThink. `zipthink doctor --offline` reports whether it found
`claude` and `codex` and shows their versions when available.

### Signing in from another computer

Keep ZipThink in local mode on the server. From the computer with your browser,
forward the default ZipThink port (8787) and the Codex browser callback port
(1455) over SSH. Replace `user@host` with your SSH destination.

```sh
ssh -L 8787:127.0.0.1:8787 -L 1455:127.0.0.1:1455 user@host
```

Run `zipthink serve` in that SSH session and open its link in your local browser.
For Codex, you can also click **Page did not load? Use a code**, then **Open
ChatGPT**. Enter the displayed code there. ChatGPT may ask you to enable
device codes in its security settings.

## Disconnect

Open the accounts pill (**Claude** / **Codex**) in the header and click
**Disconnect**. ZipThink signs out through that provider's CLI and leaves its
folder in place. These logins are separate from your usual `~/.claude` and
`~/.codex` logins. **Sign out** under **Advanced** ends only your ZipThink
browser session.

To remove the provider's remaining local files, stop `zipthink serve` and
delete `data/accounts/claude` or `data/accounts/codex` beside your configuration
file. To remove both providers' files and their shared working folders, delete
the whole `data/accounts` folder (by default `~/.config/zipthink/data/accounts`).

## What is kept

- Each CLI keeps its credentials in its own folder described above.
- ZipThink keeps prompts and answers in memory. Closing or reloading the tab
  clears the displayed run. ZipThink does not save it in the database, browser
  storage or URL.
- The browser remembers model choices in `localStorage` under `zipthink.models.v1`.
- The server keeps up to eight browser sessions in memory for up to seven days.
  Activity does not extend a session. Restarting the server ends all sessions.

## Limits and failure messages

- After trimming, the prompt must contain text and fit in 200,000 UTF-8 bytes.
  An empty prompt returns HTTP 400 and an oversized prompt returns HTTP 413.
- The server accepts two runs at once. A third returns HTTP 429.
- With `policy.privacy.local_only` enabled, accounts show **Blocked** and run
  requests return HTTP 403.

Click **Stop** to cancel a run and keep the partial output on screen. Reloading
or leaving the page also cancels the request. ZipThink kills the Claude process
group or sends `turn/interrupt` to Codex.

If a step fails, the page keeps your prompt, finished steps, and any partial
output from the failed step above the message, omits later steps, and offers
**Ask something else** (plus **Run again** in the top sheet). A partial final
answer does not show **Copy answer**. On steps 1 and 2 the message ends with
*The run ended here.* The server reports one of these reasons.

- `not_connected` — Use **Connect Claude** or **Connect Codex** inside the
  failed step, then run again.
- `usage_limit` — Wait for the limit to reset or switch accounts.
- `model_unavailable` — Choose another model available to that account.
- `timed_out` — The step took too long. Try a shorter prompt or another model.
- `empty_answer` — Step 2 or 3 returned no text. Retry or choose another model.
- `stopped` — The run was stopped.
- `provider_error` — The provider or its CLI failed. Check the account and retry.

If the connection closed before the run finished, try again. If ZipThink is
unreachable, check that `zipthink serve` is running.
