# Restore from a backup

Use this when the database is lost or damaged. Restore brings back the data as
of the backup, but not what was deleted or revoked since: that comes from two
lists in the data directory, `content.revoked` and `access.revoked`.

Keep the newest copy of both lists apart from the database and its backups. A
lost, foreign or damaged list stops the restore. An **older** copy of a list
cannot be detected.

In the commands below the data directory is `data` beside the configuration
file, here in `$OLD_HOME`.

## Back up

1. **Stop admission.** Close proxy ingress, then stop `zipthink serve` (SIGTERM
   lets calls in flight finish). `backup` refuses while it runs.
2. **Back up.** `zipthink backup --to /safe/backup.db --config $OLD_HOME/config.yaml`.
   It prints the unresolved attempts and the `unresolved`, `held` and `paid`
   amounts in nanodollars. Keep that line. The file holds ciphertext and member
   names: protect it.
3. Start `serve` again. **Every call made from here on is missing from that
   backup.**

## Restore

1. **Stop admission** as above, and keep the damaged data directory untouched.
2. **Check the administrator.** If an administrator was demoted or removed
   after the backup and no active one is left in the restored store, the subject
   in `ZIPTHINK_ADMIN_SUBJECT` gets a new one-year admin grant at the next
   start, without content access, even if that same person was the one demoted
   or removed. Before starting, set it to the person who should hold admin now.
   Afterwards, a `recover_admin` row in `workspace_audit` shows it happened.
3. **Restore into an empty place.** `--into` is the new data directory and must
   not exist. Point the lists at your newest copies.

   ```sh
   zipthink restore --from /safe/backup.db --into $NEW_HOME/data \
     --content-revocations /safe/content.revoked \
     --access-revocations /safe/access.revoked \
     --config $OLD_HOME/config.yaml
   ```

   It checks the database, applies both lists, marks sent calls of unfinished
   jobs unresolved, cancels the rest of those jobs, turns bypass on and prints
   the schema, ledger figures and duration. Nothing is sent to a provider.
4. **Verify.** `ledger` must equal the line kept at backup time.
5. **Start in bypass.** Copy `config.yaml` to `$NEW_HOME`, and `serve` it with
   the same environment on a loopback port that the proxy does not use yet.
   Bypass sends requests unchanged: **calls still reach the provider and still
   cost money.**
6. **Test access.** An old token must get 401, deleted content 404, kept content
   must read, and a new token must work. Check that bypass is on
   (`zipthink bypass status`, or `GET /zipthink/v1/bypass` when signed in) and
   that the active workload policy is the one you expect: a change made after
   the backup is gone.
7. **Reconcile spend.** Calls made after the backup are not in the restored
   ledger, so spend is understated and the cap is too generous. Lower the cap or
   reconcile with the provider's bill. A client that retries such a call will
   have it sent again.
8. **Redo what the backup lacks:** tokens, members and content grants made after
   it. Deletions and revocations are already applied.
9. **Switch traffic**, then `zipthink bypass off` (or `PUT /zipthink/v1/bypass`).

## Abort

Stop, and do not switch traffic, if:

- `restore` fails. It leaves nothing at `--into`: the backup exists already, is
  damaged or has an unknown schema, or a list is missing, older than the
  database's own record, or from another database;
- `ledger` differs from the backup's line;
- `serve` refuses to start, for instance on a changed content key;
- any access test in step 6 fails.

## Roll back

Close ingress to the restored store, stop it, and reopen the previous data
directory with the previous configuration. After traffic has been switched,
calls recorded only in the restored store are then missing from the old one:
reconcile them as in step 7.

The safe rollback target is this build on the previous data directory. An
earlier build (schema 19, commit `7c89d61`) refuses a database that this one has
opened, because migration 20 records which `access.revoked` belongs to it. To go
back that far, open a copy of the data made before the upgrade with that build.
It does not read `access.revoked`: revoke again there what was revoked since.

## Tested

zipthink 0.1.0, schema 19, Rust 1.100.1, Linux 7.0.0-1017-azure, ext4, 16 vCPU
AMD EPYC 9V45. A drill on 2026-12-26 with the built binaries, local mode and a
local mock provider, one paid call and one that lost the provider:

| Step | Result |
| --- | --- |
| Backup | 1 unresolved attempt, `unresolved` 3332000, `paid` 30000, `held` 0 |
| `restore` | same figures, bypass on, 54 ms |
| `restore` to serving | 167 ms |
| Call in bypass, then `bypass off` and a call | both 200 |

This drill ran before migration 20 was added. A second one, with the same
machine and an empty store, checked the rollback target:

| Step | Result |
| --- | --- |
| This build on data of the schema 19 build | upgrades it and serves |
| Schema 19 build on that data afterwards | refuses: "the database schema could not be upgraded" |
| Schema 19 build on a copy made before | serves |

`test_j04_3` covers the remote-mode access tests (58 ms restore). These are
databases of a few calls: time a restore of your own largest backup before
relying on a figure.
