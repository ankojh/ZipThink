# The web app and connection setup

```sh
npm --prefix apps/web ci && npm --prefix apps/web run build
ZIPTHINK_API_KEY=$(openssl rand -hex 32) zipthink serve
```

Open the printed `open: http://127.0.0.1:<port>/#code=<code>` link (or open `/` and enter the sign-in code). The home page lets you connect Claude or Codex and run a prompt; the gateway setup screens live under **Advanced** (`/advanced` or `/setup`). `serve` reads the build in `apps/web/dist` of the checkout it was compiled from, or the directory given with `--web DIR`. It reads it once, so restart after a rebuild. Without a build the API still works and the pages answer 503.

**Setup.** The page shows each connection as ready, missing credential or disabled, with the reason. `ready` means the local settings are complete; no provider is contacted. A missing key shows the variable to export before you restart. The page never asks for a key. Your choice only changes the help shown: requests go to `selected` in the configuration. Chat Completions requests go to `openai` instead, if that is set.

**Offline mock.** A `mock` connection without `base_url` is answered by a mock that `serve` runs on loopback. It returns one fixed, non-streaming message. To try it, set `spending.project_limit_usd` and `policy.limits.max_spend_usd` to `"1.00"` (mock prices are synthetic) and run the `curl` command on the page. Lower them again before you select a paid connection.

**Browser.** The CSRF token and project data stay in memory, never in browser storage or a URL. Sign-out, expiry or a project change drops them.

**API.** Both need a session and are fixed at start. `GET /zipthink/v1/connections` gives `{items:[{alias, auth_kind, env_name?, status, reason?}]}`. `GET /zipthink/v1/capabilities` gives `{protocols:[{protocol, path, status, env_name?, reason?}], items:[...]}`, one item per row of the capability registry.

## Example

```json
{"alias":"codex","auth_kind":"bearer","env_name":"OPENAI_API_KEY","status":"missing_credential","reason":"variable_unset"}
```

## Failure response

| What you see | Cause and fix |
|---|---|
| Code not accepted | Wrong, used or older than 5 minutes; press Enter in the terminal |
| 503 "web app is not built" | Run the build and restart, or pass `--web` |
| 404 JSON | Unknown API path, or a path the app does not have |
| Page refused | Use the exact printed address; `localhost` is refused |
| 422 `budget_exceeded` from the example | A spend limit is zero or used up |

To roll back the app, restore the previous `dist` directory (or point `--web` at it) and restart.

Tests: `cargo test test_h01_1`, `npm --prefix apps/web test`, `npm --prefix apps/web run test:e2e` (needs `npx playwright install chromium`).
