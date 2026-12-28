# Upgrading and rolling back

## Before an upgrade migrates anything, Ferric backs up the database

On startup (`ferric serve` and every other command that opens the
database) Ferric compares its own version with the version that last opened
the database. If they differ, or this version brings database migrations the
database hasn't had yet, it first writes a copy to

```
<data_dir>/backups/pre-upgrade-<from>-<to>-<timestamp>.db
```

and only then migrates. `<from>` is `unknown` for databases last opened by a
version from before this check existed (0.1.x). The newest 5 pre-upgrade
backups are kept; older ones are removed.

If the backup can't be written (e.g. the disk is full), **nothing is
migrated** and Ferric exits with an error. Fix the cause and start again. If
you have taken your own backup and want to go ahead anyway, start once with
`FERRIC_SKIP_UPGRADE_BACKUP=1`.

These copies live next to the database, so they protect against a bad
upgrade, not a dead disk. Keep the scheduled `[backup]` store on other
hardware for that.

## Upgrading (Docker)

1. Note the image tag you're on now (in `docker-compose.yml` or `.env`).
2. Change it to the new version and run `docker compose up -d`.
3. Check the log for `database backed up before upgrade` and that the
   server is serving.

Pin exact versions (`0.2.1`, not `latest`) so a rollback is a one-line
change.

## Rolling back

Migrations only add things, but an older Ferric refuses to start on a
database that has migrations it doesn't know about. So a rollback is: old
image **plus** the database from before the upgrade.

1. Stop Ferric: `docker compose stop ferric`.
2. Move the upgraded database aside (don't delete it):
   ```
   mv data/ferric.db data/ferric.db.after-upgrade
   rm -f data/ferric.db-wal data/ferric.db-shm
   ```
3. Put the pre-upgrade backup back:
   ```
   cp data/backups/pre-upgrade-<from>-<to>-<timestamp>.db data/ferric.db
   ```
4. Set the image tag back to `<from>` and `docker compose up -d`.

Anything that happened between the upgrade and the rollback (new accounts,
cloud save uploads, playtime) is only in `ferric.db.after-upgrade`. Cloud
save and artwork *files* stay in their stores either way; a rolled-back
database just doesn't know about the newest ones.

To try an upgrade on a copy of your data first, see the staging guide
(docs/STAGING.md).

For restoring from the scheduled backups or a full `ferric backup <folder>`
export, see the restore runbook (docs/RESTORE.md).
