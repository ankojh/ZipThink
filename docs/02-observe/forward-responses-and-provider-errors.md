# Forward Responses and provider errors

`zipthink serve` accepts `POST /v1/responses` with the project key and sends your bytes, unchanged, to the `selected` connection, once. The provider's status, body and allowed headers (`content-type`, `content-encoding`, `x-request-id`, `retry-after`, `retry-after-ms`, `x-ratelimit-*`) come back unchanged, plus `X-ZipThink-Trace-Id`. [Responses and continuation](../06-integrations/preserve-openai-responses-items-and-continuation.md) says what a request may hold. The gateway key and `X-ZipThink-*` headers are never sent upstream.

## Set up

A send needs all of: the connection's `base_url` and `models`, its alias in `policy.privacy.allowed_connections`, a price row in `config/prices/`, `privacy.storage` other than `none`, and both limits above zero:

```yaml
spending:
  project_limit_usd: "5.00"   # applied at every start; "0.00" (default) denies
policy:
  limits:
    max_spend_usd: "0.50"     # one request
```

Before a send, the most it could cost is held against both limits: every input byte counted as a token (the whole context window for images, files and `reasoning` or `compaction` items), `max_output_tokens` of output, and the dearest rate that could apply. So a limit must cover the worst case, not the usual cost. A request with hosted tools is refused (see [Preserve caller tools](preserve-caller-tools-artifacts-and-opaque-state.md)), as are fields this version does not know, which cannot be bounded. `policy.limits.deadline_ms` ends a request that takes longer. `stream: true` is relayed as it arrives; see [Relay event streams](relay-event-streams-without-buffering-the-answer.md).

```sh
curl http://127.0.0.1:8787/v1/responses -H "authorization: Bearer $ZIPTHINK_API_KEY" \
  -H 'content-type: application/json' \
  -d '{"model":"<listed model>","max_output_tokens":256,"service_tier":"default","store":false,"input":"Hi"}'
```

## When it fails

Refused locally, with nothing sent (`error.fields` names the cause): invalid JSON or a repeated key; no `model` or `max_output_tokens`; a model that is not listed or priced; on a paid connection, no `service_tier: "default"`; no `store: false` where storing is off; no budget. The body limit on this route is 128 MiB; capture keeps only bodies up to 8 MiB.

A provider's error is returned as it came. OpenAI does not document which failed requests are free, so an error keeps the whole hold as unresolved, as does any answer without usage, a lost connection, a timeout or a client that goes away: the provider may bill it. Each one uses up part of `project_limit_usd` for good; see [unknown spend](../runbooks/unknown-spend.md).

The run's last event says `completed_transport`, `refusal`, `truncated`, `upstream_error` or `unknown_outcome`. None means the task succeeded. Events never hold bodies or error messages.

In capture mode (`capture_content: true` and `server.capture_key_env`), both bodies are stored encrypted under `data/` beside the configuration. A capture failure records `capture_failed` and does not change the answer.
