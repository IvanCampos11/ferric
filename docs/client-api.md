# Ferric client API (v1)

This is the protocol a desktop client uses to sign in, browse the library and
download games. All endpoints live under `/api/v1/client`, accept and return
JSON (except chunk downloads), and report errors as:

```json
{ "error": "not_found", "message": "not found" }
```

`error` is one of `bad_request`, `unauthorized`, `forbidden`, `not_found`,
`conflict`, `too_many_requests`, `internal_error`.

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
| GET  | `/me` | The client and the signed-in user |
| POST | `/sign-out` | Revoke this client's own token (`204`) |
| GET  | `/library` | Games with at least one downloadable version |
| GET  | `/games/{game_id}` | One game and its downloadable versions |
| GET  | `/versions/{version_id}/manifest` | File list and chunk hashes |
| GET  | `/versions/{version_id}/delta?from={old_version_id}` | Chunks to fetch when updating |
| GET  | `/versions/{version_id}/files/{file}/chunks/{chunk}` | Raw bytes of one chunk |
| GET  | `/versions/{version_id}/packs/{pack}` | Several small files, concatenated |
| POST | `/playtime` | Report a finished play session (`204`) |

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

Paths come from PCGamingWiki and use its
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

Paths may contain `*` wildcards. Skip any entry you can't resolve. `launch_command` and `setup_command` are
relative to the install folder. The first word is the program path and
the rest are arguments. The server guarantees it is a relative path that
doesn't contain `..`.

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

Because every chunk and pack is independently addressed and hashed, a
client can:

* download chunks and packs in parallel (4–8 at a time works well),
* resume an interrupted install by skipping chunks and files already on disk, and
* "verify / repair" an install by re-hashing local files against the manifest.

A `409 conflict` (from a chunk or a pack) means the files on the server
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
| GET    | `/uploads/targets` | Libraries, every game and its version names |
| POST   | `/uploads` | Start an upload (`201`) |
| GET    | `/uploads` | Unfinished uploads |
| GET    | `/uploads/{id}` | One upload, with the parts the server has |
| PUT    | `/uploads/{id}/parts/{part}` | Send one part (`204`) |
| POST   | `/uploads/{id}/finish` | Move it into the library and import it |
| DELETE | `/uploads/{id}` | Cancel (`204`) |

### How the bytes are sent

Concatenate the contents of all files, in the order you listed them, into
one logical stream (don't actually build it; just read the right ranges).
The stream is cut into parts of `part_size` bytes (16 MiB), the last one
shorter. Part *n* covers stream bytes `[n * part_size, min((n + 1) *
part_size, total_size))`, which may span several small files or be a slice
of one big file. Empty files take no bytes.

This keeps a version with thousands of small files down to `total_size /
part_size` requests, and makes resuming a matter of re-sending missing parts.

### 1. Pick a target

`GET /uploads/targets`:

```json
{
  "part_size": 16777216,
  "libraries": ["main"],
  "games": [
    { "id": "game_…", "title": "Celeste", "library_id": "main",
      "folder": "Celeste", "archived": false, "versions": ["1.4.0.0-linux"] }
  ]
}
```

Use it to let the user choose an existing game or create a new one, and to
warn early about a version name that's already taken.

### 2. Start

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
  "files": [
    { "path": "Celeste.exe", "size": 1234567, "executable": false },
    { "path": "Content/Dialog/English.txt", "size": 4096, "executable": false }
  ]
}
```

* Set exactly one of `game_id` (add a version to that game) or
  `new_game: { "folder": "Celeste", "title": "Celeste", "library_id": "main" }`.
  `title` is optional (metadata lookups fill it in), and `library_id` is only
  needed when `targets` lists more than one library.
* `version.name` becomes the version folder name. Like `new_game.folder`, it
  must be a plain folder name that doesn't start with `.`.
* `channel` defaults to `stable` and `make_current` to `true`. `setup` is
  optional. `launch` and `setup` follow the same rules as in the admin UI.
* `files` lists every regular file, with `/`-separated paths relative to the
  version folder. Skip symlinks. Don't include `ferric.version.toml`, because
  the server writes it.
* The body may be up to 128 MiB, which is plenty for a million files.

The response (also returned by `GET /uploads/{id}`):

```json
{
  "id": "upl_…",
  "game_id": "game_…",
  "library_id": "main",
  "game_folder": "Celeste",
  "version_name": "1.4.0.0-windows",
  "total_size": 1238663,
  "part_size": 16777216,
  "part_count": 1,
  "file_count": 2,
  "received_parts": [],
  "received_bytes": 0,
  "created_at": "2026-11-25T10:00:00Z",
  "expires_at": "2026-12-02T10:00:00Z"
}
```

Save `id` together with the file list you sent, so you can resume after a
restart. Errors are reported before any data is sent: `409 conflict` if the
version already exists, another upload of it is in progress, or (with
`new_game`) the folder is already a game; `400` for invalid names or paths.

### 3. Send parts

```
PUT /uploads/{id}/parts/{part}
X-Ferric-Part-Sha256: <sha256 hex of this part's bytes>
Content-Type: application/octet-stream

<exactly the part's bytes>
```

The server checks the length and hash before writing anything. A `400`
means the bytes didn't match, so read and send that part again. Sending a
part twice is harmless. Parts can be sent in any order, and sending 2–4 at
a time is a good default.

### 4. Resume

After a crash or a dropped connection, `GET /uploads/{id}` and send every
part that isn't in `received_parts`. If the local files might have changed
since the upload started (size or modification time differ from what you
saved), cancel and start over: the server can only check each part against
the hash you send with it. Uploads with no new part for 7 days are deleted.

### 5. Finish

`POST /uploads/{id}/finish` returns:

```json
{ "game_id": "game_…", "version_id": "ver_…" }
```

The files are moved into `<library>/<game folder>/<version name>/` with a
generated `ferric.version.toml`, and the version is imported and indexed. It
shows up in `GET /games/{game_id}` once indexing is done (seconds to minutes,
depending on size). `409` means parts are missing (resume) or the version
folder appeared in the meantime.

`DELETE /uploads/{id}` cancels and deletes the partial upload. Admins can
also cancel uploads from the web admin page.

## 5. Playtime

```json
POST /playtime
{ "game_id": "game_…", "started_at": "2026-11-24T18:00:00Z", "duration_seconds": 5400 }
```

Report once when the game exits. `duration_seconds` must be between 0 and 7 days.
