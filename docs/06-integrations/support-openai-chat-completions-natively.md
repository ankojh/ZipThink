# OpenAI Chat Completions

`POST /v1/chat/completions` sends your request to the OpenAI connection
unchanged, once, and returns the answer unchanged. Nothing is edited, optimized
or retried. Limits, policies, spending, capture, traces and bypass work as for
[Responses](preserve-openai-responses-items-and-continuation.md). `openai:` may name a
[local runtime](connect-an-approved-local-inference-server.md), which has its
own request rules.

## Set up

The `selected:` connection serves this route too. Name another one with
`openai:` only if Chat Completions should go elsewhere. List the connection in
`policy.privacy.allowed_connections`, set both spending limits above zero and
export `OPENAI_API_KEY`:

```yaml
selected: codex
connections:
  - alias: codex
    provider: openai
    base_url: https://api.openai.com
    auth: {kind: bearer, env: OPENAI_API_KEY}
    models: [gpt-6-luna]
```

Then point a client at the gateway with your project key:

```python
client = OpenAI(base_url="http://127.0.0.1:8787/v1", api_key=ZIPTHINK_API_KEY)
client.chat.completions.create(
    model="gpt-6-luna", max_completion_tokens=500, service_tier="default",
    messages=[{"role": "user", "content": "Why did CI fail?"}],
)
```

Only `content-type` and `accept` are passed on from your headers, with the
connection's own key. `OpenAI-Organization`, `OpenAI-Project` and other headers
are dropped.

## What a request needs

- One of `max_completion_tokens` or `max_tokens`, not both. Without it the cost
  has no bound. It counts once per choice (`n`).
- On a paid connection, `service_tier: "default"`, and no `prompt_cache_options`
  or `prompt_cache_retention`.
- A paid connection refuses fields ZipThink does not list, including ones OpenAI
  adds later. The mock passes them on unchanged.
- No work run by OpenAI: hosted tools, web search, audio, predicted outputs,
  moderation, `store` or background runs. Function and custom tools are fine.
- A model with a rate in `config/prices/openai-2026-12-25.json`
  (`gpt-6.2-sol`, `gpt-6.1-terra`, `gpt-6-luna`), at `https://api.openai.com`.

Usage is read only when OpenAI sends it. A stream needs
`stream_options: {"include_usage": true}`; without it the cost stays unknown and
the reserved amount stays held. So does any failed or interrupted call.

## Failure response

A refused request is not sent. For example, without a token limit (status
422):

```json
{"error": {"code": "unsupported",
  "fields": [{"field": "max_completion_tokens", "reason": "set_max_completion_tokens_or_max_tokens"}]}}
```

The real body has more members, such as the trace ID. A provider's own error is
returned as it came.

## Not verified

- No call to OpenAI was made. Tests use a mock and the `openai` npm client.
- Prices and limits were read from OpenAI's pages on 2026-12-25.
- The listed fields are checked by name. A new value inside one of them that
  made OpenAI do paid work would not be noticed.
