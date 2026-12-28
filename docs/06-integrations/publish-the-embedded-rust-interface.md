# Publish the embedded Rust interface

`zipthink-sdk` runs ZipThink inside your Rust application, with no listener. You give it a provider, a store, a
clock and a policy, and it sends your native request bytes once, as the gateway does.

## Example

```rust
let client = ClientBuilder::new()
    .provider(connection, Arc::new(my_provider))  // your own transport
    .store(Arc::new(MemoryStore::new(clock.clone())))
    .clock(clock)
    .policy(policy)
    .prices(prices, "my-connection")
    .build()?;
let mut answer = client.run(&caller, Input::responses(body), RunOptions::default()).await?;
while let Some(chunk) = answer.chunk().await { use_it(chunk?); }
client.shutdown().await;
```

`preview`, `inspect`, `compare`, `comparison`, `cancel` and `handoff` are the other calls. Complete programs that
run offline are in [`examples/embedded/`](../../examples/embedded/): `cargo run -p zipthink-sdk --example memory_only`.

## Failure response

| Failure | Response |
|---|---|
| A part is missing from the builder | `BuildError::Missing("provider")` and so on; nothing is read or sent. |
| The caller lacks the operation | `denied`, nothing sent. |
| The call's policy asks for a wider permission | `malformed_request`, nothing sent. A larger cap or deadline, or a weaker protection, is ignored. |
| The recipient reads no handoff version written here | `unsupported_version`, nothing sent. |
| Paid work with no price row, or under a cap with no ledger | `budget_exceeded`, nothing sent. |
| The connection is lost mid answer | `chunk` returns `transport` once, delivery `incomplete`. Nothing is retried. |

`Scope` is the authorization: build it from your own authentication, never from request input.

## Feature flags

The default has none, and compiles no HTTP client, server or TLS library. `http` adds
`ClientBuilder::network(connection, secrets)`, ZipThink's own network adapter.

## Async ownership

You own the Tokio runtime. Dropping the `run` future, or an `Answer` before its end, cancels the provider call.
`Client::cancel` does the same by the `trace` you put in `RunOptions`. Originals given to a run are revoked when its
answer ends, unless the policy retains them for a session and you gave `.sources(store)`. Call `shutdown` before you
close the store, after you read or drop the answers.

## Version and error compatibility

[`contracts/v1/sdk/sdk.json`](../../contracts/v1/sdk/sdk.json) names the SDK, run and handoff versions, the features
and the error codes. A minor version may add codes, so match them with a fallback. `zipthink-server` still exports the
names that moved to `zipthink-engine`; `Controls::with_operations` now receives `&zipthink_engine::Caller`.

## Limits

- Nothing is published to a registry. `scripts/package-sdk.sh <empty folder>` writes the crates and the files they
  compile from into a folder you can depend on by path. Registry packaging is not built.
- The default features still compile SQLite.
- Without `.ledger(..)` only free calls are sent (a local runtime, or rows priced at zero), and `inspect` has no
  attempts or charges.
- Your provider is your code. ZipThink checks the connection, model, policy and spend before each call, `local_only`
  included, but cannot see where that code then sends the request.
- `preview` plans `/v1/responses` only. A comparison needs a `Jobs` that you build and start.
- Only the offline mock has been exercised; no live provider is verified.
