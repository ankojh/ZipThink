# Run contract and error types

`zipthink-core` defines who is asking (`Scope`), what is sent (`RunRequest` with a `NativeEnvelope`), what came back (`RunOutcome`) and what failed (`RunError`). JSON schemas, examples and extension rules are in [`contracts/v1/`](../../contracts/v1/README.md).

- A `NativeEnvelope` keeps the body byte for byte. Its view lists content blocks only, so it cannot by itself show that a body is safe to change.
- The project comes from the authenticated `Scope`, never from the client's JSON.
- `delivery` says what happened to transport. `task` stays `unknown` until something verifies it.
- `Measure` separates absent, unknown, estimated and measured. Unknown is not zero.
- `Provider`, `Store`, `Clock` and `EventSink` are object-safe traits. Their implementations live outside core.
- `Clock` reads time and waits (`sleep_until` a monotonic deadline) without naming an async runtime.

## Example

```rust
let header = RunHeader::from_json(header_json, &trace_id)?;
let native = NativeEnvelope::parse(Protocol::AnthropicMessages, body)
    .map_err(|e| RunError::malformed_body(e, trace_id.clone()))?;
let request = RunRequest::new(trace_id, scope, header, native)?;
let response = provider.send(request.clone()).await?;
let outcome = RunOutcome::delivered(&request, &response); // completed, task unknown
```

## Failure response

An error serializes to safe fields only. The upstream body is available solely through `upstream_body()`, for the authorized caller.

```json
{"origin":"provider","code":"upstream_rate_limited","stage":"upstream","retryable":true,
 "retry":"backoff","delivery":"completed","trace_id":"trc_example",
 "upstream_status":429,"upstream_request_id":"req_example"}
```

A bad ID returns 400 `invalid_id`. Another major version returns 422 `unsupported_version`, and a scope without `Run` returns 403 `denied`; both happen before any provider call. With `retry: ambiguous` the provider may have acted, so do not resend automatically.

No live provider was called. Network transport, storage and HTTP routes are not part of this change.
