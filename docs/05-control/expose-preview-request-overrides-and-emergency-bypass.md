# Preview, request controls and the emergency bypass

Ask what ZipThink would do with a request, narrow one request, or stop all
optimization at once. Live traffic is still observe only: the body you send is
the body the provider gets.

All routes take the project key (`x-api-key` or a Bearer token) or a signed-in
browser session. Browser writes, preview included, need the CSRF header.

## Preview

`POST /zipthink/v1/preview` with `{"request": <Responses body>, "options": {...}}`
(`options` may hold `policy`, `mode`, `strategy`, `max_spend_usd`,
`deadline_ms`).

Nothing is sent or stored. The answer holds `selected`, `candidates` with the
reasons each was refused, `primary_reason`, `protected_counts`,
`allowable_changes` (byte ranges, never text), `estimates`, `revision` and
`bypass`. A cost or time that is unknown is `null`, not zero. No history is
recorded yet, so expect low confidence. Requests over 256 KiB are not planned
(`too_large_to_plan`).

Preview offers two routes: the request as it is, and local input cleanup. It
needs a price for every place a call may run. The built-in mock's prices cover
`global` only, so on the mock expect `price_missing`.

## Request headers

`x-zipthink-mode`, `x-zipthink-strategy`, `x-zipthink-max-spend-usd`,
`x-zipthink-deadline-ms`, and the existing `x-zipthink-session` and
`x-zipthink-task`. `x-zipthink-policy` picks a
[workload policy](version-activate-and-restore-workload-policies.md); the others
can only narrow it, or the installation's policy. None reaches the provider. An unknown `x-zipthink-*` name, a repeated header, a bad
value or an attempt to widen gets `400` with the header's name, never its value.

## Emergency bypass

```
zipthink bypass on --reason cost_spike
zipthink bypass status
zipthink bypass off
```

The command calls the running gateway on loopback, so neither `serve` nor its
clients restart. It needs `server.api_key_env` set, with the same variable for
the command and for `serve`. Add `--listen IP:PORT` if `serve` was started with
it. While `serve` is stopped nothing can read or change the switch; it keeps
its last value.

Over HTTP: `GET /zipthink/v1/bypass`, then `PUT` with
`{"enabled": true, "reason_code": "cost_spike", "revision": <from GET>}`.
Every change is kept with its reason, actor and time, apart from traces.

Anyone who holds the project key can turn the switch on **or off**, including a
client that only sends messages.

While it is on:

- a request goes direct; a shortened or helper call that has not left is not sent;
- a call that already left runs on, and is never silently sent a second time;
- an answer already being delivered is not changed;
- spending, time and permission limits still apply.

Comparison jobs are not live requests and keep running. Cancel a job to stop it.

Without storage (`storage: none`) the switch lasts until `serve` stops
(`durable: false`).

## When it fails

- `409` (`revision`, `stale`): someone else changed it first. Read it again.
- `403`: the caller may not change the switch.
- `503` on `PUT`: the change was not saved. A switch being turned on stays on
  until restart; one being turned off stays on.
- A saved switch that cannot be read means **on** (`state_unreadable`). Turn it
  off with the revision `GET` shows.
