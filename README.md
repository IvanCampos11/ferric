# Ferric

A self-hosted game distribution server written in Rust. Point it at the
folders where you keep your DRM-free games. Ferric turns them into a private,
Steam-style library for your friends and family. A desktop client signs in
with a pairing code and downloads games in verified, resumable chunks.

> **Status: early development.** The server, web UI and client API work and
> are tested. The desktop client is
> [Ferric Desktop](https://github.com/IvanCampos11/ferric-desktop). To write
> your own, see [docs/client-api.md](docs/client-api.md).

## Features

- **Library from plain folders.** `<library>/<Game>/<Version>/…`. Ferric only
  reads them. Drop a `ferric.version.toml` in a version folder and scheduled
  scans import it automatically; otherwise import from the web UI.
- **Automatic metadata.** Descriptions, developers, genres, cover art,
  banners and **save-game locations** come from PCGamingWiki and the Steam
  store; console games use Wikipedia and libretro's box art, and Wikipedia
  fills gaps for PC games too. All free, no API keys. You can also upload your
  own artwork.
- **Updates.** Versions have a `stable` or `beta` channel and one *current*
  version per platform and channel. Clients ask for a delta and download only
  the chunks that changed.
- **Chunked manifests.** Every version is indexed into 64 MiB chunks with a
  SHA-256 per chunk, so clients can download in parallel, resume, and repair.
  Files under 1 MiB are bundled into packs of up to 16 MiB, so a game with
  60,000 small files takes a few hundred requests, not 60,000.
- **Device pairing.** Clients never handle passwords. The user approves a
  short code (`K7QF-M2XA`) in their browser, and the client can be revoked
  any time.
- **Invite-only accounts.** Admins hand out single-use invite links.
- **Playtime tracking** reported by clients, with totals and last played for
  players, and per-game and per-player stats for admins.
- **Favourites and collections.** Each player's own lists, which desktop
  clients can sync across devices.
- **Cloud saves.** Clients back up save games after playing and sync them
  between devices. On a conflict the player picks the local or the cloud
  copy, like Steam. Older snapshots are kept as backups that players (and
  admins, for any player) can download or restore on the web. Save locations come
  from PCGamingWiki, or admins type them in.
- **Local disk or S3, or both.** Cloud saves, artwork and backups can live in
  the data folder, another disk, or any S3-compatible bucket (AWS, Backblaze
  B2, Cloudflare R2, Wasabi, MinIO, Garage, …), chosen per kind of data.
- **Automatic backups.** The database is backed up every day to the store of
  your choice; `ferric backup <folder>` exports everything.
- **Integrity checks.** Game files, cloud saves and artwork are re-hashed
  weekly (throttled). Anything damaged is hidden from players and listed
  for admins.
- **One binary + SQLite.** No external database or services.

## Quick start

```sh
cp ferric.example.toml ferric.toml   # add a [[library]] pointing at your games
cargo run --release
```

On first start, Ferric logs a one-time link to create the admin account:

```
WARN ferric: no users exist yet. Create the admin account here (valid 24h): http://localhost:8080/register?token=…
```

Alternatively, create the admin account from the CLI with
`ferric user create alice --admin`.

**Then add a bucket (recommended).** Out of the box everything (database,
cloud saves, artwork, backups) sits in the data folder, so one dead disk
takes all of it. Under **Admin → Storage**, *Add S3 storage* (Backblaze B2,
Cloudflare R2, Wasabi, AWS, MinIO, Garage, …) and choose it for cloud saves,
artwork and backups. The overview reminds you while backups still stay on
the server. Keeping everything in folders is fine too, e.g. on a NAS
(Unraid, TrueNAS) that backs them up itself; see
[Storage and backups](#storage-and-backups).

### Docker

```sh
cp ferric.example.toml ferric.toml
cp docker-compose.example.yml docker-compose.yml   # set your games path
docker compose up -d
docker compose logs ferric                         # grab the setup link
```

### Bare metal

See [contrib/ferric.service](contrib/ferric.service) for a hardened systemd unit.
Put Ferric behind a TLS reverse proxy (Caddy, nginx, Traefik), set
`public_url = "https://…"`, and set `ip_header` to the header your proxy sets.

## Library layout

```
/srv/games/                    <- [[library]] path
├── Celeste/                   <- game folder (import as a game)
│   ├── 1.4.0.0-linux/         <- version folder (import as a version)
│   │   ├── Celeste
│   │   └── Content/…
│   └── 1.4.0.0-windows/
└── Hollow Knight/
    └── 1.5.78/
```

### Uploading from the desktop client

Admins can upload a game version from their own computer with the desktop
client. It sends the version's manifest first, then only the chunks and
packs the server doesn't already have (from any game), each checked against
its SHA-256: re-uploading a patched 50 GB game sends just what changed.
The version is downloadable the moment the upload finishes. Uploads go to
the library's `storage`, or for a library without one, to a hidden
`.ferric-store/` folder inside it (so that folder must be writable). The web
UI doesn't take uploads; the admin page lists uploads in progress (and can
cancel them), and unfinished uploads are deleted after 7 days without
activity.

### Game files in a bucket

Give a library a store and its game files live there:

```toml
[[library]]
id = "main"
path = "/srv/games"   # where new folders are imported from; can stay empty
storage = "b2"        # a [[storage]] id (see "Storage and backups")
```

* Folders imported into that library are indexed as usual, then copied into
  the store chunk by chunk (each chunk is stored once, however many versions
  share it, and checked against the index on the way). The admin page shows
  where each version's files are; once they're in the store, **Delete folder
  copy** frees the disk space.
* Uploads from the desktop client go straight into the store.
* Players download straight from the bucket through short-lived signed
  links, so game data doesn't pass through your server. If players can't
  reach the bucket's endpoint (e.g. a LAN-only MinIO), set
  `redirect_downloads = false` on that `[[storage]]` and Ferric streams it.
* Chunks no version needs any more are removed daily, after a day's grace.

Without `storage`, nothing changes: versions are served from their folders.
Adding `storage` to an existing library copies its versions over in the
background.

### Removing games

**Archive** hides a game from players and keeps everything. **Delete** (at the
bottom of a game's admin page) removes the game, its versions, artwork and
play history from Ferric, and can optionally delete its folder from disk.
Deleted folders that stay on disk, and deleted versions, are skipped by
automatic import until you import them by hand again.

### Game requests

Signed-in players can ask for a game under **Requests**: a title and an
optional note. They see their own requests and whether each is open, added or
declined; each player can have 10 open at a time. Admins answer or delete them
under **Admin → Requests**. Ferric sends no notification for new requests.

### Old versions

**Delete…** next to a version (on the game's admin page) shows what removing
it frees first: the storage only it uses (data shared with other versions
stays) and, for a version imported from a folder, the folder size, with an
option to delete the folder too.

To clean up automatically, set how many versions to keep per platform and
channel: server-wide under **Admin → Libraries → Old versions**, or per game
on its Versions tab (a game's setting wins; 0 keeps all). Older versions are
removed within the hour; current versions and versions being indexed always
stay. Both pages show what the setting would remove and how much it frees,
with a **Remove now** button. Folders of removed versions stay on disk and
aren't re-imported automatically. Storage they alone used is deleted by the
daily cleanup.

### Automatic import

Add a `ferric.version.toml` to a version folder and the next scan imports it.
Scans run every 15 minutes by default, or press **Scan now** on the admin page:

```toml
# /srv/games/Celeste/1.4.0.0-linux/ferric.version.toml
platform = "linux"            # windows | linux | macos
launch = "Celeste"            # relative to this folder
setup = "redist/setup.sh"     # optional, run once after install
channel = "stable"            # optional: stable (default) | beta
current = true                # optional (default true): clients update to it once indexed
```

Optionally, add a `ferric.game.toml` to the game folder to set the title or pin the
metadata lookup:

```toml
# /srv/games/Celeste/ferric.game.toml
title = "Celeste"
pcgamingwiki = "Celeste"      # exact PCGamingWiki page name
steam_app_id = 504230
```

Folders without these files show up on the admin page for a manual import,
where you choose the platform and launch command. The `ferric.version.toml`
is not included in what clients download. If the files on disk change later,
add a new version folder or press **Re-index**. While a version is
re-indexed, players keep downloading the files it had; the new index takes
over once it's ready. Pressing **Re-index** again mid-way restarts it, and
the newest one wins.

A folder still being copied in isn't imported half-done: a scan waits until
nothing in it has changed for `scan.settle_seconds` (2 minutes), and shows
it as "still being copied" meanwhile. If a file changes while it's being
indexed anyway, indexing fails with a clear message and is retried.

### ROMs and disc images

Console games kept as single files don't need a folder each. Put them
directly in the library, or in a sub-folder named after the console:

```
/srv/games/
├── Sky Pilot (USA).sfc          <- a SNES game (from the extension)
├── snes/
│   └── Moss Garden (Europe).smc
└── ps1/
    ├── Tide Runner (USA).cue    <- imported with its .bin tracks
    └── Tide Runner (USA).bin
```

Each file becomes a game with one version: the title is the file name
without `(region)` and `[tag]` groups, the launch command is the file, and
clients download only that file and its companions (the tracks a `.cue` or
`.gdi` lists, the discs an `.m3u` lists). Scans import them automatically,
once they've stopped changing, and queue the metadata lookup.

The console comes from the folder's name (`switch`, `gamecube`, `wii`,
`nes`, `snes`, `n64`, `gb`, `gbc`, `gba`, `nds`, `genesis`, `ps1`, `ps2`,
`psp`, and common variants like `Super Nintendo`, `psx` or `Mega Drive`),
or from the extension: `.nsp` `.xci` `.nsz` `.xcz` `.gcm` `.wbfs` `.wad`
`.nes` `.sfc` `.smc` `.z64` `.n64` `.v64` `.gb` `.gbc` `.gba` `.nds` `.md`
`.gen` `.smd` `.pbp` `.cso`. Extensions several consoles use (`.iso`,
`.cue`, `.chd`, `.gdi`, `.m3u`, `.rvz`, `.ciso`) are only imported from a
console folder; elsewhere they're listed under **Admin → Libraries** to
import with a console chosen by hand. The library folder's own name counts
too, so a library at `/srv/roms/gba` needs no sub-folder.

Deleting such a game with its files deletes only that file and its
companions.

### Metadata

When a game is imported, Ferric looks it up on PCGamingWiki and, if a Steam app
ID is known, on the Steam store. It only fills in empty fields, so your edits
survive. A title that is still just the folder name is replaced with the
official one.

Console games (Switch, GameCube, retro systems…) are looked up on Wikipedia,
searching with the console's name, and get box art and a screenshot from
[libretro-thumbnails](https://github.com/libretro-thumbnails), matched by the
ROM's file name (No-Intro / Redump names work best). PC games that
PCGamingWiki and Steam leave incomplete get the missing description, cover,
developers, genres or release date from Wikipedia. Wikipedia text is CC BY-SA;
the game page links to the article.

On a game's admin page you can set the PCGamingWiki page, Wikipedia page or Steam
app ID and re-fetch (this replaces existing data), upload your own cover or
banner, or edit any field. Set `[metadata] enabled = false` for a fully offline
server.

**SteamGridDB (optional).** With a free API key from
https://www.steamgriddb.com/profile/preferences/api, covers (600×900) and
banners come from SteamGridDB's community artwork first, for PC and console
games alike. Enter the key under **Admin → Artwork**: it is stored encrypted,
takes effect right away and can be replaced or removed there. Or set
`FERRIC_STEAMGRIDDB_API_KEY` in the server's environment (or
`steamgriddb_api_key` under `[metadata]`, which keeps the key in the file) and
restart; a key saved on the admin page wins over both. With a key, game titles
and Steam app IDs are sent to SteamGridDB too. Only static images not marked
NSFW, humor or epilepsy are used. Games that already have artwork keep it until
you press **Re-fetch**.

Save locations use PCGamingWiki's path variables (`{localappdata}`,
`{xdgdatahome}`, `{game}`, …). See [docs/client-api.md](docs/client-api.md#save-locations).
PCGamingWiki content is CC BY-NC-SA 3.0, and Steam artwork belongs to its
publishers. Both are fine for a private library but not for redistribution.

Symlinks inside libraries are ignored, so nothing can point Ferric at files
outside the library.

## Storage and backups

Ferric keeps game files, cloud saves, artwork and database backups in
*stores*: the built-in `local` store (the data folder), extra folders, or
S3-compatible buckets.

**Recommended: a bucket for cloud saves, artwork and backups.** Then the
server's disk only holds the database and game folders, and the database
backups are somewhere else. Local folders stay fully supported (a NAS with
its own backups, a second disk, a LAN MinIO); just make sure backups end up
on a different disk than the database.

**The easy way: the admin page.** Under **Admin → Storage**, *Add S3 storage*
takes the endpoint, bucket and access key (with examples for Backblaze B2,
Cloudflare R2 and Wasabi), writes a test file before saving anything, and
stores the secret encrypted. *Where things go* then picks the store for cloud
saves, artwork, backups and each library's games. Changes apply immediately,
no restart, and override `ferric.toml`.

Bucket secrets (and a SteamGridDB key saved on the admin page) are encrypted
with `data_dir/secret.key`. Scheduled database
backups leave that file out on purpose, so a leaked backup doesn't leak
credentials; keep a copy of it, or re-enter the secrets after a restore
(`ferric backup <folder>` exports include it).

To check that your backups can actually be restored, run
`ferric restore-drill`: it restores the newest database backup into a
temporary folder, runs the integrity check and reads a sample of saves and
game data back from the stores, without touching live data. See
[docs/RESTORE.md](docs/RESTORE.md).

**In `ferric.toml`** (local folders, or buckets if you prefer config files):

```toml
[[storage]]
id = "b2"
kind = "s3"
bucket = "my-ferric"
endpoint = "https://s3.us-west-004.backblazeb2.com"   # leave out for AWS
region = "us-west-004"
# Credentials: here, or (better) in FERRIC_STORAGE_B2_ACCESS_KEY_ID and
# FERRIC_STORAGE_B2_SECRET_ACCESS_KEY.

[[storage]]
id = "nas"
kind = "local"
path = "/mnt/nas/ferric"

[saves]
storage = "b2"
[artwork]
storage = "b2"
[backup]
storage = "b2"        # every 24 h by default, newest 7 kept
```

Then run `ferric storage check`: it writes, reads back and deletes a test
object in every store, and tells you exactly what's wrong if one fails.

**Changing stores is safe.** Records remember which store holds each file,
so after pointing `[saves]` or `[artwork]` somewhere else, old files are still
found where they are. Run `ferric storage migrate` (safe while the server
runs) to move them: every copy is checked against its SHA-256 before the
original is deleted, and anything that doesn't check out is left in place
and reported.

**Disk space and quotas.** Uploads, cloud saves and backups that would
leave a local disk with less than `server.min_free_mib` (1 GiB) free are
refused with `507 Insufficient Storage`, rather than filling the disk the
database lives on. Each player gets `saves.quota_mib` (2 GiB) of cloud
saves, shown on their account page.

**Deleted cloud saves are kept for 30 days.** Snapshots pruned past
`saves.keep`, deleted by a player, or removed with their game or player
are gone from Ferric at once, but their files stay in the store for 30
days before the hourly cleanup removes them, so restoring a database
backup from that window brings them back complete. Files that no record
knows about (e.g. saves made after the backup you restored, or another
server's files in a shared bucket) are never deleted automatically.

**Protect the bucket too.** A leaked key, a mistake or a bug can delete
objects. Turn on object versioning with a lifecycle rule that keeps old
versions for 30 days, so deleted or overwritten objects can be brought
back (on Backblaze B2 every bucket keeps versions; pick *Lifecycle settings
→ Keep prior versions for this number of days* so they don't pile up
forever), and use an application key limited to this bucket.

**If a bucket is down**, only what lives there is affected: clients get
`503 storage_unavailable` and retry later, and everything else keeps
working. Add a lifecycle rule to the bucket that removes incomplete
multipart uploads after a day.

**Backups.** Scheduled backups cover the database. Saves and artwork in a
bucket are already off the server; ones on a local disk need their own
backup, or `ferric backup /path/to/folder`, which exports the database,
every cloud save and all artwork (checking each file's hash on the way)
into a folder laid out like a data directory.

**Integrity checks.** Every week (`[integrity] interval_hours`), or with
**Check now** under Admin → Storage, Ferric re-reads everything it keeps,
at most 50 MiB/s:

- game versions served from folders are hashed against their index;
- game data, cloud saves and artwork in local stores are hashed (each is
  stored with its SHA-256);
- buckets are checked for missing objects from a listing. S3 providers
  checksum their own data, and downloading it all would cost egress, so
  only a random sample is downloaded and re-hashed each run (1% by default,
  at most 512 MiB; `[integrity] sample_percent` / `sample_max_mib`).

A damaged version is hidden from players until it is re-indexed (if the
files were changed on purpose), its files are restored, or the game is
uploaded again. A damaged cloud save is skipped, so the cloud version falls
back to the newest good snapshot. Everything found is listed under
**Needs attention** on the overview and on the Storage page.

**Restoring.** Stop Ferric. Either copy a backup over `data_dir/ferric.db`
(delete `ferric.db-wal` and `ferric.db-shm` next to it), or use an export
folder as the new `data_dir`: it is complete on its own and its records
point at the files inside it.

## CLI

```
ferric [--config PATH] [COMMAND]

  serve                      Run the server (default)
  migrate                    Apply database migrations and exit
  user create NAME [--admin] Create a user (prompts for password)
  user set-password NAME     Reset a password
  user disable|enable NAME
  user list
  invite [--admin] [--days N]  Print a new invite link
  scan                       List un-imported folders in each library
  manifest FOLDER            Print the manifest Ferric builds for a folder (JSON)
  backup                     Back up the database to the [backup] store now
  backup FOLDER              Export database, cloud saves and artwork to FOLDER
  storage check              Test every configured store
  storage migrate            Move saves and artwork into the configured stores
```

## Configuration

All options with defaults are in [ferric.example.toml](ferric.example.toml).
The config file is found via `--config`, `$FERRIC_CONFIG`, or `./ferric.toml`.
`FERRIC_DATA_DIR`, `FERRIC_HOST`, `FERRIC_PORT`, `FERRIC_PUBLIC_URL`,
`FERRIC_WEBHOOK_URL` and `FERRIC_STEAMGRIDDB_API_KEY` override the file.

**Notifications.** With `[notifications] webhook_url` (or
`FERRIC_WEBHOOK_URL`) set to a Discord-compatible webhook, Ferric posts a
short message when a game or version is added, an integrity check finds
problems, a scheduled backup fails, or a local disk drops below
`low_space_mib` free. Logging uses `RUST_LOG` (e.g. `RUST_LOG=debug`).

## Security notes

- Passwords are hashed with Argon2id. Sessions, invites and client tokens are
  256-bit random secrets, and only their SHA-256 is stored.
- Session cookies are `HttpOnly`, `SameSite=Lax`, and `Secure` when
  `public_url` is HTTPS. Logout and password changes take effect immediately.
- Login, registration and pairing are rate limited per IP. Password
  hashing runs a few at a time, so a flood of logins can't exhaust memory.
- Cross-site form posts are refused (`Sec-Fetch-Site`, falling back to
  `Origin` checked against `public_url`), on top of `SameSite=Lax` cookies.
  The client API uses bearer tokens, so it isn't affected.
- Strict security headers (CSP, `frame-ancestors 'none'`, `nosniff`) are set
  on every response. The UI uses no JavaScript.
- Folder names and launch commands are validated so nothing escapes a library
  folder.

## Development

```sh
cargo test                  # unit + end-to-end tests (temp DB and library)
cargo clippy --all-targets
cargo run                   # templates/ hot-reload in debug builds
```

### Code layout

The code is organised by feature, and each module owns its SQL, logic and routes:

| Path | What lives there |
|---|---|
| `src/main.rs` | CLI (clap) |
| `src/lib.rs` | Builds the Rocket app, startup tasks |
| `src/config.rs` | `ferric.toml` + env overrides |
| `src/db.rs` | SQLite pool, migrations |
| `src/storage/` | Stores: local folders and S3 buckets behind one interface |
| `src/backup.rs` | Scheduled database backups and full exports |
| `src/jobs.rs` | Recurring background work (scans, cleanup, backups) |
| `src/error.rs` | The one `Error` type (renders HTML or JSON) |
| `src/auth/` | Users, sessions, invites, password hashing, guards, login pages |
| `src/library/` | Games, versions, channels, folder scanning and auto-import (`scan.rs`, `spec.rs`), manifests and deltas, serving and copying game files (`content.rs`), indexing worker |
| `src/metadata/` | PCGamingWiki and Steam lookups, background queue |
| `src/assets.rs` | Content-addressed artwork, in the `[artwork]` store |
| `src/saves/` | Cloud saves: snapshots, conflicts, the client and web endpoints |
| `src/collections/` | Each player's favourites and collections, for desktop clients |
| `src/uploads/` | Uploading versions from the desktop client |
| `src/clients/` | Device pairing and the client JSON API |
| `src/admin/` | Admin pages, one file per sidebar section (overview, games, versions, libraries, uploads, users, storage) |
| `src/web.rs` | Flash messages, cookies, catchers, security headers |
| `templates/` | Tera templates (`base.html.tera` is the layout) |
| `static/` | CSS and other static assets |
| `migrations/` | SQL migrations, applied automatically on start |
| `tests/app/` | End-to-end tests through Rocket's local client |

Queries are plain functions taking `&SqlitePool`, with no repository traits.
Tests run them against a real temporary SQLite database.

## Roadmap

- Desktop client (Tauri), the main missing piece
- Collections and per-user library visibility
- OIDC / SSO login

## License

[AGPL-3.0](LICENSE)
