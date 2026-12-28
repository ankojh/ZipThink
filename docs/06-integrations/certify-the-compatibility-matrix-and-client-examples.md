# Reproduce a client result

The [client matrix](../client-compatibility.md) covers exact requests from the
[capability registry](../compatibility.md). For example, the Responses tool loop
uses the pinned Hyper loopback client and a synthetic tool result. From the
repository root, replay it and the other published examples offline with

```sh
cargo test --locked --workspace test_i07_3
```

Each request runs directly against a fresh mock and through the authenticated
gateway against an identical script. Observe mode proves native delivery only.
The comparison checks send counts, request bytes and headers, response status,
selected headers, ordered bytes and completion. Host and gateway credentials
differ by design. Separate probes in `test_i07_2` cover streams, cancellation,
continuation, errors, cache markers, unknown blocks and exact schemas. They
grant no additional combinations.

A mismatch such as `request.body` stops certification without printing content.
Unknown cases send nothing. Missing or conflicting evidence and changed pins
invalidate support. Review changes before rerunning the command with
`ZIPTHINK_REFRESH_COMPAT=1` to regenerate the matrix and
[revision report](../../examples/clients/evidence.json) from passing runs.

## Optional paid check

The separate `live_compat` server example accepts only the fixed synthetic
“Reply with OK.” request. It requires `OPENAI_API_KEY`, rates reviewed today
(UTC) and all three arguments in order, `--authorize-openai`,
`--approve-synthetic-ok` and `--cap-usd=0.01`. It uses the gateway and a
persistent one-cent project limit under `.zipthink/live-compat`. It requires a completed
reply of `OK` with reported usage. Its result does not certify a provider or
change the mock matrix.
