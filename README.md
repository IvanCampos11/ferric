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
- **One binary + SQLite.** No external database or services. Back up with
  `ferric backup`.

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
client. It's sent in resumable, hash-checked 16 MiB parts, assembled in a
hidden `.ferric-uploads/` folder inside the library, then moved into place
with a `ferric.version.toml` and indexed. The web UI doesn't take uploads.
The admin page lists uploads in progress (and can cancel them), and
unfinished uploads are deleted after 7 days without activity. The library
folder must be writable by Ferric for this (don't mount it read-only).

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
  backup DEST                Write a consistent copy of the database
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
| `src/db.rs` | SQLite pool, migrations, backup |
| `src/error.rs` | The one `Error` type (renders HTML or JSON) |
| `src/auth/` | Users, sessions, invites, password hashing, guards, login pages |
| `src/library/` | Games, versions, channels, folder scanning and auto-import (`scan.rs`, `spec.rs`), manifests and deltas, indexing worker |
| `src/metadata/` | PCGamingWiki and Steam lookups, background queue |
| `src/assets.rs` | Content-addressed image storage under `data_dir/assets` |
| `src/clients/` | Device pairing and the client JSON API |
| `src/admin.rs` | Admin pages |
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
