# Schedule capped comparison jobs

A job runs every case of an approved suite under each variant, repeat and cache stratum, and never spends past the total named for it.

## Behavior

- Approve suites by digest under `evaluation.suites` in the configuration. A request names a digest, never a path. A changed or withdrawn suite is neither listed nor run.
- Only the signed-in browser can list, start, read or cancel, so only it can start a paid job. The project API key cannot.
- `POST /zipthink/v1/compare` takes `{suite_digest, variants, repeats, seed, cache, mode, cap, price_revision, effort}` and an `Idempotency-Key` header. The same input under the same key returns the same job. `cache` defaults to `["cold"]`.
- A paid job needs a `cap` in USD, the current price sheet (`price_revision` in `GET /suites`) and durable storage. Before each send, one transaction holds the call's bound against the cap (settled, held and unresolved together) and the project, run and policy limits, which the cap never raises.
- An offline job spends nothing and reaches no connection. Its answers are scripted: it checks the harness and measures nothing about a model. The built-in policies are in [Matched baselines and trial controls](implement-matched-baselines-and-trial-controls.md).
- A cell that may have been sent is never sent again, also after a restart. Without a usage report it ends `unresolved` and its hold stays in the totals.
- `POST /compare/{id}/cancel` stops queued cells at once and cancels active calls. `GET /compare/{id}/events` streams content-free events after `Last-Event-ID` (or `?after=`), and answers 204 once nothing more will come.
- With `policy.privacy.storage: none` jobs live in memory, do not survive a restart, and paid jobs are refused.
- To pause, stop `serve`. Unsent cells wait for the next start.

## Example

```yaml
evaluation:
  suites:
    - {path: suites/core, digest: "sha256:4b2ce765d6016b54dfffd4a1454e1014a259e748177083cb4a2e4879f0f2b578"}
```

```text
POST /zipthink/v1/compare      (session cookie, Origin, x-zipthink-csrf, Idempotency-Key: nightly-1)
{"suite_digest":"sha256:4b2c...","variants":["direct"],"repeats":1,"mode":"offline"}

202 {"job_id":"job_...","cells":22,"mode":"offline","durable":true,"outbound_calls":false}
```

```sh
cargo test --locked --workspace test_d03
```

## Failure response

A refused submission creates no job. A paid request without a cap answers 422:

```json
{"error":{"code":"unsupported","fields":[{"field":"cap","reason":"required_for_paid"}]}}
```

A key reused with other input is 409, more than 8 unfinished jobs 429, and another project's job ID 404 like an unknown one. A cell the cap cannot cover fails with reason `budget_exceeded` and sends nothing.
