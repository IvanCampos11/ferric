-- Game versions uploaded by admins' desktop clients, while in progress.
-- Files are assembled under <library>/.ferric-uploads/<id>/ and moved into
-- the library when the upload is finished.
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
    total_size     INTEGER NOT NULL,
    part_size      INTEGER NOT NULL,
    file_count     INTEGER NOT NULL,
    created_at     TEXT NOT NULL,
    updated_at     TEXT NOT NULL,
    -- Last on purpose: it can be megabytes, and SQLite reads through a
    -- large value to reach any column stored after it.
    files_json     TEXT NOT NULL,
    UNIQUE (library_id, game_folder, version_name)
);

CREATE TABLE upload_parts (
    upload_id TEXT NOT NULL REFERENCES uploads(id) ON DELETE CASCADE,
    part      INTEGER NOT NULL,
    PRIMARY KEY (upload_id, part)
);
