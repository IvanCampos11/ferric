-- Each player's favourites and custom collections, synced by desktop clients.
-- Collection ids are chosen by the client (favourites is always
-- 'favourites'), so a write can be sent again safely. A deleted collection
-- stays as a marker (deleted_at), so a device that was offline can't bring
-- it back.
CREATE TABLE collections (
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    id         TEXT NOT NULL,
    name       TEXT NOT NULL,
    created_at TEXT NOT NULL,
    deleted_at TEXT,
    PRIMARY KEY (user_id, id)
);

-- Games stay listed while they are archived or in the trash (hidden from the
-- player) and go when the game is removed for good.
CREATE TABLE collection_games (
    user_id       TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    game_id       TEXT NOT NULL REFERENCES games(id) ON DELETE CASCADE,
    added_at      TEXT NOT NULL,
    PRIMARY KEY (user_id, collection_id, game_id),
    FOREIGN KEY (user_id, collection_id)
        REFERENCES collections(user_id, id) ON DELETE CASCADE
);
CREATE INDEX idx_collection_games_game ON collection_games(game_id);
