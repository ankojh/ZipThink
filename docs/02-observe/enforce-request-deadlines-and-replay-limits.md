# Enforce request deadlines and replay limits

Every provider call goes through `zipthink-runtime`. Each admitted run has one
`RunBudget`: a deadline, one count of extra calls shared by compressor,
recovery, renderer, retry, repair and fallback, lower limits for recovery rounds
and repairs, and the committed and cancelled flags. Observe mode has no extra
calls. An attempt goes `queued -> reserved -> dispatch_intent -> streaming? ->
settled or unresolved`, with its cost held before the send.

- Hold the main call's cost (`hold_main`) before a paid helper.
- A retry happens only when the request never left or got a 429, and
  `Retry-After` fits in the time left. A date in that header is not retried.
- Nothing starts after `Attempt::commit`, the deadline or cancellation.

## Example

```rust
let budget = coordinator.budget(spec, policy, &shutdown)?;
let mut attempt = coordinator.dispatch(&budget, call).await?;
let body = attempt.read_to_end(limit).await?; // finish the attempt on errors too
attempt.finish(evidence).await?;
```

## When it fails

- `budget_exceeded` or `denied`: a counter or cap ran out. Nothing was sent.
- `deadline` or `cancelled`: if delivery is not `not_sent`, the provider may
  have charged, and the hold stays.
- A lost reply, a dropped client or missing usage leaves the attempt
  **unresolved**: the whole hold stays and no other answer is requested for that
  run. `RunBudget::unresolved` lists the attempts; the ledger settles them when
  evidence arrives.
- A 429 that was retried has no usage, so its hold stays too.
- A helper call that got a 429 is not retried: the original request is sent.
- A recovery call is never retried, not even one that was not sent.

On shutdown, call `Coordinator::drain` before closing the store.
