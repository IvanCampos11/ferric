-- Problems found by the integrity check (rewritten by every run).
CREATE TABLE integrity_issues (
    kind     TEXT NOT NULL,  -- 'version', 'blob', 'snapshot' or 'artwork'
    target   TEXT NOT NULL,  -- version id, '<store>/<sha256>', snapshot id, asset name
    title    TEXT NOT NULL,  -- what it is, for people
    detail   TEXT NOT NULL,  -- what's wrong
    found_at TEXT NOT NULL,
    PRIMARY KEY (kind, target)
);

-- Damaged things are hidden from players until fixed (a re-index, a new
-- upload, or a later check finding them fine again).
ALTER TABLE game_versions ADD COLUMN damaged INTEGER NOT NULL DEFAULT 0;
ALTER TABLE save_snapshots ADD COLUMN damaged INTEGER NOT NULL DEFAULT 0;
