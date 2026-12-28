# Relay event streams without buffering the answer

`POST /v1/responses` with `"stream": true` returns the provider's status, allowed headers and bytes as they arrive, never re-serialized. A copy is read for usage, first content and the end of the stream. At most a few chunks wait for a slow client; then the provider is not read. Admission, budget and refusals are the same as for [other requests](forward-responses-and-provider-errors.md). Nothing is retried once the response has started.

```sh
curl -N http://127.0.0.1:8787/v1/responses -H "authorization: Bearer $ZIPTHINK_API_KEY" \
  -H 'content-type: application/json' \
  -d '{"model":"<listed model>","max_output_tokens":256,"service_tier":"default","store":false,"stream":true,"input":"Hi"}'
```

`policy.limits.deadline_ms` (default 30000) limits the whole stream, from admission to the last byte, including time spent waiting for a slow client. It is not an idle timeout, so a healthy long answer is cut when it runs out. Raise it for long answers.

OpenAI reports usage only in the last event, so the cost is settled only when `response.completed` or `response.incomplete` arrived with it. In capture mode the stream is stored as one response, redacted like any other; it is not stored if incomplete or over 8 MiB.

## When it fails

A cut stream keeps the whole hold as unresolved, because the provider may bill it, and the run ends `failed`:

| Reason | What happened | What the client sees |
| --- | --- | --- |
| `stream_error` | the provider sent an `error` event | that event, unchanged |
| `incomplete_stream` | the stream ended before a terminal event | the body ends |
| `client_disconnected` | the client left; the provider connection is closed | nothing |
| `deadline` | the deadline passed | the connection breaks |
| `unknown_outcome` | the provider connection was lost | the connection breaks |

`response.failed` is relayed as it came: the run ends `unknown_outcome` and the hold stays.

If an event cannot be read (malformed, a line over 4 MiB or data over 8 MiB), the bytes are still relayed, the counts are unknown and the hold stays. An error status is answered as for other requests.
