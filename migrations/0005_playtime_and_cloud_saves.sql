-- Clients send a random id with each play session, so a report that is
-- retried after a timeout is only counted once.
ALTER TABLE play_sessions ADD COLUMN client_session_id TEXT;
CREATE UNIQUE INDEX idx_play_sessions_client_session
    ON play_sessions(user_id, client_session_id) WHERE client_session_id IS NOT NULL;
CREATE INDEX idx_play_sessions_game ON play_sessions(game_id);

-- Save locations typed in by an admin are never replaced by metadata lookups.
ALTER TABLE games ADD COLUMN save_locations_custom INTEGER NOT NULL DEFAULT 0;

-- Cloud saves: each snapshot is one zip uploaded by a client, stored as
-- <data_dir>/saves/<id>.zip. The newest snapshot (highest seq) for a user
-- and game is the "cloud" version that clients sync against.
CREATE TABLE save_snapshots (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    id          TEXT NOT NULL UNIQUE,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    game_id     TEXT NOT NULL REFERENCES games(id) ON DELETE CASCADE,
    -- The snapshot the uploading client had synced before (NULL if none).
    parent_id   TEXT,
    client_id   TEXT REFERENCES clients(id) ON DELETE SET NULL,
    device_name TEXT NOT NULL,
    platform    TEXT NOT NULL,
    size        INTEGER NOT NULL,
    sha256      TEXT NOT NULL,
    created_at  TEXT NOT NULL
);
CREATE INDEX idx_save_snapshots_owner ON save_snapshots(user_id, game_id, seq);
