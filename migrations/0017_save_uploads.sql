-- Resumable uploads of cloud save snapshots. A client declares a snapshot's
-- size and SHA-256, sends it in pieces (appended to
-- <data_dir>/tmp/save-uploads/<id>.part), then finishes it into a snapshot
-- with the same checks as a single upload. Idle uploads expire.
CREATE TABLE save_uploads (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    client_id   TEXT NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    game_id     TEXT NOT NULL REFERENCES games(id) ON DELETE CASCADE,
    platform    TEXT NOT NULL,
    -- The snapshot the client had synced before (NULL if none).
    parent_id   TEXT,
    -- Replace the cloud version even if it isn't parent_id.
    forced      INTEGER NOT NULL DEFAULT 0,
    size        INTEGER NOT NULL,
    sha256      TEXT NOT NULL,
    -- Bytes stored so far; the next piece starts here.
    received    INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
-- One upload at a time per device and game: starting another replaces it.
CREATE UNIQUE INDEX idx_save_uploads_client_game ON save_uploads(client_id, game_id);
CREATE INDEX idx_save_uploads_updated ON save_uploads(updated_at);
