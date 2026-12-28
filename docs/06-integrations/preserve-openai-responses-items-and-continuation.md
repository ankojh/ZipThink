# OpenAI Responses and continuation

`POST /v1/responses` is the main route. It sends your request to the `selected`
connection once, and returns the items or events unchanged. Your request goes
unchanged too, unless a workload with a promotion approval shortens its input.
Nothing is run or retried. For limits, spending and errors see
[forwarding](../02-observe/forward-responses-and-provider-errors.md).

## Set up

Name an OpenAI connection with `selected:`. OpenAI stores a
response unless the request says `store: false`, so storing is off until you
allow it:

```yaml
selected: codex
connections:
  - alias: codex
    provider: openai
    base_url: https://api.openai.com
    auth: {kind: bearer, env: OPENAI_API_KEY}
    models: [gpt-6-luna]
    allow_stored_responses: true   # off when left out
```

```python
first = client.responses.create(
    model="gpt-6-luna", max_output_tokens=500, service_tier="default",
    input="Why did CI fail?",
)
client.responses.create(
    model="gpt-6-luna", max_output_tokens=500, service_tier="default",
    previous_response_id=first.id, input="Fix it",
)
```

Without `allow_stored_responses`, every request must say `store: false`; a
request that leaves `store` out is refused. ZipThink never adds or changes the
field. With `privacy.storage: none` only `store: false` works and nothing can
be continued. A request that continues one is never shortened. Without storing, send earlier items back in `input` yourself.

## Continuing a response

ZipThink continues only a response it saw, for the same project and connection,
for 30 days. A connection counts as the same while its name, provider, address,
sign-in kind and variable name are unchanged. **Putting another account's key in
the same variable cannot be seen here**; OpenAI then decides.

Only a completed or incomplete response of a request that stored it can be
continued. The history is billed as input again. ZipThink counts it in the cost
bound before sending, and charges once from the usage OpenAI reports. If the next
turn names another model, the bound assumes a full context window.

## What a request needs

- `max_output_tokens`.
- On a paid connection, `service_tier: "default"`, no cache lifetime settings
  and no fields ZipThink does not list.
- Function and custom tools only. The Codex CLI also sends hosted tools and
  leaves out some of the fields above, so it cannot use this route as it is. No `background`, `conversation`, `prompt`,
  `context_management`, `item_reference`, hosted tools, or files given by ID or
  URL.
- Images, files and `reasoning` or `compaction` items have no local size limit,
  so the cost bound assumes a full context window. Set spending limits to match.

Only `POST /v1/responses` exists: you cannot retrieve, resume, cancel or delete
a response through ZipThink. A response or event that says it failed is recorded
as failed, even after its text was complete.

## Failure response

An unknown, expired or foreign ID gets one answer (status 404), and nothing is
sent:

```json
{"error": {"code": "not_found",
  "fields": [{"field": "previous_response_id", "reason": "unknown_response"}]}}
```

The real body has more members, such as the trace ID. If ownership cannot be
read, the request is refused as unavailable.

## Turn continuation off

Remove `allow_stored_responses` (or set it `false`) and restart. Continuation
and storing stop for that connection; requests with `store: false` go on.
Responses OpenAI already stored stay there under its own retention.

## Not verified

- No call to OpenAI was made, and no client library was run against this route.
  Tests use a mock.
- Retention, billing and item types were read from OpenAI's pages on 2026-12-25.
- A new field value that made OpenAI do paid work would not be noticed.
