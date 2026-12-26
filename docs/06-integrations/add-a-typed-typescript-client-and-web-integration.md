# The TypeScript client

`packages/client` (`@zipthink/client`) is a typed client for Node 24 and the
browser. It is not published: run `npm ci && npm run build && npm pack` there and
install the file it writes. Its types come from
[`contracts/openapi/control.v1.json`](../../contracts/openapi/control.v1.json).

| Import | For | Signs in with | Does |
|---|---|---|---|
| `@zipthink/client/server` | your server | project key | native run, preview, bypass, policies |
| `@zipthink/client/browser` | a page the gateway serves | session cookie | everything the web app does: preview, playground run, traces, comparisons, cancel, reports, reviews, policies |

A project key cannot inspect, compare, cancel a job or read a report: the
gateway refuses it. Never import `/server` into code a browser loads.
`@zipthink/client` itself has the error type, `decodeSse` and `readHandoff`, which
reads a handoff record of major version 1.

## Example

```ts
import { decodeSse, endsAnswer } from "@zipthink/client";
import { createServerClient } from "@zipthink/client/server";

const client = createServerClient({ baseUrl: "http://127.0.0.1:8787", projectKey });
const { traceId, response } = await client.run(
  {
    path: "/v1/messages",
    headers: { "anthropic-version": "2023-06-01" },
    body: { model, max_tokens: 64, stream: true, messages },
  },
  { signal }, // aborting cancels the run
);
if (response.ok && response.headers.get("content-type")?.startsWith("text/event-stream")) {
  for await (const event of decodeSse(response.body!, { isTerminal: endsAnswer })) use(event.data);
} else {
  use(await response.text());
}
```

The built-in mock connection answers whole, also when you ask for a stream.
Full files: [`examples/typescript/`](../../examples/typescript/).

## Failures

Nothing is retried. A refusal by ZipThink throws `ZipThinkError`, which holds
stable codes and no response text:

```json
{"kind": "rate_limited", "status": 429, "code": "capacity",
 "traceId": "trc_…", "delivery": "not_sent", "retryAfter": 2}
```

`delivery` says whether a provider may have the request; check it before you
send again. A provider's own error is returned by `run` as its `response`. An
abort throws `AbortError`, a stream that stops early throws `truncated`, and an
unreachable gateway throws `offline`.

For `createComparison` and `runPlayground` you pass an idempotency key
(`newIdempotencyKey()`). Keep it, and reuse it only to send that same
submission again.

## Changing the contract

Edit `control.v1.json`, then run `npm run generate` in `packages/client`. CI
fails if the generated file is stale or the client, web app or examples no
longer compile, and `test_i04_3` checks real gateway answers against the
contract.
