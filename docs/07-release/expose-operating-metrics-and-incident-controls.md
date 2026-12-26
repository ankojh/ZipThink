# Operating metrics and incident controls

The Operations screen (`/operations`, for admins and operators) reads
`GET /zipthink/v1/operations`: readiness, bypass state and last change, queue,
runs, attempts, retries, fallbacks, spend, held and unknown exposure, deletion
backlog, latency, cache mix and alerts. `/healthz` asks no provider.

```yaml
limits: {global: 64, project: 64, provider: 64} # optional; may only lower
metrics: {export: true} # off unless set
```

With export on, `GET /zipthink/v1/metrics` serves Prometheus text to the project
key, an admin or an operator. Nothing is pushed anywhere. Under
`privacy.local_only` it is served only if the gateway's own address is local.
Labels are `protocol`, `strategy`, `stage` and `outcome`, each from a fixed set.

Alerts are checked every 10 seconds, shown on the screen and written to the
server's terminal as `alert NAME firing|recovered value N`. Runbooks:
[unknown spend](../runbooks/unknown-spend.md),
[throttling](../runbooks/throttling.md),
[stuck cleanup](../runbooks/stuck-cleanup.md),
[database pressure](../runbooks/database-pressure.md),
[policy errors](../runbooks/policy-errors.md).

## Limits of this work

- Counts, histograms and alert windows are in memory and reset on restart. Spend,
  held amounts and the deletion backlog come from the database.
- Run counts and end-to-end times cover live requests, not comparison jobs'
  runs; their calls and retries are counted.
- The live routes never retry, so their retry count stays 0.
- Thresholds are code defaults. Only mocks were used: no real provider.

## Tests

    cargo test --locked -p zipthink-server --test operations test_j03_1
    npm --prefix apps/web run test:e2e -- --grep test_j03_2
    cargo test --locked -p zipthink-server --test operations test_j03_3
