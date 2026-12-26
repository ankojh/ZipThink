# Failure handling, privacy and restore

What holds when the process is killed, a disk fills, a key is missing or a
backup is restored. `test_j04_1` to `test_j04_3` check it with mock providers;
`tests/resilience/matrix.json` lists the kill points. To restore, follow the
[runbook](../runbooks/restore.md).

- A call not yet marked for dispatch releases its hold on restart. A sent call
  without a receipt stays unresolved, keeps its hold and is never sent again. A
  stream that had started gets no second answer.
- `storage: none` writes nothing and refuses priced calls. Metadata keeps no
  bodies or keys. A missing or changed content key stops `serve`; nothing is
  captured in the clear.
- When writes fail, calls are refused and not sent. With room again the same
  store works.
- Revoked members lose the next page of a paged read. A purge cut short by a
  kill finishes after restart, and the content stays unreadable meanwhile.
- A restore keeps deleted content and revoked credentials unavailable, and
  starts in bypass.

## Example

```text
zipthink backup --to backup.db
{"unresolved_attempts":1,"unresolved":…,"held":…,"paid":…,"frozen":false}
```

## Failure response

| Failure | Result |
| --- | --- |
| `serve` running during `backup` | refused; stop it first |
| List missing, foreign or damaged; schema unknown | `restore` fails and leaves nothing |
| Backup with members but no access list ID (made before this release) | refused |
| Calls after the backup | absent from the restored ledger; reconcile with the provider |
| No active admin after restore | `ZIPTHINK_ADMIN_SUBJECT` is granted admin, audited as `recover_admin` |
