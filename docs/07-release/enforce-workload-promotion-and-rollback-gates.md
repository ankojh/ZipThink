# Enforce workload promotion and rollback gates

A workload in `active` mode with the `input` or `adaptive` strategy optimizes a
request only under a promotion record. A record is for one project, workload,
model, connection, price sheet, policy revision, set of request features, suite,
adapter and scorer. Anything else is not covered, and neither is mock or offline
evidence on any connection but the built-in mock.

1. **Plan** before running: `zipthink policy promotions plan FILE` freezes the
   key, sample size, latency budget, expiry and first cohort.
2. **Run** the comparison job, then `attach ID JOB_ID`. The gateway reads the
   held-out results itself. A record takes one job, once it has completed.
3. **Attest** the nine drills: `attest ID FILE`.
4. **Activate** the policy revision with the record's id as evidence.
5. **Grow** the cohort with `grow ID BASIS_POINTS`, after its window and runs.

Success may fall at most 2 points, savings must be at least 20% and p95 time at
most 1.2 times the baseline, each with its interval. A limit that the interval
does not settle is inconclusive, which approves nothing.

For example, a record planned for `build` refuses to activate `other` with
`changed_workload`. Requests of `build` whose `x-zipthink-task` falls in the
cohort are reduced; the rest go as they came. A case of the suite with a request
the gateway does not recognize (`cache-01` in the core suite) covers nothing.

## When something goes wrong

- Any doubt at admission (expired, changed, bypass, no task, outside the cohort,
  an unsupported request) sends the original request, once.
- `critical ID`, or a broken invariant, withdraws the record at once, in memory
  before storage, and rolls the policy back. Streams already committed finish.
- A slower or costlier cohort is paused after 10 runs, and its tasks go direct.
  Activating the revision again starts the cohort over at its first size.
- A restore invalidates every record. Records are append-only and hold no
  content.

## Limits

- No metered study has been run, so nothing is approved for live traffic.
- Comparison jobs send non-streaming requests, so no record covers a streaming
  one: it is sent as it came (`changed_features`).
- The gateway does not stop anyone from running several jobs after a plan and
  attaching the best. Agree on the job before it runs.
- Cohort run counts are kept in memory and start again after a restart.
- An offline job names no model, so only a paid job's models are compared.

## Tests

    cargo test --locked -p zipthink-eval test_j05_1
    cargo test --locked -p zipthink-eval test_j05_2
    npm --prefix apps/web run test:e2e -- --grep test_j05_3

`test_j05_3` writes a simulated metered study into its own database, because no
test may run a paid one.
