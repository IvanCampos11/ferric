-- Games players ask for on the web pages. Admins mark a request added or
-- declined, or delete it. Requests go with their account: hidden while the
-- user is in the trash, removed with them.
CREATE TABLE game_requests (
    id         TEXT PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title      TEXT NOT NULL,
    note       TEXT,
    status     TEXT NOT NULL DEFAULT 'open'
                   CHECK (status IN ('open', 'added', 'declined')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_game_requests_user ON game_requests(user_id, status);
CREATE INDEX idx_game_requests_status ON game_requests(status, created_at);
