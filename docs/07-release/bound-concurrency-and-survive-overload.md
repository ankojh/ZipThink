# Bound concurrency and survive overload

Every provider send, live or comparison, takes its permits from one scheduler
per process (`crates/runtime/src/queue.rs`). A call gets a global, project and
provider permit together or none, and gives them back on every exit and while it
waits to retry. Live calls go before jobs, projects take turns, and jobs leave
the last `live_reserve` permits of each limit to live calls.

| `Limits` | Default | When reached |
| --- | --- | --- |
| `global`, `project`, `provider` | 64 | the call queues |
| `live_reserve` | 4 | jobs queue |
| `queued_live`, `queued_jobs` | 64, 8 | `capacity`, nothing sent |
| `live_wait` | 30 s | `deadline`, nothing sent |
| `grace` | 10 s | shutdown cancels what is still running |
| `chunk_bytes`, `buffered_bytes` | 64 KiB, 16 MiB | streaming readers wait |

Paid work is refused (`store_unavailable`) while the SQLite writer queue is half
full or more than 64 MiB of WAL awaits a checkpoint. Settlement stays open.
`SqliteStore::stats()` and `Scheduler::snapshot()` give the current and peak
figures.

Shutdown refuses new and queued calls, waits `grace`, then cancels. A call that
may have been sent keeps its hold for reconciliation and is not sent again.

## Limits of this work

- `global`, `project` and `provider` can be lowered with the `limits` setting
  ([throttling](../runbooks/throttling.md)); the others are code defaults.
- A steady stream of live calls can keep jobs waiting until their deadline.
- Only mocks were used. No real provider's rate limits or streaming were tried.

## Tests

    cargo test --locked -p zipthink-server --test load -- --nocapture test_j02_1
    cargo test --locked -p zipthink-server --test load -- --nocapture test_j02_2
    cargo test --locked -p zipthink-server --test load -- --nocapture test_j02_3

`test_j02_3` runs the fixed load in `tests/load/profile.json` and prints its
settings, machine, p50, p95, peak memory and peaks beside limits.
