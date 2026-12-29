# Architecture

Ferric is one Rust process (Rocket, SQLx on SQLite, Tokio). It serves the admin
web pages, the desktop client API (`/api/v1/client`) and the game data. This
page says where things live and how to add to them without growing the core
modules. Read it before opening a feature PR.

## Layout

| Path | Owns |
| --- | --- |
| `src/main.rs` | Command line (`serve`, `migrate`, `user`, `scan`, `backup`, `storage`, …). No logic beyond parsing and dispatch. |
| `src/lib.rs` | `build_rocket`: loads config and stores, starts workers, mounts the routes. |
| `src/config.rs` | `ferric.toml` and its defaults. New settings get a default so old files keep working. |
| `src/db.rs`, `migrations/` | Pool setup and schema. See "Migrations". |
| `src/state.rs` | `AppState`: what handlers share (pool, config, stores, workers). |
| `src/error.rs` | The one `Error` type. Renders JSON under `/api`, HTML elsewhere. |
| `src/auth/` | Users, browser sessions, invites. |
| `src/clients/` | Desktop client tokens, device pairing, `info` (capabilities), the client API root. |
| `src/library/` | Games, versions, folders, scans, manifests and the manifest worker. |
| `src/uploads/` | Admin uploads of new versions from the desktop client. |
| `src/saves/` | Cloud saves: snapshots, resumable uploads, pruning. |
| `src/collections/` | Each player's favourites and collections. |
| `src/storage/` | Where bytes live: local folders and S3 buckets, behind the `Backend` trait. |
| `src/metadata/` | Descriptions, artwork and save locations, behind the `MetadataProvider` and `Supplement` traits. |
| `src/assets.rs` | Cover art and banners, named by SHA-256. |
| `src/integrity/` | Re-hashing and bucket listing checks. |
| `src/backup.rs`, `src/upgrade.rs`, `src/drill.rs` | Scheduled backups, full exports, copies taken before an upgrade, and the restore drill that checks the newest backup. |
| `src/reports/` | Problem reports from clients. |
| `src/requests/` | Games players ask for, and the page they ask on. |
| `src/notify/` | Webhook messages and free-space checks. |
| `src/admin/` | Admin pages, one file per sidebar section. Pages call into the modules above; they don't hold rules of their own. |
| `src/jobs.rs` | Every recurring job, started from one place. |
| `src/secrets.rs` | Encryption of secrets stored in the database (`secret.key`). |
| `src/rate_limit.rs`, `src/web.rs`, `src/util.rs` | Small shared helpers. |
| `templates/`, `static/` | Admin HTML (Tera) and its assets. |
| `tests/` | Integration tests against a real app on a temporary data directory. |
| `docs/` | Operator docs (`RESTORE.md`, `UPGRADING.md`) and the client API (`client-api.md`, `api-fixtures/`). |

Each module has a `//!` comment at the top saying what it does. Keep it up to
date when the module changes.

## Rules for every change

- **Keep files focused.** Aim to stay under about 600 lines. When a file would
  pass that, split it first in its own PR with no behaviour change, then add
  the feature.
- **Refactors and features are separate PRs.** A refactor says "no behaviour
  change" and keeps the tests as they are.
- **Use the seams below** instead of adding another `match` in the middle of
  existing code.
- **Handlers stay thin.** Parse the request, call the module that owns the
  rule, shape the response.
- **Errors** go through `crate::error::Error`. Internal detail is logged, never
  returned to the caller.
- **Nothing deletes data as a side effect of a read or a start-up.** Removing
  files or objects happens in a named job or an explicit admin action, and
  respects stores that were mounted read-only.

## Adding a storage backend

1. Add a file in `src/storage/` that implements `Backend` (`backend.rs` lists
   what a store has to do).
2. Add a `StorageKind` variant in `config.rs` and one arm in `storage::build`.
3. Add the settings it needs to `storage/settings.rs` so the admin page can
   edit and check it. Secret values go through `secrets.rs`.
4. Make sure `ferric storage check` and the integrity check work on it. Missing
   objects must be reported, never silently skipped.

Callers only see `Store`; they never name a backend.

## Adding a metadata provider

1. Implement `MetadataProvider` (finds a game) or `Supplement` (fills gaps
   afterwards) in `src/metadata/`. Put the HTTP and parsing code in its own
   file, like `steam.rs`.
2. Add it to `Pipeline::standard` in `metadata/provider.rs` in the order it
   should be asked. A `Supplement` in the `artwork` list runs after everything
   else and may replace covers and banners (`steamgriddb.rs`). If its key can be
   changed on the admin page, it stays in the pipeline and skips itself while
   there is none (`artwork_key.rs`).
3. A provider that needs a key reads it from config and stays out of the
   pipeline when the key is empty. Everything should still work without it.

Lookup failures are logged and don't fail an import.

## Adding a client-visible feature

Clients decide what to show from the capabilities in
`GET /api/v1/client/info`.

1. Add a variant to `Capability` in `clients/info.rs` with a doc comment naming
   the endpoints. Names never change meaning once released.
2. List it in `capabilities()`, behind a config switch if it can be turned off.
3. Add the routes to the matching `*::api::routes()` and document them in
   `docs/client-api.md`. Add fixtures under `docs/api-fixtures/` for the
   response shapes.
4. Only bump `API_VERSION` or `MIN_CLIENT_VERSION` for a change that breaks
   existing clients. Additions are announced as capabilities.

An old client must keep working against the new server, and the other way
round: the client checks for the capability before it uses the feature.

## Adding a background job

1. Write the work as a function in the module that owns the data.
2. Start it from `jobs::start` (or the module's own worker for queues such as
   manifests and metadata). Don't spawn tasks from route handlers for
   recurring work.
3. Give the interval a config setting with `0` meaning off, if it costs API
   calls or disk reads.
4. Log what it did and what it skipped.

## Migrations

- Files in `migrations/` are numbered and only ever added. A released
  migration is never edited.
- Changes are additive: new tables and new nullable or defaulted columns. A
  step that drops or rewrites data needs a design first.
- Add the new migration's SHA-384 line to `migrations/CHECKSUMS`. The upgrade
  test prints the line when it's missing.
- The database is copied to `backups/` before any migration runs
  (`upgrade.rs`), so a bad upgrade can be undone. See `docs/UPGRADING.md`.

## Data on disk and in stores

- Game data is split into chunks and packs named by their SHA-256. A name
  never changes meaning, so objects can be cached and shared between versions.
- Cloud saves are zips with a history per player and game. Pruned snapshots
  are kept for a while before they're removed.
- `secret.key` in the data directory is deliberately not in backups; without
  it only the secrets added on the admin pages (S3, SteamGridDB) need to be
  entered again.
- `docs/RESTORE.md` is the checklist for rebuilding a server.

## Tests and CI

- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and
  `cargo test --locked` must pass, plus the security audit and the release
  notes check.
- Add a test with the change. Integration tests in `tests/` start the whole
  app; unit tests sit next to the code.
- Releases are driven by PR labels and the PR description; see
  `.github/RELEASING.md`.
