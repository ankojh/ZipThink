# Task economics, latency and uncertainty

`zipthink report JOB_ID --group-by workload [--json]` (with `serve` stopped) and `GET /zipthink/v1/reports/{id}` (signed-in browser) return one `ReportV1` of a comparison job. The report ID is the job ID. The schema is `contracts/v1/report.schema.json`. The same stored records give the same report; `inputs` holds their digests.

## Behavior

- A group is one workload (case profile), policy, model pair and observed cache state (`unknown` without evidence from both sides). Each is set against `direct` on the same case, repeat and intended cache state. Model changes are never pooled with compression.
- Cost per successful task is all attempts' spend (failed, fallback and helper calls included) over successful trials. Money is integer nanodollars and savings is `1 - candidate / direct`. The judge is `job_overhead`, apart from the arms. Subscription and local arms are listed apart, without prices.
- A ratio without a value has a `reason`. One unmatched pair, unknown charge or missing outcome blocks the savings of the whole group. An offline or mock job `measures no savings` and shows no percentage.
- Time runs from the runner taking a cell to its end. A cell taken twice or lost has none, and the first useful output is never observed today: both are counted as `unknown`. Percentiles cover known times only.
- Intervals are 95% percentile intervals over 2,000 resamples of whole task families with a fixed seed. Fewer than 10 families, or more than 5% undefined draws, is inconclusive.
- `promotion.eligible` needs: a complete matched metered comparison, savings of at least 20% and a success change of at least -2 points (both also at the interval's lower bound), a p95 end-to-end ratio of at most 1.2 (also at the upper bound) and no critical failure. No absolute latency budget is checked.

## Example

Over 100 matched tasks, `direct` spends $10 for 90 successes and the candidate $6 for 85. Savings per success is 36.47% and success changes by -5.00 points, so the group is rejected with `quality_loss`.

## Failure response

Read `completeness` and each group's `exclusions` and `promotion.reasons`. Settle unknown charges or review unscored trials, then run the report again; rerun the job for unmatched trials. If a report version is found wrong, do not use it as promotion evidence: fix it and recompute from the stored records.
