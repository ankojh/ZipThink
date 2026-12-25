# Control content capture and deletion

The policy picks the mode (`resolve`). `storage: none` keeps runs in memory and
writes no files (1000 runs per project, then the oldest finished one is dropped).
The default stores metadata only: IDs, labels, endpoint, times, states, token
counts, prices and digests. `capture_content: true` also keeps bodies, never
headers. `serve` uses it; see [forwarding](forward-claude-messages-and-provider-errors.md).

Capture keeps listed message fields and tool input, removes recognized
credentials, then encrypts (XChaCha20-Poly1305). Pattern matching cannot find
every secret. The key is 64 hex characters, held outside the data directory and
named by a reference. Content lasts 24 hours by default, at most 30 days.
Reading needs `ReadContent` and a grant. The run's owner gets one, and for live
traffic so does this installation's signed-in browser, until the content expires;
see [the trace view](../05-control/inspect-four-stages-and-recover-the-reason-for-each-edit.md).

## Example

```text
DELETE /zipthink/v1/traces/{id}/content   (browser session and CSRF token)
200 {"access":"denied","cleanup_pending":2,"backups":"not_purged"}
```

B04 mounts this route (`content_routes`) and runs `run_cleanup`, which also
expires content. Reads stop as soon as the delete returns; cleanup
removes the ciphertext and derived objects in batches, also after a restart. A
kind with no registered purger stays pending.

## Backups and what remains

- Backups keep the ciphertext. ZipThink does not track or expire them: delete
  them yourself, or destroy the key, which loses all content.
- Deletions are also listed in `content.revoked`, which `backup()` does not
  copy. To restore, copy the database and the **current** list. Without its list
  a database is refused, but an older copy of the list cannot be detected.
- Expiry relies on the system clock; setting it back revives unpurged content.
- `secure_delete` overwrites freed pages and cleanup truncates the WAL when no
  reader blocks it. Filesystem snapshots and SSD blocks may keep old bytes.

## Failure response

| Failure | Result |
| --- | --- |
| Key missing, malformed or different | `ContentError::Key`; nothing is captured |
| Body is not a JSON object, or over 8 MiB | `NotRedactable`, `TooLarge`; not stored |
| Missing, foreign, expired or deleted content | `ContentRead::Unavailable` |
| Unknown or foreign trace in `DELETE` | 404 |
| Revocation list lost or from another database | `ContentError::Revocations`; store does not open |
