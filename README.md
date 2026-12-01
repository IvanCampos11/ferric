# Ferric

A self-hosted game distribution server written in Rust. Point it at the
folders where you keep your DRM-free games. Ferric turns them into a private,
Steam-style library for your friends and family. A desktop client signs in
with a pairing code and downloads games in verified, resumable chunks.

> **Status: early development.** The server, web UI and client API work and
> are tested. There is no desktop client yet: the protocol is documented in
> [docs/client-api.md](docs/client-api.md).

## Features

- **Library from plain folders.** `<library>/<Game>/<Version>/…`. Ferric only
  reads them. Drop a `ferric.version.toml` in a version folder and scheduled
  scans import it automatically; otherwise import from the web UI.
- **Automatic metadata.** Descriptions, developers, genres, cover art,
  banners and **save-game locations** come from PCGamingWiki and the Steam
  store. Both are free and need no API keys. You can also upload your own artwork.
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
- **Cloud saves.** Clients back up save games after playing and sync them
  between devices. On a conflict the player picks the local or the cloud
  copy, like Steam. Older snapshots are kept as backups. Save locations come
  from PCGamingWiki, or admins type them in.
- **Local disk or S3, or both.** Cloud saves, artwork and backups can live in
  the data folder, another disk, or any S3-compatible bucket (AWS, Backblaze
  B2, Cloudflare R2, Wasabi, MinIO, Garage, …), chosen per kind of data.
- **Automatic backups.** The database is backed up every day to the store of
  your choice; `ferric backup <folder>` exports everything.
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
add a new version folder or press **Re-index**.

### Metadata

When a game is imported, Ferric looks it up on PCGamingWiki and, if a Steam app
ID is known, on the Steam store. It only fills in empty fields, so your edits
survive. A title that is still just the folder name is replaced with the
official one. On a game's admin page you can set the PCGamingWiki page or Steam
app ID and re-fetch (this replaces existing data), upload your own cover or
banner, or edit any field. Set `[metadata] enabled = false` for a fully offline
server.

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

**The easy way: the admin page.** Under **Admin → Storage**, *Add S3 storage*
takes the endpoint, bucket and access key (with examples for Backblaze B2,
Cloudflare R2 and Wasabi), writes a test file before saving anything, and
stores the secret encrypted. *Where things go* then picks the store for cloud
saves, artwork, backups and each library's games. Changes apply immediately,
no restart, and override `ferric.toml`.

Bucket secrets are encrypted with `data_dir/secret.key`. Scheduled database
backups leave that file out on purpose, so a leaked backup doesn't leak
credentials; keep a copy of it, or re-enter the secrets after a restore
(`ferric backup <folder>` exports include it).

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

**If a bucket is down**, only what lives there is affected: clients get
`503 storage_unavailable` and retry later, and everything else keeps
working. Add a lifecycle rule to the bucket that removes incomplete
multipart uploads after a day.

**Backups.** Scheduled backups cover the database. Saves and artwork in a
bucket are already off the server; ones on a local disk need their own
backup, or `ferric backup /path/to/folder`, which exports the database,
every cloud save and all artwork (checking each file's hash on the way)
into a folder laid out like a data directory.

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
`FERRIC_DATA_DIR`, `FERRIC_HOST`, `FERRIC_PORT` and `FERRIC_PUBLIC_URL`
override the file. Logging uses `RUST_LOG` (e.g. `RUST_LOG=debug`).

## Security notes

- Passwords are hashed with Argon2id. Sessions, invites and client tokens are
  256-bit random secrets, and only their SHA-256 is stored.
- Session cookies are `HttpOnly`, `SameSite=Lax`, and `Secure` when
  `public_url` is HTTPS. Logout and password changes take effect immediately.
- Login, registration and pairing are rate limited per IP.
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
