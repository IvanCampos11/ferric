# Staging: try an upgrade before it reaches the main server

A staging instance is a second Ferric with its own data folder, port, bucket
and credentials, started from a copy of the main server's database. Upgrade
it first, check it, and only then upgrade the main server.

## Rules

- **Its own bucket and key.** Create a bucket (or at least a prefix) and an
  application key that can reach only that bucket. Never put the production
  key on the staging machine: backup pruning, cleanup and "delete files"
  would act on real data.
- **No pointer to production stores.** Stores added on the admin page, and
  the choices that name them, are saved in the database, so a copied database
  brings them along. `contrib/staging-seed.sh` removes them; the
  `[[storage]]` entries of the staging `ferric.toml` are the only stores
  staging has.
- **Games read-only.** The compose file mounts the library with `:ro`.
- **No webhook.** Leave `[notifications]` and `FERRIC_WEBHOOK_URL` out so
  staging doesn't post to the real channel.
- **Not public.** The compose file binds to `127.0.0.1`. Reach it through an
  SSH tunnel, or put a reverse proxy with authentication in front.

## Set it up

1. Create the staging bucket and key (for example in Backblaze B2: a new
   bucket, and an application key limited to it).
2. Copy and edit the files:

   ```sh
   cp docker-compose.staging.example.yml docker-compose.staging.yml
   cp ferric.staging.example.toml ferric.staging.toml
   cp staging.env.example staging.env
   ```

   In `ferric.staging.toml`, keep the store ids and the `[[library]]` ids and
   paths the same as in production (the database refers to them by id) and
   point every store at the staging bucket. Put the staging key in
   `staging.env`. All three files are ignored by git.
3. Create the data volume without starting anything, then seed it from the
   newest backup of the main server (a file from `backups/` in its backup
   store, or `ferric backup <folder>` output):

   ```sh
   docker compose -f docker-compose.staging.yml --env-file staging.env create
   contrib/staging-seed.sh ferric-YYYYMMDD-HHMMSS.db \
     "$(docker volume inspect -f '{{ .Mountpoint }}' ferric-staging_ferric-staging-data)"
   ```

   The script copies the backup, deletes the stores and storage choices from
   the copy, and checks that none are left. Give the volume's files to the
   container user afterwards: `chown 10001 <folder>/ferric.db`.
4. Start it and check where it points:

   ```sh
   docker compose -f docker-compose.staging.yml --env-file staging.env up -d
   docker compose -f docker-compose.staging.yml logs | grep 'storage ready'
   ```

   Every "storage ready" line must name the staging bucket. If one shows a
   production bucket, stop (`down`) and fix the config before anything else.

The copied database knows the main server's games, versions and saves, but
the staging bucket starts empty, so downloads and cloud saves of existing
data will report missing files. That is expected. For a test that also
downloads real data, copy a few objects (with `rclone`, using a read-only
production key on the *source* side only) into the staging bucket, or upload
a small test game and a cloud save through staging itself.

## Test an upgrade

Run the same version as production first, then move to the candidate. That
tests the migration path your real database will take.

1. Start staging on the version the main server runs
   (`FERRIC_STAGING_IMAGE=...:<current tag>`). Open it, sign in with a real
   account from the copied database, and look around.
2. Switch `FERRIC_STAGING_IMAGE` to the candidate (the release candidate
   tag, or `:edge`) and `up -d` again.
3. Read the start-up log. Ferric copies the database to
   `backups/pre-upgrade-<from>-<to>-<time>.db` before migrating (see
   docs/UPGRADING.md); the migration must finish without errors.
4. Check, writing down anything odd:
   - `/health` answers and the admin overview loads;
   - the games list and a game's versions look like production;
   - pair a desktop client (staging has its own pairing; a client can be
     paired to both servers one after the other), install a small game,
     start it and exit; a cloud save uploads and downloads;
   - Admin → Storage → **Check now** finishes (reports about objects that are
     only in production's bucket are expected, see above);
   - Admin → Storage → **Back up now**, then `ferric restore-drill` inside
     the container passes;
   - anything the release notes call out for this version (new settings,
     capabilities, admin pages).
5. Rehearse the way back once per release: follow "Rolling back" in
   docs/UPGRADING.md on staging.
6. When it is good, upgrade the main server to the **same tag** staging ran,
   not "latest". Note the date, the tag and the result (a line in the
   release's PR or issue is enough).

## Refresh or remove it

To start over from newer data: `docker compose ... down -v` (this deletes the
staging volume only), empty the staging bucket's `staging/` prefix if you
want a clean slate, and seed again from step 3.
