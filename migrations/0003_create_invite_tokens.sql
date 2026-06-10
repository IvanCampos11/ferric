CREATE TABLE IF NOT EXISTS invite_tokens (
	id TEXT PRIMARY KEY,
	token_hash TEXT NOT NULL UNIQUE,
	created_by_user_id TEXT,
	created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
	expires_at TEXT,
	used_at TEXT,
	used_by_user_id TEXT,
	CHECK (length(id) > 0),
	CHECK (length(token_hash) > 0),
	FOREIGN KEY (created_by_user_id) REFERENCES users(id) ON DELETE SET NULL,
	FOREIGN KEY (used_by_user_id) REFERENCES users(id) ON DELETE SET NULL
);

CREATE INDEX IF NOT EXISTS idx_invite_tokens_created_by_user_id
	ON invite_tokens(created_by_user_id);

CREATE INDEX IF NOT EXISTS idx_invite_tokens_used_by_user_id
	ON invite_tokens(used_by_user_id);
