CREATE TABLE IF NOT EXISTS users (
	id TEXT PRIMARY KEY,
	username TEXT NOT NULL UNIQUE,
	display_name TEXT NOT NULL,
	password_hash TEXT NOT NULL,
	created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
	disabled_at TEXT,
	CHECK (length(id) > 0),
	CHECK (length(username) > 0),
	CHECK (length(display_name) > 0),
	CHECK (length(password_hash) > 0)
);