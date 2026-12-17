# Ferric client API (v1)

This is the protocol a desktop client uses to sign in, browse the library and
download games. All endpoints live under `/api/v1/client`, accept and return
JSON (except chunk downloads), and report errors as:

```json
{ "error": "not_found", "message": "not found" }
```

`error` is one of `bad_request`, `unauthorized`, `forbidden`, `not_found`,
`conflict`, `too_many_requests`, `insufficient_storage`,
`storage_unavailable`, `internal_error`.

`507 insufficient_storage` means the server is low on disk space, or (for
cloud saves) the player is over their save quota. It won't fix itself on a
quick retry: show `message` to the user, which says which one it is, and
retry on the next sync. Cloud save uploads, `POST /uploads` and blob
uploads can return it.

`503 storage_unavailable` means the server's storage (for example an S3
bucket) can't be reached right now. It's temporary: retry with a backoff
(say 30 s, then a few minutes). Cloud save uploads and downloads, and
artwork, can return it.

## 0. Server info (no token)

### `GET /info`

Needs no token. Call it before pairing and on start-up:

```json
{
  "server": "ferric",
  "version": "0.2.0",
  "api_version": 1,
  "min_client_version": "0.1.0",
  "capabilities": ["library", "delta_updates", "packs", "playtime", "uploads", "cloud_saves"]
}
```

- `api_version` only changes for changes that break existing clients. If a
  client doesn't know the number, or its own version is lower than
  `min_client_version`, it should tell the user to update instead of
  carrying on.
- `capabilities` lists the features this server offers right now. Turn a
  feature on only when its name is listed, and ignore names you don't know.
  Names never change meaning once released; new features add new names.
  `cloud_saves` is missing when the admin switched saves off.
- A `404` here means an older Ferric server (0.2.0-rc.2 or earlier): assume
  `api_version` 1 and the features in `GET /me`.

| Capability | Endpoints |
|---|---|
| `library` | `/library`, `/games/{id}`, manifests, chunks |
| `delta_updates` | `/versions/{id}/delta` |
| `packs` | `/versions/{id}/packs/{pack}` |
| `playtime` | `POST`/`GET /playtime` |
| `uploads` | `/uploads` (admin clients) |
| `cloud_saves` | `/games/{id}/saves`, `/saves/{id}` |

## 1. Pairing (signing a client in)

Clients never see the user's password. They pair with a short code that the
user approves in their browser, similar to signing into a TV app.

### `POST /pair/start`

```json
{ "name": "Living room PC", "platform": "windows" }
```

`platform` is `windows`, `linux` or `macos`. Response:

```json
{
  "user_code": "K7QF-M2XA",
  "poll_token": "9f2c…(64 hex chars)",
  "verification_url": "https://games.example.com/device",
  "verification_url_complete": "https://games.example.com/device?code=K7QF-M2XA",
  "expires_at": "2026-11-24T18:40:00Z",
  "poll_interval_seconds": 5
}
```

Show `user_code` and `verification_url` to the user (or open
`verification_url_complete` in their browser). Keep `poll_token` secret.
The request expires after 10 minutes.

### `POST /pair/poll`

```json
{ "poll_token": "9f2c…" }
```

Poll every `poll_interval_seconds`:

* `{ "status": "pending" }`: not approved yet, so keep polling.
* `{ "status": "approved", "client_id": "cli_…", "token": "…" }`: done.
  Store `token` securely (OS keychain). It is returned **once**.
* `404 not_found`: expired, denied or already redeemed. Start over.

## 2. Authenticated requests

Send the client token on every other request:

```
Authorization: Bearer <token>
```

A `401` means the token was revoked (by the user, an admin, or the account
was disabled). Drop it and pair again.

| Method | Path | Description |
|---|---|---|
| GET  | `/me` | The client, the signed-in user, and server features |
| POST | `/sign-out` | Revoke this client's own token (`204`) |
| GET  | `/library` | Games with at least one downloadable version |
| GET  | `/games/{game_id}` | One game and its downloadable versions |
| GET  | `/versions/{version_id}/manifest` | File list and chunk hashes |
| GET  | `/versions/{version_id}/delta?from={old_version_id}` | Chunks to fetch when updating |
| GET  | `/versions/{version_id}/files/{file}/chunks/{chunk}` | Raw bytes of one chunk |
| GET  | `/versions/{version_id}/packs/{pack}` | Several small files, concatenated |
| POST | `/playtime` | Report a finished play session (`204`) |
| GET  | `/playtime` | The user's playtime per game |
| GET  | `/games/{game_id}/saves` | Cloud save snapshots for a game |
| POST | `/games/{game_id}/saves` | Upload a save snapshot |
| GET  | `/saves/{snapshot_id}` | Download a save snapshot (zip) |
| DELETE | `/games/{game_id}/saves` | Delete all cloud saves for a game (`204`) |

`GET /me` includes what the server supports:

```json
{
  "client": { "id": "cli_…", "name": "Desk PC", "platform": "windows", "...": "…" },
  "user": { "id": "usr_…", "username": "ivan", "display_name": "Ivan", "is_admin": true },
  "server": {
    "version": "0.2.0",
    "api_version": 1,
    "capabilities": ["library", "delta_updates", "packs", "playtime", "uploads", "cloud_saves"],
    "cloud_saves": true,
    "max_save_snapshot_bytes": 268435456
  }
}
```

`capabilities` and `api_version` match [`GET /info`](#get-info); older
servers don't send them.

### Library / game objects

```json
{
  "id": "game_…",
  "slug": "celeste",
  "title": "Celeste",
  "description": "Help Madeline survive her inner demons…",
  "developers": "Maddy Makes Games Inc.",
  "publishers": "Maddy Makes Games Inc.",
  "genres": "Action, Adventure, Indie",
  "release_date": "Jan 25, 2018",
  "steam_app_id": 504230,
  "cover_url": "/assets/83ab…a1.jpg",
  "banner_url": "/assets/fe31…a3.jpg",
  "save_locations": [
    { "platform": "linux", "path": "{xdgdatahome}/Celeste/Saves/*.celeste" }
  ],
  "playtime": {
    "total_seconds": 54000,
    "sessions": 12,
    "last_played_at": "2026-11-24T20:30:00Z"
  },
  "updated_at": "2026-11-24T18:00:00Z",
  "versions": [
    {
      "id": "ver_…",
      "name": "1.4.0.0",
      "platform": "linux",
      "channel": "stable",
      "is_current": true,
      "launch_command": "Celeste",
      "setup_command": null,
      "total_size": 1234567,
      "created_at": "2026-11-20T09:00:00Z"
    }
  ]
}
```

Every metadata field may be `null`, and `save_locations` may be empty.

Versions are listed newest first. Each platform and channel (`stable` or
`beta`) has at most one version with `is_current: true`. Install that one, and
treat a change of the current version as "an update is available". Users who
opt into beta follow the `beta` current version if one exists, and `stable`
otherwise. Older versions stay listed, so users can roll back.

### Artwork

`cover_url` (portrait, roughly 2:3) and `banner_url` (wide, roughly 31:10) are
server-relative. Fetch them with the same `Authorization` header. Their
contents never change for a given URL, so they can be cached forever.

### Save locations

Paths come from PCGamingWiki, or from an admin who typed them in, and use its
[path variables](https://www.pcgamingwiki.com/wiki/Template:Path) in braces.
The common ones are:

| Variable | Meaning |
|---|---|
| `{game}` | The install folder |
| `{userprofile}`, `{userprofile\documents}` | `%USERPROFILE%`, its Documents folder |
| `{appdata}`, `{localappdata}`, `{programdata}` | `%APPDATA%`, `%LOCALAPPDATA%`, `%PROGRAMDATA%` |
| `{hkcu}`, `{hklm}` | Windows registry roots (not files) |
| `{linuxhome}`, `{xdgdatahome}`, `{xdgconfighome}` | `~`, `$XDG_DATA_HOME` (`~/.local/share`), `$XDG_CONFIG_HOME` (`~/.config`) |
| `{osxhome}` | `~` on macOS |
| `{uid}`, `{steam}` | Store-specific user ID or Steam folder; usually not resolvable |

Paths may contain `*` wildcards. Skip any entry you can't resolve. Use
the entries for the platform of the **installed version**, not the OS: a
Windows version running under Proton or Wine on Linux uses the `windows`
paths, resolved inside its Wine prefix. `launch_command` and `setup_command` are
relative to the install folder. The first word is the program path and
the rest are arguments; a path with spaces is wrapped in double quotes
(`"Sky Pilot (USA).sfc"`). The server guarantees it is a relative path that
doesn't contain `..`. For console platforms, the program path is the ROM or
disc image to open in the emulator.

## 3. Downloading a version

### Manifest

```json
{
  "version": { "...": "same shape as above" },
  "manifest": {
    "format": 2,
    "chunk_size": 67108864,
    "total_size": 1234567,
    "files": [
      {
        "path": "bin/game.x86_64",
        "size": 1200000,
        "executable": true,
        "chunks": ["<sha256 hex>", "..."]
      },
      {
        "path": "data/ui/icon.png",
        "size": 5120,
        "executable": false,
        "chunks": [],
        "pack": { "index": 0, "offset": 81920, "sha256": "<sha256 of the file>" }
      }
    ],
    "packs": [
      { "size": 7340032, "sha256": "<sha256 of the pack>", "files": [1, 2, 3] }
    ]
  }
}
```

Check `format` first and refuse to install from a format you don't know.
Format 1 manifests (indexed by older servers) have no `packs` and no `pack`
fields; everything else is the same.

Every non-empty file is delivered one of two ways:

* **Chunked** (large files): `chunks` lists one hash per chunk, and `pack`
  is absent.
* **Packed** (files under 1 MiB): `chunks` is empty and `pack` says which
  pack holds the file, at which byte offset, and the file's own hash.

A version with tens of thousands of small files therefore needs a few
hundred pack downloads instead of one request per file.

* `path` is always `/`-separated and relative. Still validate it
  client-side. Reject absolute paths and `..` components.
* A file has `ceil(size / chunk_size)` chunks. Chunk *i* covers bytes
  `[i * chunk_size, min((i + 1) * chunk_size, size))`. Empty files have no
  chunks: just create them.
* `executable` mirrors the Unix execute bit on the server.
* A pack's `files` are indexes into `files`, in byte order: the pack is
  those files' contents concatenated, with nothing in between.

### Chunks

`GET /versions/{version_id}/files/{file_index}/chunks/{chunk_index}` returns
`application/octet-stream`. Here `file_index` is the position in `files`.
Response headers:

* `Content-Length`: exact byte count, for progress bars
* `X-Ferric-Chunk-Sha256`: expected hash (same as in the manifest)
* `X-Ferric-Chunk-Length`: same as `Content-Length`

Verify each chunk's SHA-256 before writing it.

### Packs

`GET /versions/{version_id}/packs/{pack_index}` returns the pack's bytes with
`Content-Length` and `X-Ferric-Pack-Sha256`. Verify the pack hash, then for
each index in the pack's `files`, write `size` bytes starting at that file's
`pack.offset` to its path. Packs are at most 16 MiB.

### Redirects to storage

A chunk or pack request may answer `302 Found` with a `Location` pointing at
the server's storage (an S3 bucket) instead of sending the bytes itself.
Follow it, but **don't send the `Authorization` header to the new host**:
the link carries its own short-lived signature (valid for an hour to start
the download), and an extra credential makes the bucket reject it. Most HTTP
clients already drop `Authorization` on redirects to another host (reqwest
does). The redirected response has no `X-Ferric-*` headers, so take the
expected hash from the manifest, as you should anyway.

Because every chunk and pack is independently addressed and hashed, a
client can:

* download chunks and packs in parallel (4–8 at a time works well),
* resume an interrupted install by skipping chunks and files already on disk, and
* "verify / repair" an install by re-hashing local files against the manifest.

A `409 conflict` from the manifest, a chunk or a pack whose `message`
mentions damage means the server's integrity check found this version's
files damaged. It is hidden from game listings until an admin fixes it.
Show the message and offer another version, or try again later.

Otherwise, a `409 conflict` (from a chunk or a pack) means the files on the server
changed since the manifest was built. Wait for the admin to re-index the version, then fetch the manifest
again. The server only detects size changes cheaply. If a file was edited in
place and kept its size, the client sees a hash mismatch instead. Treat a
hash mismatch the same way: retry once, then re-fetch the manifest.

### Updating an install

```
GET /versions/{new_version_id}/delta?from={installed_version_id}
```

```json
{
  "from": "ver_old",
  "to": "ver_new",
  "chunk_size": 67108864,
  "download_bytes": 1048576,
  "files": [
    { "index": 3, "path": "bin/game.x86_64", "chunks": [0, 5] },
    { "index": 9, "path": "data/new.pak", "chunks": [0, 1, 2] },
    { "index": 10, "path": "empty.cfg", "chunks": [] }
  ],
  "packs": [4, 17],
  "removed": ["data/old.pak"]
}
```

To apply it:

1. Fetch the new version's manifest. It holds the sizes and executable bits.
2. For each entry in `files`, download only the listed chunks (`index` is the
   position in the new manifest) and write them at `chunk * chunk_size`.
3. Download each pack in `packs` and write out every file it contains (some
   may be unchanged; rewriting them is harmless). Files in neither list are
   unchanged.
4. Truncate or extend every file to its `size` from the new manifest, and
   create empty files.
5. Delete the paths in `removed`.
6. Optionally verify (below), then record the new version ID as installed.

Write updates into a staging copy, or keep a journal, so an interrupted update
can be resumed. If `from` no longer exists on the server (404), fall back to
verifying against the new manifest.

### Verify / repair

Re-hash every chunked file in `chunk_size` pieces and every packed file whole,
and compare against the manifest. Re-download any chunk that differs or is
missing, and any pack holding a packed file that differs or is missing, delete files that
aren't in the manifest, and fix sizes and executable bits. The same routine
works for first installs, resumes, repairs, and updates where `from` is unknown.

## 4. Uploading (admins only)

A client signed in as an **admin** can upload a game version from the user's
computer. The browser can't: this is the only upload path besides copying
folders onto the server. All upload endpoints return `403 forbidden` for
non-admin users, so check `user.is_admin` from `GET /me` before showing an
upload button.

| Method | Path | Description |
|---|---|---|
| GET    | `/uploads/targets` | Manifest layout, libraries, every game and its version names |
| POST   | `/uploads` | Start an upload with the version's manifest (`201`) |
| GET    | `/uploads` | Unfinished uploads |
| GET    | `/uploads/{id}` | One upload, with the blobs still missing |
| PUT    | `/uploads/{id}/blobs/{sha256}` | Send one chunk or pack (`204`) |
| POST   | `/uploads/{id}/finish` | Record the version; downloadable at once |
| DELETE | `/uploads/{id}` | Cancel (`204`) |

### How it works

1. The client builds the version's **manifest** (the same format it downloads,
   see section 3) from the folder on the user's computer.
2. It sends the manifest. The server answers with the **blobs** (chunks and
   packs, named by their SHA-256) it doesn't have yet, in any game or
   version of the target library's storage.
3. The client sends only those. Each is checked against its hash, and each
   file inside a pack against its own hash, before it's stored.
4. It finishes: the version is ready to download immediately.

Re-uploading a game the server already has sends nothing; a patch sends only
the chunks and packs that changed. Resuming after a crash is asking for the
upload again and sending what's still missing.

### 1. Pick a target and the layout

`GET /uploads/targets`:

```json
{
  "layout": { "chunk_size": 67108864, "pack_threshold": 1048576, "pack_size": 16777216 },
  "libraries": [ { "id": "main", "storage": "b2" } ],
  "games": [
    { "id": "game_…", "title": "Celeste", "library_id": "main",
      "folder": "Celeste", "archived": false, "versions": ["1.4.0.0-linux"] }
  ]
}
```

Use it to let the user choose an existing game or create a new one, and to
warn early about a version name that's already taken.

### 2. Build the manifest

Build it exactly as the server indexes folders, so that identical files give
identical chunks and packs (that's what makes deduplication work):

1. Walk the folder depth-first. In each directory, visit entries sorted by
   name, comparing the names' bytes. Skip symlinks and anything that isn't a
   regular file. Paths are relative and `/`-separated.
2. Files with `0 < size < pack_threshold` are **packed**. Everything else
   (including empty files) is **chunked**: one SHA-256 per `chunk_size`
   piece, none for an empty file.
3. Packed files go into the current pack in walk order. Before adding a
   file, if `pack.size + file.size > pack_size`, close the current pack and
   start a new one. After adding a file, close the pack if the first byte of
   `sha256(path)` is `0`. A pack's `sha256` is the hash of its files'
   bytes, concatenated in order. Each packed file records `pack.index`,
   `pack.offset` (its position in the pack) and its own `pack.sha256`.

The reference implementation is `generate` in
[`src/library/manifest.rs`](../src/library/manifest.rs): it has no server
dependencies, so a Rust client can copy it as is. To check your own code,
`ferric manifest <folder>` prints the manifest the server builds for a
folder: yours should match it byte for byte (as JSON values).

The server checks that the manifest is consistent (paths, chunk counts,
pack layout, `chunk_size` equal to the layout's) and rejects it with `400`
otherwise. A different packing still uploads fine, it just deduplicates
less.

### 3. Start

```json
POST /uploads
{
  "game_id": "game_…",
  "version": {
    "name": "1.4.0.0-windows",
    "platform": "windows",
    "launch": "Celeste.exe",
    "setup": null,
    "channel": "stable",
    "make_current": true
  },
  "manifest": { "format": 2, "chunk_size": 67108864, "total_size": 0, "files": [ … ], "packs": [ … ] }
}
```

* Set exactly one of `game_id` (add a version to that game) or
  `new_game: { "folder": "MyGame", "title": "My Game", "library_id": "main" }`.
  `title` is optional (metadata lookups fill it in), and `library_id` is only
  needed when `targets` lists more than one library.
* `title_id` (optional, top level): a console game's title ID / game ID
  (letters, digits and `-`, up to 32), saved on the game when the upload
  finishes. Emulator clients use it to find save files.
* `version.name` (like `new_game.folder`) must be a plain folder name that
  doesn't start with `.`. `channel` defaults to `stable`, `make_current` to
  `true`, `setup` is optional; `launch` and `setup` follow the same rules as
  in the admin UI.
* `total_size` is computed by the server; any value is fine.
* The body may be up to 256 MiB (about a million files).

The response (also returned by `GET /uploads/{id}`):

```json
{
  "id": "upl_…",
  "game_id": "game_…",
  "library_id": "main",
  "game_folder": "Celeste",
  "version_name": "1.4.0.0-windows",
  "storage": "b2",
  "total_size": 1238663,
  "file_count": 2,
  "blob_count": 3,
  "missing": [ { "hash": "9f2c…", "size": 67108864 } ],
  "missing_bytes": 67108864,
  "created_at": "2026-11-28T10:00:00Z",
  "expires_at": "2026-12-05T10:00:00Z"
}
```

Save `id`. Errors are reported before any data is sent: `409 conflict` if
the version already exists, another upload of it is in progress, or (with
`new_game`) the folder is already a game; `400` for invalid names or an
inconsistent manifest.

### 4. Send the missing blobs

```
PUT /uploads/{id}/blobs/{sha256}
Content-Type: application/octet-stream

<exactly the blob's bytes>
```

A chunk is `size` bytes of its file starting at `chunk_index * chunk_size`;
a pack is its files' bytes concatenated in the pack's `files` order. A `400`
means the bytes didn't match: read the file again and resend (if it keeps
failing, the file changed since you built the manifest: start over).
Sending a blob twice is harmless, any order works, and 2–4 at a time is a
good default. A blob that isn't part of this upload is refused with `400`.

### 5. Resume

After a crash or a dropped connection, `GET /uploads/{id}` and send what's
in `missing`. If the local files changed since the upload started, cancel
and start over with a new manifest. Uploads with nothing new for 7 days are
deleted.

### 6. Finish

`POST /uploads/{id}/finish` returns:

```json
{ "game_id": "game_…", "version_id": "ver_…" }
```

The version is recorded with your manifest and is downloadable right away
(no folder is written and nothing is re-indexed). `409` means blobs are
still missing.

`DELETE /uploads/{id}` cancels. Blobs already sent that nothing else uses
are cleaned up after a day. Admins can also cancel uploads from the web
admin page.

## 5. Playtime

```json
POST /playtime
{
  "game_id": "game_…",
  "started_at": "2026-11-24T18:00:00Z",
  "duration_seconds": 5400,
  "session_id": "3f0b8c1e-6a4d-4c3e-9d2a-1b7f5e9c0a42"
}
```

Report each session once the game exits. Generate a fresh `session_id`
(a UUID) when the game starts, and keep it with the report until the server
has accepted it. Sending the same `session_id` again is a no-op, so retry
freely after timeouts. If the server can't be reached, queue reports
locally and send them later.

Rejected with `400`: `duration_seconds` outside 0 to 7 days, a session that
ends more than 5 minutes in the future (check the device clock), a session
that started over a year ago, or a `session_id` that isn't 1–64 letters,
digits, `-` or `_`. A `404` means the game no longer exists, so drop the
report.

`GET /playtime` lists the user's totals, most recently played first:

```json
[
  { "game_id": "game_…", "total_seconds": 54000, "sessions": 12,
    "last_played_at": "2026-11-24T20:30:00Z" }
]
```

The same `playtime` object is included in every game from `/library` and
`/games/{id}`, with zeros and `null` for unplayed games.

## 6. Cloud saves

When `server.cloud_saves` is true, the client backs up a player's saves to
the server and keeps them in sync between devices. The server stores
snapshots: each is one zip of the save files, kept per player and game. The
newest snapshot is **the cloud version**. Older ones (up to `keep`) are
backups, which players can download or restore on the web (`/saves`).
Restoring stores a copy of the old snapshot as a new cloud version (new
`id`, `device_name` like "Restored from Desk PC, 2026-11-24 20:30 UTC"), so
clients see it as an ordinary "cloud changed" and need nothing extra.

The server doesn't read the zips, so the client decides what's in them. Use
this layout so every client can restore any snapshot:

```
ferric-save.json
locations/0/<files under save location 0>
locations/1/<files under save location 1>
```

```json
{ "format": 1, "game_id": "game_…", "platform": "windows",
  "locations": [ { "index": 0, "path": "{appdata}/Celeste/Saves" } ],
  "created_at": "2026-11-24T20:30:00Z" }
```

`index` is the position in the game's `save_locations` filtered to
`platform`. A path with wildcards is stored relative to the folder before
its first wildcard part. For example, `{xdgdatahome}/Celeste/Saves/*.celeste`
stores `Saves/0.celeste` as `locations/0/0.celeste`.

### What the client keeps per game

* `synced_id`: the snapshot this device last uploaded or restored (none at
  first).
* `synced_fingerprint`: a fingerprint of the local save files at that moment.
  Use a hash over the sorted list of (path, size, content hash). Modification
  times change too easily to rely on.

"Local changed" means the current fingerprint differs from
`synced_fingerprint`; with no `synced_id`, it means there are any local save
files at all. "Cloud changed" means the cloud version's `id` isn't
`synced_id`.

### Before launching the game

`GET /games/{game_id}/saves`:

```json
{
  "cloud": { "id": "save_…", "game_id": "game_…", "parent_id": "save_…",
             "device_name": "Steam Deck", "platform": "windows",
             "size": 1048576, "sha256": "…", "created_at": "2026-11-24T20:30:00Z" },
  "snapshots": [ "…newest first; the first one is `cloud`…" ],
  "max_snapshot_bytes": 268435456,
  "keep": 10
}
```

| Local changed | Cloud changed | Do |
|---|---|---|
| no  | no  | Launch. |
| yes | no  | Upload (below), then launch. |
| no  | yes | Download the cloud version, restore it, set `synced_id` and `synced_fingerprint`, then launch. |
| yes | yes | **Conflict**: ask the player (below). |

A cloud version from another `platform` can't simply be restored. Show it
in the conflict dialog with a warning, or skip syncing.

### After the game exits

Zip the saves. If the fingerprint is unchanged, do nothing. Otherwise:

```
POST /games/{game_id}/saves?platform=windows&parent={synced_id}
X-Ferric-Save-Sha256: <sha256 of the zip>
Content-Type: application/zip

<zip bytes>
```

Leave `parent` out if this device never synced. Responses:

* `201` with the new snapshot: set `synced_id` to its `id`, and save the
  fingerprint.
* `200` with the existing cloud version: it was identical, so do the same.
* `409 conflict`: another device uploaded since `synced_id`. Ask the
  player.
* `400`: the hash didn't match (upload again), the body isn't a zip, or it's
  over `max_snapshot_bytes`.
* `507 insufficient_storage`: over the player's cloud save quota, or the
  server's disk is nearly full. Keep the local saves, tell the player
  (`message`), and retry on the next sync. Players see their usage on their
  account page and can delete a game's cloud saves on its web page.

If the server is unreachable, remember that an upload is pending and do it
before the next launch.

### Resolving a conflict

Like Steam, let the player choose. Show both sides: the local saves' newest
modification time and this device's name, against the cloud version's
`created_at` and `device_name`.

* **Use cloud**: back up the local save files first (for example, the last
  3 local backups), then `GET /saves/{cloud.id}`, check
  `X-Ferric-Save-Sha256`, restore, and set `synced_id = cloud.id`.
* **Use local**: upload with `&force=true`, which replaces the cloud version
  whatever it is. The previous cloud version stays in history as a backup.

### Other details

* Every snapshot request only sees the signed-in user's own snapshots.
* `DELETE /games/{game_id}/saves` deletes all of the user's snapshots for a
  game. The web game page offers the same.
* Don't sync while the game is running.
* A snapshot the server's integrity check found damaged is skipped: it
  disappears from the history, and the cloud version becomes the newest
  good snapshot. If `synced_id` no longer appears, treat it like a
  conflict.
