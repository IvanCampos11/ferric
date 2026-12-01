-- S3 stores added on the admin page (local folder stores stay in
-- ferric.toml). The secret key is encrypted with <data_dir>/secret.key.
CREATE TABLE storage_backends (
    id                   TEXT PRIMARY KEY,
    bucket               TEXT NOT NULL,
    region               TEXT,
    endpoint             TEXT,
    prefix               TEXT,
    access_key_id        TEXT,
    secret_encrypted     TEXT,
    virtual_hosted_style INTEGER NOT NULL DEFAULT 0,
    allow_http           INTEGER NOT NULL DEFAULT 0,
    redirect_downloads   INTEGER NOT NULL DEFAULT 1,
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL
);

-- Choices made on the admin page that override ferric.toml, e.g.
-- 'saves.storage' or 'library.main.storage' ('' = served from folders).
CREATE TABLE settings (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
