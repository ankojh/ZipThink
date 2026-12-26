# Forward Claude Messages and provider errors

`zipthink serve` accepts `POST /v1/messages` with the project key and sends your bytes, unchanged, to the `selected` connection, once. The provider's status, body and allowed headers (`content-type`, `content-encoding`, `request-id`, `retry-after`, rate-limit headers) come back unchanged, plus `X-ZipThink-Trace-Id`. The gateway key and `X-ZipThink-*` headers are never sent upstream.

## Set up

A send needs all of: the connection's `base_url` and `models`, its alias in `policy.privacy.allowed_connections`, a price row in `config/prices/`, `privacy.storage` other than `none`, and both limits above zero:

```yaml
spending:
  project_limit_usd: "5.00"   # applied at every start; "0.00" (default) denies
policy:
  limits:
    max_spend_usd: "0.50"     # one request
```

Before a send, the most it could cost is held against both limits: every input byte counted as a token (the whole 1M context window for images or PDFs given by URL or file ID), `max_tokens` of output, and the dearest location it could run in. So a limit must cover the worst case, not the usual cost. A request with hosted tools is refused (see [Preserve caller tools](preserve-caller-tools-artifacts-and-opaque-state.md)), as are fields this version does not know, which cannot be bounded. `policy.limits.deadline_ms` ends a request that takes longer. `stream: true` is relayed as it arrives; see [Relay Claude event streams](relay-claude-event-streams-without-buffering-the-answer.md).

```sh
curl http://127.0.0.1:8787/v1/messages -H "x-api-key: $ZIPTHINK_API_KEY" \
  -H 'anthropic-version: 2023-06-01' -H 'content-type: application/json' \
  -d '{"model":"<listed model>","max_tokens":256,"messages":[{"role":"user","content":"Hi"}]}'
```

## When it fails

Refused locally, with nothing sent (`error.fields` names the cause): invalid JSON or a repeated key; no `model` or `max_tokens`; a model that is not listed or priced; an `anthropic-beta` value not listed in `config/capabilities/betas.json`; no budget. The body limit on this route is 128 MiB, the [documented API limit](https://platform.claude.com/docs/en/api/errors#request-size-limits); capture keeps only bodies up to 8 MiB.

A provider's error is returned as it came. An error body with status 400, 401, 402, 403, 404, 413, 429, 500 or 529 is settled at zero, because [failed requests aren't charged](https://support.claude.com/en/articles/8977456-how-do-i-pay-for-my-claude-api-usage). Any other status without usage, a lost connection, a timeout or a client that goes away keeps the whole hold as unresolved: the provider may bill it.

The run's last event says `completed_transport`, `refusal`, `truncated`, `paused`, `upstream_error` or `unknown_outcome`. None means the task succeeded. Events never hold bodies or error messages.

In capture mode (`capture_content: true` and `server.capture_key_env`), both bodies are stored encrypted under `data/` beside the configuration. A capture failure records `capture_failed` and does not change the answer.
