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
| GET  | `/versions/{version_id}/files/{file}/chunks/{chunk}` | Raw bytes of one chunk |
| POST | `/playtime` | Report a finished play session (`204`) |

### Library / game objects

```json
{
  "id": "game_…",
  "slug": "my-game",
  "title": "My Game",
  "description": "…",
  "updated_at": "2026-11-24T18:00:00Z",
  "versions": [
    {
      "id": "ver_…",
      "name": "v1.2",
      "platform": "linux",
      "launch_command": "bin/game.x86_64 --fullscreen",
      "setup_command": null,
      "total_size": 1234567,
      "created_at": "2026-11-20T09:00:00Z"
    }
  ]
}
```

Versions are listed newest first. `launch_command` and `setup_command` are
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

* `X-Ferric-Chunk-Sha256`: expected hash (same as in the manifest)
* `X-Ferric-Chunk-Length`: expected byte count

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

## 4. Playtime

```json
POST /playtime
{ "game_id": "game_…", "started_at": "2026-11-24T18:00:00Z", "duration_seconds": 5400 }
```

Report once when the game exits. `duration_seconds` must be between 0 and 7 days.
