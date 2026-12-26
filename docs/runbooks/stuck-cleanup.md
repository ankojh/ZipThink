# Deletion is not finishing

**Alert** `stuck_cleanup`: deleted content has been waiting to be purged for a
whole 15 minutes. Reads of it are already refused.

1. **See.** "Deletion backlog" on the Operations screen. Check free disk space,
   and that no other program holds the database open.
2. **Control.** Fix the cause, then restart `zipthink serve`: cleanup runs at
   start and every minute. Leave the database and `content.revoked` as they are.
3. **Expected.** The backlog falls, at most 1,000 items a minute.
4. **Recovered.** The backlog is 0. After a restart the alert starts as `ok`, so
   watch the backlog, not the alert.
5. **Roll back.** Nothing to undo: deletion is not reversible. Backups still
   hold the ciphertext.
