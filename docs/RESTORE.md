# Restoring a Ferric server

How to rebuild a Ferric server after losing the machine or its disk, from the
scheduled database backups. Run through it once as a drill before you need it.

## What you need

| Piece | Where it lives | Without it |
| --- | --- | --- |
| A database backup | The `[backup]` store, key `backups/ferric-YYYYMMDD-HHMMSS.db` (newest 7 kept) | Nothing to restore. |
| `secret.key` | `<data_dir>/secret.key` on the old server. **Not in scheduled backups** on purpose. Keep a copy in a password manager. | Ferric starts, but S3 stores added on the admin page show as broken until you re-enter their secret keys (Admin → Storage). No data is lost. |
| Game files, cloud saves, artwork | The stores they were written to (a bucket, or a local folder you back up yourself) | Versions/saves in a lost *local* store are gone; an integrity check lists them. |
| `ferric.toml` and your compose file | Your deployment repo / notes | Recreate from `ferric.example.toml` and `docker-compose.example.yml`. |

## Steps

1. **Get the newest backup** from the backup bucket (B2 web UI → Browse files →
   `backups/`, or `b2 file download b2://<bucket>/backups/<file> ferric.db`,
   or `aws s3 cp` with the bucket's endpoint). Pick the newest file unless you
   are deliberately going back in time.
2. **Lay out the data directory:**
   ```sh
   mkdir -p data
   cp ferric-YYYYMMDD-HHMMSS.db data/ferric.db
   cp /path/to/saved/secret.key data/secret.key      # if you have it
   chmod 600 data/secret.key
   sudo chown -R 10001:10001 data                    # the container's user
   ```
   Don't copy `ferric.db-wal` / `ferric.db-shm` from anywhere: a backup is a
   single consistent file (`VACUUM INTO`).
3. **Start the same Ferric version** that made the backup, or a newer one
   (migrations only move forward). Use the same `ferric.toml`, in particular
   the same `[[library]]` ids and paths.
4. **Check storage:** `docker exec <container> ferric storage check`, or
   Admin → Storage. Every store should read and write. If an S3 store shows
   as broken, re-enter its secret key there (you didn't have `secret.key`).
5. **Verify** before telling people it's back:
   - the library lists every game and version;
   - install (or verify) one game in Ferric Desktop: every chunk is checked
     against its hash, so a successful install proves the data is intact;
   - a player's cloud saves show on their game page;
   - Admin → Storage → **Check now** finishes with no problems.
6. **Point the domain** at the new server and confirm `https://<host>/health`.

If the backup is less than 30 days old, every cloud save it lists still has
its file: files of deleted snapshots are kept for 30 days. Files of
saves uploaded after the backup are left in the store untouched (no record
points at them any more, and Ferric never deletes files it doesn't know).

Clients keep their pairing (tokens live in the database), installed games and
local saves. Anything that happened after the backup was taken (new uploads,
newer cloud saves, playtime) is missing. Desktop clients still have their
local saves; the next cloud-save sync uploads them again, or asks which copy
to keep if they differ from the restored cloud copy.

## Full export instead of a database backup

`ferric backup /path/to/folder` exports the database, `secret.key`, every
cloud save and all artwork, checking each file's hash, laid out like a data
directory. Restore it by using that folder as `data_dir`. Useful before
moving servers, or if saves/artwork live on a local disk.

## Drill log

| Date | Backup used | Result | Notes |
| --- | --- | --- | --- |
| | | | |
