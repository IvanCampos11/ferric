-- Game files kept in stores, content-addressed: every chunk and pack of a
-- manifest is one object `blobs/<first 2 hex>/<sha256>`, stored once per
-- store however many versions (or games) share it.
CREATE TABLE blobs (
    store      TEXT NOT NULL,
    hash       TEXT NOT NULL,
    size       INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (store, hash)
);

-- Which blobs each version needs, so unused ones can be cleaned up.
CREATE TABLE version_blobs (
    version_id TEXT NOT NULL REFERENCES game_versions(id) ON DELETE CASCADE,
    hash       TEXT NOT NULL,
    PRIMARY KEY (version_id, hash)
);
CREATE INDEX idx_version_blobs_hash ON version_blobs(hash);

-- Where a version's files are served from: NULL means its folder in the
-- library, otherwise the store holding its blobs.
ALTER TABLE game_versions ADD COLUMN content_store TEXT;
-- Why copying a version's files into its library's store last failed.
ALTER TABLE game_versions ADD COLUMN content_error TEXT;

-- Uploads now send a manifest and then only the chunks and packs the store
-- doesn't have yet. Uploads in progress under the old protocol are dropped
-- (clients start them again).
DROP TABLE upload_parts;
DROP TABLE uploads;

CREATE TABLE uploads (
    id             TEXT PRIMARY KEY,
    user_id        TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    client_id      TEXT REFERENCES clients(id) ON DELETE SET NULL,
    library_id     TEXT NOT NULL,
    -- Set when adding a version to an existing game; NULL creates a game.
    game_id        TEXT REFERENCES games(id) ON DELETE CASCADE,
    game_folder    TEXT NOT NULL,
    game_title     TEXT,
    version_name   TEXT NOT NULL,
    platform       TEXT NOT NULL,
    channel        TEXT NOT NULL,
    launch_command TEXT NOT NULL,
    setup_command  TEXT,
    make_current   INTEGER NOT NULL,
    -- Store the version's blobs go to.
    store          TEXT NOT NULL,
    total_size     INTEGER NOT NULL,
    file_count     INTEGER NOT NULL,
    created_at     TEXT NOT NULL,
    updated_at     TEXT NOT NULL,
    -- Last on purpose: it can be megabytes (see migration 0004).
    manifest_json  TEXT NOT NULL,
    UNIQUE (library_id, game_folder, version_name)
);

-- Every blob an upload needs, so cleanup never removes one an unfinished
-- upload relies on.
CREATE TABLE upload_blobs (
    upload_id TEXT NOT NULL REFERENCES uploads(id) ON DELETE CASCADE,
    hash      TEXT NOT NULL,
    size      INTEGER NOT NULL,
    PRIMARY KEY (upload_id, hash)
);
CREATE INDEX idx_upload_blobs_hash ON upload_blobs(hash);
