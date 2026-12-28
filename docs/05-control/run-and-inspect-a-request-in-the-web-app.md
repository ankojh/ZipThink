# Run and inspect a request in the web app

Open **Playground** (also linked from Setup). Write a message, add text files if
you need them, **Preview**, then **Run**. Preview sends and records nothing. Any
edit drops the preview.

Two destinations:

- **Built-in example.** Always there, costs nothing, needs no key. No model is
  called: it always gives the same diagnosis of the sample log.
- **Selected connection.** The connection from your configuration, on the same
  route as `/v1/responses`. It needs a spend limit per run. If it cannot send,
  the page says why.

No tools are sent. The audience setting changes nothing about the answer today.
Drafts live in the tab only: leaving the page, reloading, signing out or Reset
forgets them and cancels a run.

## Example

Press **Load the sample build failure (CI-01)**, **Preview**, **Run**. The answer
says `API_BASE_URL` is unset at `config/test.ts:17:9` and that the fix is not
confirmed. **Open the trace** shows the matching run.

A follow-up resends the conversation with a new submission key. Only a finished
answer is carried into it. Files stay with the first message. **Cancel** stops
the provider call; the cost may stay unresolved, with its bound held.

## Interface

Browser session and CSRF token only, under `/zipthink/v1`:

- `GET /playground`: destinations, models and the answer limit (4096 tokens, which
  a reasoning model also spends on reasoning).
- `POST /playground/preview`: `{target, messages, attachments, model, policy,
  audience, stream, cap, session}`.
- `POST /playground/runs`: the same plus `preview_revision`, with one
  `Idempotency-Key`. Answers as the provider does, with `x-zipthink-trace-id`.
  A provider 401 is answered as 502, so that it does not sign you out.

Limits: 5 files, 512 KiB of files in the web app, 1 MiB for the whole request.

## Failures

| Answer | Meaning |
|---|---|
| 409 `preview_revision: stale` | Policy, rates, bypass or draft changed. Nothing was sent. |
| 409 `idempotency-key: already_submitted` | Not sent again. `earlier_trace_id` names the first run. |
| 409 `idempotency-key: used_with_different_input` | The key belongs to another draft. |
| `cap: required`, `above_cap`, `cost_unknown` | Refused before sending. |
| `target: missing_credential`, `no_address`, `no_models` | The selected connection cannot send. The example still works. |
| 403 `operation: run_not_allowed` | This identity may not run. |

If the connection drops during a run, the result is unknown. The page does not
resend; check Sessions first.
