-- All timestamps are written by the application as UTC and compared as text,
-- so never use CURRENT_TIMESTAMP defaults (its format differs).

CREATE TABLE users (
    id            TEXT PRIMARY KEY,
    username      TEXT NOT NULL UNIQUE COLLATE NOCASE,
    display_name  TEXT NOT NULL,
    password_hash TEXT NOT NULL,
    is_admin      INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT NOT NULL,
    disabled_at   TEXT
);

-- Browser sessions. Only the SHA-256 of the cookie value is stored.
CREATE TABLE sessions (
    token_hash TEXT PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);
CREATE INDEX idx_sessions_user_id ON sessions(user_id);

CREATE TABLE invites (
    id                 TEXT PRIMARY KEY,
    token_hash         TEXT NOT NULL UNIQUE,
    is_admin           INTEGER NOT NULL DEFAULT 0,
    created_by_user_id TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at         TEXT NOT NULL,
    expires_at         TEXT NOT NULL,
    used_at            TEXT,
    used_by_user_id    TEXT REFERENCES users(id) ON DELETE SET NULL
);

-- A game is one folder inside a configured library directory.
CREATE TABLE games (
    id          TEXT PRIMARY KEY,
    slug        TEXT NOT NULL UNIQUE,
    title       TEXT NOT NULL CHECK (length(trim(title)) > 0),
    description TEXT,
    library_id  TEXT NOT NULL,
    folder      TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    archived_at TEXT,
    UNIQUE (library_id, folder)
);

-- A version is one sub-folder of a game folder.
CREATE TABLE game_versions (
    id              TEXT PRIMARY KEY,
    game_id         TEXT NOT NULL REFERENCES games(id) ON DELETE CASCADE,
    name            TEXT NOT NULL,
    platform        TEXT NOT NULL CHECK (platform IN ('windows', 'linux', 'macos')),
    launch_command  TEXT NOT NULL,
    setup_command   TEXT,
    manifest_status TEXT NOT NULL DEFAULT 'pending'
                    CHECK (manifest_status IN ('pending', 'ready', 'failed')),
    manifest_error  TEXT,
    manifest_json   TEXT,
    total_size      INTEGER,
    created_at      TEXT NOT NULL,
    UNIQUE (game_id, name)
);
CREATE INDEX idx_game_versions_status ON game_versions(manifest_status);

-- Desktop clients paired to a user account. Only the token hash is stored.
CREATE TABLE clients (
    id           TEXT PRIMARY KEY,
    user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    platform     TEXT NOT NULL,
    token_hash   TEXT NOT NULL UNIQUE,
    created_at   TEXT NOT NULL,
    last_seen_at TEXT,
    revoked_at   TEXT
);
CREATE INDEX idx_clients_user_id ON clients(user_id);

-- Pending device-pairing requests (short-lived).
CREATE TABLE client_auth_requests (
    id                  TEXT PRIMARY KEY,
    user_code           TEXT NOT NULL UNIQUE,
    poll_token_hash     TEXT NOT NULL UNIQUE,
    client_name         TEXT NOT NULL,
    platform            TEXT NOT NULL,
    created_at          TEXT NOT NULL,
    expires_at          TEXT NOT NULL,
    approved_by_user_id TEXT REFERENCES users(id) ON DELETE CASCADE,
    approved_at         TEXT
);

CREATE TABLE play_sessions (
    id               TEXT PRIMARY KEY,
    user_id          TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    game_id          TEXT NOT NULL REFERENCES games(id) ON DELETE CASCADE,
    client_id        TEXT REFERENCES clients(id) ON DELETE SET NULL,
    started_at       TEXT NOT NULL,
    duration_seconds INTEGER NOT NULL CHECK (duration_seconds >= 0)
);
CREATE INDEX idx_play_sessions_user_game ON play_sessions(user_id, game_id);
