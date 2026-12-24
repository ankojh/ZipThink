# Isolate read-only replay and simulate tools

`zipthink_eval::ReplayContext` is one trial of one frozen case. Make a new one for every case, arm and repeat.

## Behavior

- `ReplayContext::new(case, mode, events)` admits the case before anything is loaded, reserved or sent. It refuses URL paths, hosted tools, callbacks and remote sources. A URL in prose or a log is inert. Admission reads structured values only and never opens an attachment.
- `Offline(scenario)` answers from the in-process mock. It takes no connection or credential and reads no provider variable. `PaidReadOnly { connection }` also requires the case to allow that connection. It holds no provider, so its runner calls `replay::admit_request` on each body before reserving for it.
- `replay_step(turn, call_id, name, arguments)` returns the next recorded result, with its failure flag, under the current call's ID. Arguments match by identical bytes, or as the same JSON with numbers spelled the same. Nothing runs and nothing is written.
- `finish` fails on an unused recorded step or scripted response, and returns a report without content. The clock is frozen, IDs restart, and the private output directory goes when the trial is finished or dropped. A killed process leaves it behind.

## Example

The recordings in [`fixtures/replay/`](../../fixtures/replay/) hold a failed check, then a file write:

```rust
let suite = Suite::load(Path::new("fixtures/replay/suite"))?;
let case = suite.case("replay-tools").ok_or("no case")?;
let mut trial = ReplayContext::new(case, ReplayMode::Offline(scenario), events)?;
let response = trial.send(request).await?;
let result = trial.replay_step(1, &call_id, "run_check", r#"{"name":"lint"}"#)?;
assert!(result.is_error);
```

```sh
cargo test --locked -p zipthink-eval test_d02
```

## Failure response

An unknown, changed, repeated or out-of-order call returns `replay_diverged` with the case ID, the first unmatched index, the recorded tool name and digests. The trial stays diverged: discard it and fix the recording or the candidate. `replay denied` names the reason and the position in the case; correct the case and freeze it as a new revision.
