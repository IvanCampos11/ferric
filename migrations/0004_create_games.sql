CREATE TABLE IF NOT EXISTS games (
	id TEXT PRIMARY KEY,
	title TEXT NOT NULL,
	slug TEXT NOT NULL UNIQUE,
	description TEXT,
	created_by_user_id TEXT NOT NULL,
	created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
	updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
	archived_at TEXT,
	CHECK (length(id) > 0),
	CHECK (length(trim(title)) > 0),
	CHECK (length(slug) > 0),
	CHECK (instr(slug, ' ') = 0),
	FOREIGN KEY (created_by_user_id) REFERENCES users(id) ON DELETE RESTRICT
);

CREATE INDEX IF NOT EXISTS idx_games_created_by_user_id
	ON games(created_by_user_id);

CREATE INDEX IF NOT EXISTS idx_games_archived_at
	ON games(archived_at);
