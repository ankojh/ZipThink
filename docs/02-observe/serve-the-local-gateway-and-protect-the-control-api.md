# The local gateway and its control API

```sh
zipthink serve --mode observe [--listen 127.0.0.1:8787] [--config PATH]
```

The gateway listens on loopback only (default `server.listen`, `127.0.0.1:8787`). `observe` is the only mode. It serves `POST /v1/responses`, `POST /v1/chat/completions`, the control API and the [web app](build-the-web-app-shell-and-connection-setup.md). `GET /healthz` and `GET /readyz` answer `{"status":...}` without sign-in. SIGINT or SIGTERM stops accepting, waits up to 10 s for requests in flight and releases the port. Sessions live in memory and end with the process.

**Address.** `Host` must be exactly the printed address, port included. `localhost` is refused: use `127.0.0.1`. A browser `Origin`, when sent, must match too. No CORS header is ever sent.

**Browser.** `serve` writes a sign-in code and an `open: http://127.0.0.1:<port>/#code=<code>` link to your terminal (never to standard output or logs). It works once, for 5 minutes; five wrong guesses burn it. Press Enter for a new one (foreground only). Without a terminal there is no browser sign-in. The session lasts 7 days (use does not extend it); at most 8 are live. Writes need `Origin` and `X-ZipThink-CSRF`. `GET /zipthink/v1/session` returns the project, seconds left and CSRF token to the cookie holder only, so a reloaded page can continue.

**Native clients.** Set the variable named by `server.api_key_env` (in the example, `ZIPTHINK_API_KEY`) to at least 16 characters, for instance `openssl rand -hex 32`. Send it as `x-api-key` or `Authorization: Bearer`. While it is unset, native routes refuse everyone. It must differ from every provider credential.

**Limits.** Bodies up to 8 MiB, chunked or not. Every response the gateway builds carries `X-ZipThink-Trace-Id`; a request too malformed to parse as HTTP gets a bare status. The access log holds trace ID, method, route and status only.

**Plain HTTP.** The cookie is `HttpOnly`, `SameSite=Strict` and scoped to `/zipthink/v1`, but cannot be `Secure` on loopback. Cookies are not separated by port, so another server on `127.0.0.1` that your browser visits can receive it, and could then read the CSRF token and make writes. Sign out when done, and do not run this on a shared or untrusted machine.

## Example

```sh
curl -i http://127.0.0.1:8787/zipthink/v1/session \
  -H 'Origin: http://127.0.0.1:8787' -d '{"code":"<code from the terminal>"}'
```

```text
200  set-cookie: zipthink_session_8787=...; HttpOnly; SameSite=Strict; Path=/zipthink/v1
{"csrf_token":"...","expires_in_seconds":28800,"project_id":"mock-project"}
```

`DELETE` on the same path, with the cookie, `Origin` and `X-ZipThink-CSRF`, revokes the session (204).

## Failure response

```json
{"error":{"origin":"gateway","code":"unauthenticated","stage":"authentication","retryable":false,"retry":"never","delivery":"not_sent","trace_id":"trc_..."}}
```

| Status | Cause |
|---|---|
| 400 | Malformed body, or a session cookie together with an API key |
| 401 | Wrong, used or expired code; no live session; wrong or unconfigured key |
| 403 | Wrong `Host` or `Origin`, or a missing or wrong CSRF token |
| 404 | Unknown API path or method |
| 413 | Body over the limit |

`serve` exits 2 for a refused mode, address, setting or key, and 1 if it cannot listen. To roll back, stop the process; that revokes every session.
