-- Problem reports from desktop clients: a game that closed right after
-- starting, a failed install or save sync, an app crash. Reports with the
-- same kind and cause share a group, which is what admins look at and mark
-- resolved. Old reports are pruned after `reports.keep_days`; a group goes
-- with its last report.
CREATE TABLE problem_groups (
    id            TEXT PRIMARY KEY,
    -- Hash of the kind and the cause (hint id or normalised error line).
    signature     TEXT NOT NULL UNIQUE,
    kind          TEXT NOT NULL,
    hint          TEXT,
    -- One line shown in the list: the client's summary or the error line.
    headline      TEXT NOT NULL,
    first_seen_at TEXT NOT NULL,
    last_seen_at  TEXT NOT NULL,
    resolved_at   TEXT
);
CREATE INDEX idx_problem_groups_last_seen ON problem_groups(last_seen_at);

CREATE TABLE problem_reports (
    id               TEXT PRIMARY KEY,
    group_id         TEXT NOT NULL REFERENCES problem_groups(id) ON DELETE CASCADE,
    user_id          TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    client_id        TEXT NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    -- Chosen by the client, so a resent report is stored once.
    client_report_id TEXT NOT NULL,
    -- No foreign keys: a report outlives a deleted game or version.
    game_id          TEXT,
    version_id       TEXT,
    -- Times the client saw it before sending (repeats are joined).
    occurrences      INTEGER NOT NULL DEFAULT 1,
    exit_code        INTEGER,
    signal           TEXT,
    runtime_seconds  REAL,
    runner           TEXT,
    runner_version   TEXT,
    os               TEXT,
    kernel           TEXT,
    app_version      TEXT,
    summary          TEXT,
    error_line       TEXT,
    game_log         TEXT,
    app_log          TEXT,
    occurred_at      TEXT NOT NULL,
    received_at      TEXT NOT NULL
);
CREATE UNIQUE INDEX idx_problem_reports_client_report
    ON problem_reports(client_id, client_report_id);
CREATE INDEX idx_problem_reports_group ON problem_reports(group_id, received_at);
CREATE INDEX idx_problem_reports_received ON problem_reports(received_at);
