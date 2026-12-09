-- Small key/value facts about the server itself, e.g. the version that last
-- opened this database (used to back up before an upgrade migrates it).
CREATE TABLE server_meta (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);
