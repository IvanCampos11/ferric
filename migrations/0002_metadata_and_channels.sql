-- Game metadata (fetched from PCGamingWiki / Steam or entered by hand).
-- 1 once a person picked the title; otherwise lookups may replace it.
ALTER TABLE games ADD COLUMN title_is_custom INTEGER NOT NULL DEFAULT 0;
ALTER TABLE games ADD COLUMN developers TEXT;
ALTER TABLE games ADD COLUMN publishers TEXT;
ALTER TABLE games ADD COLUMN genres TEXT;
ALTER TABLE games ADD COLUMN release_date TEXT;
ALTER TABLE games ADD COLUMN steam_app_id INTEGER;
ALTER TABLE games ADD COLUMN pcgamingwiki_page TEXT;
-- Asset file names (sha256.ext) under <data_dir>/assets.
ALTER TABLE games ADD COLUMN cover_image TEXT;
ALTER TABLE games ADD COLUMN banner_image TEXT;
-- JSON array of {"platform": "...", "path": "..."}.
ALTER TABLE games ADD COLUMN save_locations_json TEXT;
ALTER TABLE games ADD COLUMN metadata_status TEXT NOT NULL DEFAULT 'none'
    CHECK (metadata_status IN ('none', 'pending', 'done', 'not_found', 'failed'));
ALTER TABLE games ADD COLUMN metadata_error TEXT;
ALTER TABLE games ADD COLUMN metadata_fetched_at TEXT;

-- Release channels and the "current" version clients should install/update to.
ALTER TABLE game_versions ADD COLUMN channel TEXT NOT NULL DEFAULT 'stable'
    CHECK (channel IN ('stable', 'beta'));
ALTER TABLE game_versions ADD COLUMN is_current INTEGER NOT NULL DEFAULT 0;
ALTER TABLE game_versions ADD COLUMN promote_when_ready INTEGER NOT NULL DEFAULT 0;

-- Existing installs: the newest ready version per game/platform becomes current.
UPDATE game_versions SET is_current = 1 WHERE id IN (
    SELECT v.id FROM game_versions v
    WHERE v.manifest_status = 'ready'
      AND v.created_at = (
          SELECT MAX(w.created_at) FROM game_versions w
          WHERE w.game_id = v.game_id AND w.platform = v.platform
            AND w.manifest_status = 'ready')
    GROUP BY v.game_id, v.platform
);

CREATE UNIQUE INDEX idx_game_versions_one_current
    ON game_versions(game_id, platform, channel) WHERE is_current = 1;
