-- Re-indexing a ready version keeps it downloadable until the new manifest
-- is stored. Every re-index request bumps the generation; a manifest built
-- for an older generation is thrown away (a newer build is queued).
ALTER TABLE game_versions ADD COLUMN index_generation INTEGER NOT NULL DEFAULT 0;
ALTER TABLE game_versions ADD COLUMN reindexing INTEGER NOT NULL DEFAULT 0;
