CREATE TABLE IF NOT EXISTS app_metadata (
	id INTEGER PRIMARY KEY CHECK (id = 1),
	schema_version TEXT NOT NULL,
	created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

INSERT INTO app_metadata (id, schema_version)
VALUES (1, '0001_initial_schema')
ON CONFLICT(id) DO NOTHING;
