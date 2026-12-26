# Replay a local run

Reference consumer 0.1.0 reads ZipThink export 1.0. No Pip version was tested.
No Pip interface was supplied, so there is no verified mapping.

## Export and replay

Add this top-level entry to the installation YAML for the project that owns
the trace. Choose a fresh name each time you enable export.

```yaml
export: {grant: research-1}
```

Run these commands from the workspace with a recorded trace ID.

```sh
umask 077
zipthink export trc_1 --config config.yaml > run.jsonl
cargo run -p pip-consumer -- run.jsonl
```

The CLI reads the project's history and ledger in one read-only snapshot,
including beside a running gateway. Metadata storage suffices with capture
disabled. The consumer prints a reference-only notice and a JSON report keyed
by opaque run ID. For a complete delivered run, expect `terminal: true`,
`missing_end: false` and empty `missing_ranges` and `conflicts`. Transport
completion says nothing about task success.

Use the last `end.cursor` from an intact export as `$CURSOR`. Append the
result to the original stream to include newer events and refresh charges.

```sh
zipthink export trc_1 --after "$CURSOR" --config config.yaml >> run.jsonl
```

The cursor identifies a position within one project, run and grant. It conveys
no authority. Removing the grant denies the next command with exit 2 and
`export_not_granted` on stderr. Reusing a grant name restores its old cursors.
After rotation, a malformed cursor or a cursor from another scope gives
`invalid_cursor`. Start a new file without `--after`. With storage disabled the
command reports `no_storage`. No history can be recovered for that period.

## Line contract

Each UTF-8 line matches [events.schema.json](../../contracts/v1/events.schema.json).
Readers accept 1.x, ignore additional optional fields and reject another major.

- `event` carries one stored sequence from 1, UTC milliseconds, stage, kind,
  status and optional delivery, reason and token measurements. Unknown reason
  strings become `other`. Usage distinguishes absent, unknown, estimated and
  measured. A dispatch links to admission. Later events of the attempt link
  to its dispatch. Unknown parents are omitted. Storage failure is nonterminal.
- `charge` snapshots one attempt. Numbers follow first appearance in the
  event stream, with ledger-only attempts last. The latest line per run and attempt
  replaces previous amounts, even after delivery. Known and estimated amounts
  are integer nanodollars. Pending and unresolved counts stay separate. Null
  means unknown. With no ledger record there is no inferred price.
- `gap` marks the first lost live sequence. The reader sorts by run and
  sequence, keeps the first copy, reports conflicting duplicates and lists
  missing inclusive ranges. For 1, 2, 2, 4 it reports `[[3,3]]`. Replay the
  missing prefix or the entire run to fill holes.
- `end` provides the last sequence, terminal flag and cursor. Missing end
  markers or missing tail events indicate incomplete files.

## Embedded use and limits

Construct `zipthink_pip::Bridge::new(&config)`, wrap it in an `Arc`, subscribe
before running, and pass a clone to `ClientBuilder::events`. The gateway needs
no bridge. Each of up to 16 subscribers has a queue of 1–4096 events.
A full queue drains, emits one overflow gap and disconnects only that reader.
Retained run and attempt entries also have a combined limit of 4096 per
subscription. At that limit the next new entry causes an overflow gap.
Save `subscription.cursor(&run)` after delivery. Reconnect and use
`bridge.replay(store, &run, cursor.as_deref())` to read stored events after
that position. The history CLI adds ledger snapshots. A late subscription or out-of-order event causes a
`sequence` gap and disconnect. Replay from the last contiguous cursor, or
from the beginning if none was issued.

Call `bridge.revoke()` when withdrawing the embedded grant. This disables
subscriptions and replay and prevents delivery of queued events. Create a
new bridge with fresh settings to enable it again.

Export adds no provider calls, network destination, route or database writes.
The run digest is stable within the project. The stream omits internal IDs,
credentials, payloads and paths. Today's events contain no source references.
Redirected files remain under your control, outside gateway retention and
local-only enforcement. Revocation cannot recall copies.
