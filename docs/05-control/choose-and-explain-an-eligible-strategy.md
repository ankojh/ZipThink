# Choose and explain an eligible strategy

`zipthink_planner::select` takes a snapshot and the estimated routes and returns
the route to run, with a reason for every route it did not take. It is a library
only: nothing calls it yet, it sends nothing, and the same input gives the same
answer in any order.

It checks in three steps.

1. **Hard limits**, for every route, direct, bypass, retries and fallbacks
   included: allowed destination and data class for each call, permitted models
   (another main model only with `allow_main_model_substitution`), endpoint
   features, recipient, delivery mode, extra calls, spend cap and deadline.
2. **Workload approval** with its revision, for every optimized route on live
   traffic. The caller supplies it; absent means not approved.
3. **Benefit**, only when the strategy is `adaptive`: direct's low cost less the
   route's high cost must reach `min_savings`. A free, unknown or low-confidence
   baseline or estimate stays direct.

Then the lowest high cost wins, then fewer calls, then direct, then the ID.

A **fixed strategy** (`input`, `output`, `both`, `handoff`) skips step 3 and the
cost comparison with direct, so it may cost more. It never skips steps 1 or 2.
If it cannot run, direct is taken.

`Purpose::Comparison` is for the evaluation runner: it needs mode `compare` or
`active` and no approval, since it produces the evidence approval rests on.

Unknown latency rejects an optimized route. Direct may still run, marked
`latency_unverified`; the runtime keeps the deadline.

The plan is permission to try, not a reservation. The runtime still reserves
money and counts every call, fallbacks included. Project and job balances are
checked there, not here.

## Example

Direct costs 100 and the threshold is 15%. A confident route at 85 qualifies;
one at 86 is rejected with `savings_below_minimum`. A short request whose prefix
is cached is answered `cached_prompt_cheaper`.

## Failure response

When no route passes, the error has a `kind`, `limit` or `permission`
(`invalid_routes` for duplicate IDs or an `adaptive` route), and the reasons for
each route. Send nothing. For a limit, raise the cap or deadline or shorten the
request; for a permission, change the deployment policy. A request cannot widen
it. Turning adaptive selection off or using bypass leaves only direct, under the
same limits.
