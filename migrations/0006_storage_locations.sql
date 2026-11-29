-- Which store holds each save snapshot (a [[storage]] id, or 'local' for the
-- data directory), so changing [saves] storage never strands old snapshots.
ALTER TABLE save_snapshots ADD COLUMN storage TEXT NOT NULL DEFAULT 'local';
