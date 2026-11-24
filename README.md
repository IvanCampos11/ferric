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
  reads them. Admins import games and versions from the web UI.
- **Chunked manifests.** Every version is indexed into 64 MiB chunks with a
  SHA-256 per chunk, so clients can download in parallel, resume, and repair.
- **Device pairing.** Clients never handle passwords. The user approves a
  short code (`K7QF-M2XA`) in their browser, and the client can be revoked
  any time.
- **Invite-only accounts.** Admins hand out single-use invite links.
- **Playtime tracking** reported by clients.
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

When importing a version, choose its platform and the launch command
relative to the version folder, e.g. `Celeste` or `bin/game.x86_64 --fullscreen`.
If files on disk change later, press **Re-index** on the game's admin page.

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
| `src/library/` | Games, versions, folder scanning, manifests, indexing worker |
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
- Cover art and metadata (manual upload first, then IGDB / SteamGridDB)
- Collections and per-user library visibility
- Cloud saves
- OIDC / SSO login

## License

[AGPL-3.0](LICENSE)
