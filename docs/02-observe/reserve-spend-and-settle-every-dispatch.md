# Spending limits and settlement

`zipthink_accounting::Ledger` (SQLite, `migrations/0002_ledger.sql`) is what stops overspending. Open one per store and clone it.

- **Limits.** US dollars per project, job or run: `set_limit(project, scope, Limit::{Cap, Unlimited})`. A project or named job without a limit permits no paid spend. `reserve` takes the run's limit, normally `policy.max_spend`; later attempts can only tighten it.
- **Order.** `reserve` (creates the attempt and holds the bound on every scope, all or none), `mark_dispatch`, send once, `settle`. A call bounded at zero is always admitted.
- **Release.** Only if never marked, or with the `NotSent` error from that attempt's `send_once`. Otherwise the whole hold stays, across restarts, until trusted evidence arrives.
- **Evidence.** A `Receipt` (provider-confirmed) or a `UsageV1` whose total is `Measured`. `Estimated` and `Unknown` keep the hold. Source IDs are unique per project: a repeat changes nothing, the same ID with another amount is a recorded conflict. A receipt with a new ID states the attempt's whole cost again and adjusts by the difference; newer usage never does.
- **Totals.** `balance` gives paid, held (in progress) and unresolved separately; `charge` gives one attempt. `verify` replays the append-only journal. `open` runs it and releases holds that were never marked.

## Example

Cap 10, hold 7: 3 available, and a second call for 7 is denied. A receipt for 4 leaves paid 4, held 0, available 6.

## Failures

Nothing is sent after `LedgerError`. `Denied` carries a `Denial` (`into_run_error` gives `budget_exceeded`): no safe bound, no limit, over cap, another currency, or a frozen scope. A charge above its bound, or for an attempt recorded as unsent, is kept in full and freezes its scopes, the project included. A journal mismatch freezes all paid sends; so does a settlement that could not be written, until the same evidence is applied or the process restarts (the hold remains). After review, `unfreeze(project)`.

With `privacy.storage: none` there is no ledger: `Limit::without_ledger(bound)` refuses paid work under a cap.

## Not covered

`serve` sets the project limit from `spending.project_limit_usd` at each start. No HTTP route or command changes limits or reads conflicts. Call `verify` periodically to find damage while running.
