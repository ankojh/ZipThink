# Matched baselines and trial controls

`zipthink compare` runs one frozen suite under several policies, so that each pair differs only in what its policy may change.

## Behavior

- `direct` sends the original request byte for byte. `brevity` adds one versioned instruction (`brevity.1`) to the last user turn and changes nothing else. `cheap` changes only the model, to `evaluation.cheap_model`; it is a model change, never pooled with the compression comparison. Metered runs use `evaluation.main_model`. Neither model has a default.
- A job fixes its models, effort, output limit and order when it is created. A policy that changes more than its group allows fails its cell (`controls_changed`) before any send.
- The seed decides the stored order. Each case runs its policies in a permuted order that rotates across repeats. `compare` sends in that order; `serve` has two workers, so its order is only approximate.
- Each trial records the changed request paths (never content), the answering model and the observed cache: `warm` or `cold` only from reported usage, otherwise `unknown`. Offline trials are always `unknown`.
- No warm-up calls or cache breakpoints are sent. A cache intent is only an intent; usage that contradicts it is flagged `cache_mismatch`.
- Pairs are judged against `direct` when read, without deleting anything: `comparable`, `model_change`, `partial`, `snapshot_differs` (a moved model alias, or a metered answer that names no model), `controls_differ`, `cache_differs` or `no_baseline`. A pair's cache is `unknown` unless both sides were observed alike.
- Answers are not stored.

## Example

The suite name is matched against the suites approved under `evaluation.suites`.

```sh
zipthink compare --suite coding --policies direct,brevity,cheap --repeat 3 --seed 7 --offline
zipthink compare --suite coding --policies direct,brevity --metered --max-spend 2 --price-revision REVISION
```

Offline (the default) answers are scripted: it checks the harness and measures no savings. `--metered` spends real money with the configured provider, within `--max-spend` and the project and run limits.

## Failure response

A misspelt policy, a metered run without `--max-spend` or a stale price revision, an unknown suite, or `cheap` without a `cheap_model` of its own exits 2 before a job exists. While `zipthink serve` runs on the installation, `compare` stops and asks you to stop it.

Exit 1 means some cell did not complete; every cell is still printed and stored. Ctrl-C cancels the job. If the process is killed instead, the next `serve` runs its remaining cells, within the job's limit.

## Verification

```sh
cargo test --locked -p zipthink-eval --test jobs test_d04
cargo test --locked -p zipthink-cli --test compare test_d04_3
```

All tests use local scripts and mocks. Not verified against a live provider: its usage fields for cache reads, whether its model names tell snapshots apart, and whether a given model accepts a given `--effort`.
