-- Deleted games and users go to a trash first (Admin > Trash). The row stays,
-- hidden from players, together with its versions, saves and play history, so
-- restoring brings everything back. The cleanup removes it for good once it
-- has been in the trash for [trash] keep_days.
ALTER TABLE games ADD COLUMN deleted_at TEXT;
-- The admin asked to delete the game's files too: done when the game is
-- removed for good, or by moving the folder aside right away (trash_dir).
ALTER TABLE games ADD COLUMN deleted_files INTEGER NOT NULL DEFAULT 0;
-- Where the game folder was moved to, relative to the library's
-- .ferric-trash folder (same filesystem, so it is a rename).
ALTER TABLE games ADD COLUMN trash_dir TEXT;
ALTER TABLE users ADD COLUMN deleted_at TEXT;

CREATE INDEX games_deleted ON games (deleted_at) WHERE deleted_at IS NOT NULL;
