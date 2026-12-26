# Test learned routing against fixed rules

**No model was called. Every outcome, price, cost and latency is synthetic, written by a seeded script with a hidden rule. These figures show that the method runs, not that learned routing helps. Nothing here is a reason to adopt it, and the runtime still selects by the fixed rules: nothing registers this predictor.**

Generated; do not edit. Regenerate from the repository root:

```sh
python3 research/routing/evaluate.py > research/reports/test-learned-routing-against-fixed-rules.md
```

## Behavior

- Features are the allowlist in `contracts/research/features.schema.json`; outcomes, later cost and content are refused by name.
- Training is on earlier days; held-out rows share no project and no family with it. The split is frozen before fitting.
- The `rules` arm is G02's real decision: `zipthink_planner::select` run on these cases and frozen in `fixtures/research/routing/g02.json`. A change to the planner, cases or prices makes the fixture stale and the study refuses it.
- G02's hard filters run before the predictor and on its answer. It abstains to G02 on low confidence, an unseen profile or new prices.
- Every other arm also uses only routes G02 allowed; `direct` or a fixed route falls back to direct, then G02.

## Example

`predict(['direct', 'input'], features, model)` returns `[('input', 0.93), ('direct', 0.95)]` (cheapest confident first) or `Abstain('low_confidence')`.

## Failure response

| Event | Result |
| --- | --- |
| Outcome, content or unlisted feature | Refused |
| No route at or above the confidence threshold, or workload never trained | G02's decision |
| Forbidden route recommended | G02's decision; the route is not called |
| Price revision differs from the frozen G02 decision | Refused; with a fresh decision, the old model abstains |
| Consent withdrawn | Rows leave, new dataset revision, models fitted on them flagged and abstaining |

## Results (synthetic, held out)

59 tasks; 1 more had no permitted route and nothing was sent. Coverage (predictor decided): 0.831. Abstained: unseen_profile 10.

|  | direct | best fixed (both) | G02 rules | learned |
|---|---|---|---|---|
| success rate | 0.932 | 0.678 | 0.644 | 0.695 |
| cost per task (µ$) | 28562 | 17619 | 15449 | 16642 |
| cost per success (µ$) | 30639 | 25988 | 23987 | 23948 |
| mean latency (ms) | 1810 | 2212 | 2337 | 2291 |
| p95 latency (ms) | 2919 | 3012 | 3012 | 3012 |
| successes | 55 | 40 | 38 | 41 |
| regret: missed successes | 3 | 18 | 20 | 17 |
| regret: excess cost per shared success (µ$) | 10687 | 3115 | 37 | 1673 |
| failures | missing_fact 2, wrong_answer 2 | missing_fact 19 | missing_fact 21 | missing_fact 18 |

Regret is against the cheapest successful route G02 allowed for the same task, known only afterwards.

### Paired bounds: learned minus each baseline

95% percentile bootstrap over 12 held-out families. So few families make the bounds rough.

| measure | vs G02 rules | vs best fixed (both) | vs direct |
|---|---|---|---|
| success rate | 0.051 [0.000, 0.133] | 0.017 [-0.034, 0.069] | -0.237 [-0.383, -0.102] |
| cost per task (µ$) | 1192 [290, 2520] | -978 [-2053, -108] | -11920 [-14601, -9520] |
| cost per success (µ$) | -39 [-3334, 2707] | -2041 [-4132, 388] | -6691 [-11522, -759] |
| mean latency (ms) | -46 [-134, 31] | 79 [5, 153] | 481 [387, 569] |

## Calibration

156 held-out (task, allowed route) pairs; Brier score 0.169.

| predicted range | pairs | mean predicted | observed |
|---|---|---|---|
| 0.00-0.25 | 14 | 0.145 | 0.571 |
| 0.25-0.50 | 15 | 0.449 | 0.600 |
| 0.50-0.75 | 0 | unknown | unknown |
| 0.75-0.90 | 49 | 0.834 | 0.776 |
| 0.90-1.00 | 78 | 0.948 | 0.897 |

## Drift

Success rate by time window. The synthetic rule makes compressed log triage worse in the last one.

| window | tasks | coverage | direct | best fixed (both) | G02 rules | learned |
|---|---|---|---|---|---|---|
| days 90-129 | 20 | 0.750 | 0.850 | 0.650 | 0.650 | 0.650 |
| days 130-159 | 20 | 1.000 | 0.950 | 0.800 | 0.750 | 0.850 |
| days 160-189 | 19 | 0.737 | 1.000 | 0.579 | 0.526 | 0.579 |

## Negative results and cases

- The learned arm succeeded on 41 of 59 tasks, `direct` on 55. It is cheaper than direct and much less often right.
- Its gain over G02 is 3 task(s), and its paired success bound reaches zero.
- Calibration is poor below 0.50: those routes succeeded far more often than predicted.

Every held-out failure of the learned arm:

| case | workload | day | learned | G02 | G02 succeeded | failure |
|---|---|---|---|---|---|---|
| case_075 | log_triage | 111 | both | both | no | missing_fact |
| case_077 | document_answer | 110 | both | both | no | missing_fact |
| case_079 | document_answer | 111 | both | both | no | missing_fact |
| case_085 | code_review | 126 | both | both | no | missing_fact |
| case_086 | code_review | 120 | both | both | no | missing_fact |
| case_089 | translation | 127 | both | both | no | missing_fact |
| case_091 | translation | 113 | both | both | no | missing_fact |
| case_092 | document_answer | 132 | both | both | no | missing_fact |
| case_099 | code_review | 154 | both | both | no | missing_fact |
| case_110 | document_answer | 142 | both | both | no | missing_fact |
| case_115 | code_review | 169 | both | both | no | missing_fact |
| case_117 | log_triage | 173 | input | input | no | missing_fact |
| case_118 | log_triage | 177 | both | both | no | missing_fact |
| case_120 | log_triage | 184 | both | both | no | missing_fact |
| case_122 | translation | 169 | both | both | no | missing_fact |
| case_123 | translation | 166 | both | both | no | missing_fact |
| case_124 | translation | 162 | both | both | no | missing_fact |
| case_125 | translation | 177 | both | both | no | missing_fact |

## Inference time and cost

Median 25.6 µs, p95 28.0 µs over 12000 choices. One measurement, Python, one machine. G02's own time was not measured. The predictor makes no provider call; its local CPU time is not priced. Refresh with `--measure`.

## Provenance and withdrawal

- Seed 2; 72 training rows from prj_a, prj_b, prj_c; price revision routing-rates-synthetic-1.
- Split digest `25496c2d27ef04bd10bb8388b13e45c496369af7022a7014af153ac66fd1a972`
- Dataset revision `8a33d9dd6e40ce67a918c4cea6df62c801d711da7c08a1aa5e78834854e4bc7d`
- Model revision `d4683a3afcd144950130640b1fbfbcd26b26293dff1a3898a6c9c2276b37eee9`
- G02 source digest `f495818816958e3ec1e00bdf5b0f2c6a6becdf33a8cb480c2220c7b7b85b50fb`
- Withdrawing prj_a gives dataset revision `17c7b030f20542c6…`, and this model is flagged for retraining.

## How the G02 fixture was made

`research/routing/freeze_g02.rs` (steps in its header; not part of the Cargo workspace) reads `cases.json` and `rates.json`, builds five candidates per case (`direct`; `input` with a helper reading the input and the main model 2/5 of it; `output` with 200 main tokens and a renderer; `both`; `outsider`, an `input` whose helper is on a disallowed connection), runs `estimate` with certain stage probability and fixed output tokens, then `select` with `Purpose::Comparison`, `strategy: adaptive` and the case's spend cap. `allowed` is every route with no permission or limit reason. Supported capability resolutions were assumed.

## Not verified

- No real outcome, price, usage or latency, and no consent from a real team.
- The hidden rule depends on the same facts the predictor reads, which flatters it.
- Only G02's selection is real; its estimator ran on invented sizes and prices.
- The freeze program is not compiled by any check, so a planner API change can break it unnoticed until the next freeze.
