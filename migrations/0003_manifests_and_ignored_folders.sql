-- Manifests move to their own table. A 60k-file manifest is ~10 MB of JSON,
-- and SQLite has to walk through a large value to read any column stored
-- after it, so keeping it inside game_versions made every version lookup
-- slow. `build` identifies one indexing run, so parsed manifests can be
-- cached in memory and a re-index is never served from a stale copy.
CREATE TABLE version_manifests (
    version_id TEXT PRIMARY KEY REFERENCES game_versions(id) ON DELETE CASCADE,
    build      TEXT NOT NULL,
    json       TEXT NOT NULL
);
INSERT INTO version_manifests (version_id, build, json)
    SELECT id, lower(hex(randomblob(8))), manifest_json
    FROM game_versions WHERE manifest_json IS NOT NULL;
ALTER TABLE game_versions DROP COLUMN manifest_json;

-- Folders an admin deleted from Ferric but kept on disk. Auto-import skips
-- them; importing one by hand removes it from this list.
-- `version` is '' for a whole game folder, else a version folder inside it.
CREATE TABLE ignored_folders (
    library_id TEXT NOT NULL,
    folder     TEXT NOT NULL,
    version    TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    PRIMARY KEY (library_id, folder, version)
);
