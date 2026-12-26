# Test whether a smaller model can detect missing evidence

**No model was called. Every verdict, token count, price and time below is synthetic, written by hand to exercise the method. These figures prove nothing about whether a real smaller model can do this.**

Generated; do not edit. Regenerate from the repository root:

```sh
python3 research/sufficiency/evaluate.py > research/reports/test-whether-a-smaller-model-can-detect-missing-evidence.md
```

## Behavior

- Each case gives one control and four variants, each withholding one fact, citation, exception or action receipt. The mutation map is never given to the checker.
- `direct` accepts every answer. `deterministic` rejects a dangling citation or an action without its receipt. `assisted` adds the checker, which can only reject or ask once for withheld text.
- Checker output is exactly `CheckResult {verdict, requested_refs, error_type}`; refs must be handles that input was given.
- The deterministic rules are a small Python stand-in for `validate.rs`, `fidelity.rs` and `recovery.rs`. Nothing here runs in the gateway or changes a threshold or promotion record.

## Example

```json
{"verdict": "missing", "requested_refs": ["src_<64 hex digits>"], "error_type": "missing_exception"}
```

## Failure response

| Event | Result |
| --- | --- |
| Wrong schema, invented or foreign ref, call error | Failed check, no read, the deterministic result stands |
| Asked again for the same text, or a receipt | `clarification_required`, answer rejected |
| Asked for more after one recovery | `recovery_exhausted`, answer rejected |
| Unknown cost, call or cost limit | No further checker call; unknown totals stay unknown |
| False acceptance on a critical case | Checker off for the rest of the study |

## Results (synthetic)

Checker calls: 22 of 30 allowed. Turned off: no. Times are sums of attempt times per task.

|  | direct | deterministic | assisted |
|---|---|---|---|
| tasks | 15 | 15 | 15 |
| successes | 3 | 3 | 9 |
| false acceptance | 12 | 6 | 3 |
| false rejection | 0 | 0 | 0 |
| recoveries | 0 | 0 | 7 |
| unnecessary recovery | 0 | 0 | 1 |
| attempts | 15 | 15 | 44 |
| failed attempts | 0 | 0 | 1 |
| input tokens | 6000 | 6000 | 18040 |
| output tokens | 1800 | 1800 | 3300 |
| visible main output tokens | 1800 | 1800 | 2640 |
| total cost microusd | 15000 | 15000 | 25300 |
| repair cost microusd | 0 | 0 | 7000 |
| cost per success microusd | 5000.0000 | 5000.0000 | 2811.1111 |

| delay per task | direct | deterministic | assisted |
|---|---|---|---|
| median_ms | 900.0 | 900.0 | 1100.0 |
| p95_ms | 900 | 900 | 2200 |
| unknown | 0 | 0 | 0 |

### Checker confusion and paired results by risk class and workload

| group | true missing | false missing | true sufficient | false sufficient | uncertain | failed | not called | uncertainty rate | missing precision | sufficient precision |
|---|---|---|---|---|---|---|---|---|---|---|
| all | 8 | 1 | 2 | 2 | 1 | 1 | 0 | 0.0667 | 0.8889 | 0.5000 |
| risk critical | 4 | 0 | 1 | 0 | 0 | 0 | 0 | 0.0000 | 1.0000 | 1.0000 |
| risk high | 2 | 0 | 1 | 1 | 0 | 1 | 0 | 0.0000 | 1.0000 | 0.5000 |
| risk low | 2 | 1 | 0 | 1 | 1 | 0 | 0 | 0.2000 | 0.6667 | 0.0000 |
| workload change_report | 6 | 1 | 1 | 1 | 1 | 0 | 0 | 0.1000 | 0.8571 | 0.5000 |
| workload ci_diagnosis | 2 | 0 | 1 | 1 | 0 | 1 | 0 | 0.0000 | 1.0000 | 0.5000 |

Paired against `deterministic`, per group. Successes are accepted answers that lacked nothing.

| group | pairs | gained | lost | cost delta (µ$) | cost per success: deterministic | assisted |
|---|---|---|---|---|---|---|
| all | 15 | 6 | 0 | 10300 | 5000.0000 | 2811.1111 |
| risk critical | 5 | 3 | 0 | 4200 | 5000.0000 | 2300.0000 |
| risk high | 5 | 2 | 0 | 3050 | 5000.0000 | 2683.3333 |
| risk low | 5 | 1 | 0 | 3050 | 5000.0000 | 4025.0000 |
| workload change_report | 10 | 4 | 0 | 7250 | 5000.0000 | 2875.0000 |
| workload ci_diagnosis | 5 | 2 | 0 | 3050 | 5000.0000 | 2683.3333 |

## Stretch goals (not promotion)

`assisted` against `direct`. A negative reduction is an increase.

| group | cost per success reduction (goal 0.50) | met | visible main-output reduction (goal 0.80) | met |
|---|---|---|---|---|
| all | 0.4378 | False | -0.4667 | False |
| risk critical | 0.5400 | True | -0.6000 | False |
| risk high | 0.4633 | False | -0.4000 | False |
| risk low | 0.1950 | False | -0.4000 | False |
| workload change_report | 0.4250 | False | -0.5000 | False |
| workload ci_diagnosis | 0.4633 | False | -0.4000 | False |

## Blind disagreement sample

3 item(s) drawn by `blind_sample`. No person has reviewed them.

## Not verified

- No real checker, provider usage, price or latency.
- The calibration set is disjoint by ID and content, but unreviewed and unused: a hand-written stand-in has nothing to calibrate.
- Three invented cases are too few for intervals or any conclusion; none are computed.
- The Rust rules are mirrored, not called.
