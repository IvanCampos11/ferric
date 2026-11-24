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
    "format": 1,
    "chunk_size": 67108864,
    "total_size": 1234567,
    "files": [
      {
        "path": "bin/game.x86_64",
        "size": 1200000,
        "executable": true,
        "chunks": ["<sha256 hex>", "..."]
      }
    ]
  }
}
```

* `path` is always `/`-separated and relative. Still validate it
  client-side. Reject absolute paths and `..` components.
* A file has `ceil(size / chunk_size)` chunks. Chunk *i* covers bytes
  `[i * chunk_size, min((i + 1) * chunk_size, size))`. Empty files have no
  chunks: just create them.
* `executable` mirrors the Unix execute bit on the server.

### Chunks

`GET /versions/{version_id}/files/{file_index}/chunks/{chunk_index}` returns
`application/octet-stream`. Here `file_index` is the position in `files`.
Response headers:

* `Content-Length`: exact byte count, for progress bars
* `X-Ferric-Chunk-Sha256`: expected hash (same as in the manifest)
* `X-Ferric-Chunk-Length`: same as `Content-Length`

Verify each chunk's SHA-256 before writing it. Because every chunk is
independently addressed and hashed, a client can:

* download chunks in parallel,
* resume an interrupted install by skipping chunks already on disk, and
* "verify / repair" an install by re-hashing local files against the manifest.

A `409 conflict` means the files on the server changed since the manifest was
built. Wait for the admin to re-index the version, then fetch the manifest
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
  "removed": ["data/old.pak"]
}
```

To apply it:

1. Fetch the new version's manifest. It holds the sizes and executable bits.
2. For each entry in `files`, download only the listed chunks (`index` is the
   position in the new manifest) and write them at `chunk * chunk_size`. Files
   not listed are unchanged.
3. Truncate or extend every file to its `size` from the new manifest, and
   create empty files.
4. Delete the paths in `removed`.
5. Optionally verify (below), then record the new version ID as installed.

Write updates into a staging copy, or keep a journal, so an interrupted update
can be resumed. If `from` no longer exists on the server (404), fall back to
verifying against the new manifest.

### Verify / repair

Re-hash every local file in `chunk_size` pieces and compare against the
manifest. Re-download any chunk that differs or is missing, delete files that
aren't in the manifest, and fix sizes and executable bits. The same routine
works for first installs, resumes, repairs, and updates where `from` is unknown.

## 4. Playtime

```json
POST /playtime
{ "game_id": "game_…", "started_at": "2026-11-24T18:00:00Z", "duration_seconds": 5400 }
```

Report once when the game exits. `duration_seconds` must be between 0 and 7 days.
