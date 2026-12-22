-- Files of deleted cloud save snapshots (pruned past saves.keep, deleted by
-- the player, or removed together with their game or player) are kept for a
-- while before the cleanup deletes them, so restoring a recent database
-- backup still finds them. Files that neither a snapshot nor this table
-- knows about are never deleted automatically.
CREATE TABLE deleted_save_objects (
    id         TEXT PRIMARY KEY,
    storage    TEXT NOT NULL,
    -- Set by SQLite (UTC, ISO 8601), compared with strftime() only.
    deleted_at TEXT NOT NULL
);
CREATE INDEX idx_deleted_save_objects_at ON deleted_save_objects(deleted_at);

-- Also fires for rows removed by ON DELETE CASCADE (a game or user deleted).
CREATE TRIGGER save_snapshots_remember_deleted AFTER DELETE ON save_snapshots
BEGIN
    INSERT OR REPLACE INTO deleted_save_objects (id, storage, deleted_at)
    VALUES (old.id, old.storage, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;
