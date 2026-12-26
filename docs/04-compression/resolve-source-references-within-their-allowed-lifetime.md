# Source recovery

A source handle recovers omitted bytes. It is random, names one source and grants nothing: each read checks
project, principal, session or run, revision, destination, ranges and expiry again. Ranges are half-open
UTF-8 byte ranges, and a range that splits a character is refused.

| Store | Holds originals | Lifetime |
| --- | --- | --- |
| `RunSources` (`zipthink-context`) | in memory, one run | until the run's guard drops, or its deadline |
| `SessionSources` (`zipthink-store`) | encrypted, one session | the settings' time to live |
| `CallerStore` (`zipthink-context`) | in your `CallerSources` | your record's expiry |

The last two need `privacy.source_retention: session`, a session ID and `SourceCaller::with_retention`.
The default, `request`, keeps nothing past the run. Session retention needs `server.capture_key_env` but does
not turn capture on, and capture does not turn it on. `privacy.storage: none` rejects it. `zipthink doctor
--offline` reports the setting and whether the key is usable.

A session store keeps exact bytes or nothing. Text that redaction would change is refused and stays in request
memory. Deleting a trace's content deletes its retained sources, also in a restored backup. Starting with
retention off deletes all of them.

Default limits: 8 MiB per source, 32 MiB and 4096 sources per run, 1 MiB and 256 ranges per read.

## Example

```rust
let caller = SourceCaller::of(&request, deadline);
let sources = RunSources::open(clock, caller.clone(), SourceLimits::default());
let allowed = map_block(block, 0, &[TextSpan { start: 0, end: 120 }]).ok_or(PutError::Invalid)?;
let source = NewSource { allowed: &allowed, text, destinations: &block.destinations };
let handle = sources.put(&caller, source).await?;
let bytes = sources.resolve(&caller, &Resolve { handle, revision: 0, ranges, destination }).await?;
```

## Failure response

Every refused read or revocation is `Unavailable` ("source unavailable"): absent, foreign, stale, expired,
revoked, forbidden or malformed are not told apart. A caller store that does not answer in the run's remaining
time gives the same result, and no other store is tried. `put` says why nothing was kept (`PutError`), without
content. Paths and URLs are never opened.
