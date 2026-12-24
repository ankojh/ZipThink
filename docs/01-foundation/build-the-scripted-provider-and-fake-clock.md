# Scripted provider and fake clock

`zipthink-fixtures` is a mock model provider that needs no key or network. `zipthink-test-support` adds the test-only parts: a `FakeClock`, `SeededIds`, a loopback client and `assert_finished`. Product code may depend on the first, never on the second.

A scenario ([`fixtures/provider/v1/`](../../fixtures/provider/v1/)) is an ordered list of steps. Each names the expected method, path and optionally body (`exact` or `json`), then gives a `response` (status, headers, chunks, `disconnect_at`) or a `fault` (`stall`, `connection_loss`). One step answers one dispatch. `"required": false` allows a step to be skipped; `"repeat": true` starts over for a mock that keeps serving.

- Throttling is a 429 response with `retry-after`. Malformed data and duplicate events are chunks. Use `hex` to split a character.
- Omitted `usage` is unknown, not zero. A dispatch's `charge` is `absent` if `possible_charge` is false, `unknown` until a response with known counters completes, and otherwise an estimate from the artificial [price table](../../fixtures/provider/v1/prices.json).
- `MockProvider` and `MockServer` (loopback only) share a `Script` cursor. `Script::dispatch` returns an `Exchange` that yields chunks. Request bodies are kept only after `record_requests()`.

## Example

```rust
let script = Script::new(Scenario::from_json(json)?)?;
let clock = FakeClock::new();
let provider = MockProvider::new(script.clone(), Arc::new(clock.clone()));
let response = drive(&clock, provider.send(request))?; // advances through each delay
assert_finished(&script);
```

`drive` panics at once on a stall. For real loopback I/O, wrap waits in `within` (5 s limit) and move time with `wait_for_pending` and `advance_to`.

## Failure response

An extra or mismatched dispatch consumes no step and names only the case and step: `case mock-success step main: unexpected_call`. In process it is a `conflict` error with `delivery: not_sent`; over HTTP, status 409. `assert_finished` reports it even if the caller swallowed it, and also reports unused required steps.

## Limits

Scenarios are synthetic; never save production traffic. To quarantine a broken set, add a new version directory and keep the old one. `Provider::send` buffers, and its errors carry no response headers, so read `retry-after` over HTTP. The offline guard covers the harness's own client and server; it is not a system firewall. No live provider behavior is modeled or verified.
