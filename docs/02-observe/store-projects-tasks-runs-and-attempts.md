# Store projects, tasks, runs and attempts

`zipthink-store` keeps metadata only: IDs, labels, times, token counts and
SHA-256 digests. `SqliteStore` and `MemoryStore` implement the same
`RunStore`. Every call is scoped to one project. `serve` does not use it yet.

A session groups turns, a task can span several runs, and each dispatch is one
attempt: `reserved`, `dispatch_intent`, then `completed` or `unresolved`.

## Example

```rust
let store = SqliteStore::open(directory, clock).await?;
match store.admit(Admission::new(&request, endpoint, key, fingerprint)).await? {
    Admitted::Existing(run) => { store.run(project, run).await?; } // report it; never resend
    Admitted::New(run) => {
        store.create_attempt(project.clone(), run, attempt.clone()).await?;
        store.transition_attempt(project, attempt, AttemptState::DispatchIntent).await?;
        // Only now send.
    }
}
```

The fingerprint and idempotency key are hashed before they reach the store. The
hashes are unkeyed: whoever can read the database and guess an input can confirm
the guess. Session and task IDs are stored as given.

## Disk and recovery

The directory (0700) holds the database, WAL, SHM and lock files (0600) and must
be on a local disk. Commits are synced (`synchronous=FULL`). One process owns
it. Opening upgrades the schema and turns every `dispatch_intent` attempt into
`unresolved`. Nothing is resent. There is no down migration.

`backup(path)` writes a consistent copy. To restore, stop the store and copy it
to `zipthink.db` in an empty 0700 directory. If content was ever opened,
also copy the current `content.revoked`
([content guide](control-content-capture-and-deletion.md)).

## Failure response

| Failure | Result |
| --- | --- |
| Key reused with another fingerprint; used ID; illegal attempt move | `Conflict` |
| Unknown ID, or one from another project | `NotFound` |
| Queue full (64), writer stopped, disk error, no answer in 15 s | `Unavailable` |
| Second opener | `OpenError::Locked` |
| Symlink, foreign owner, directory open to others | `OpenError::Insecure` |
| Changed or newer migration; SQLite before 3.51.3 | `OpenError::Migration`, `UnsupportedSqlite` |

After `Unavailable` from a write, or a dropped future, the write may still
commit. Do not send; repeat `admit` with the same key to learn the outcome.
