-- Observed subscription and local allowance windows, and which attempts were
-- helper calls. Identifiers, numbers and fixed words only. An observation
-- grants no spend: nothing here is read by the ledger.

-- A correction is a new revision. The highest revision of a window is active.
CREATE TABLE allowance_windows (
    project_id TEXT NOT NULL CHECK (length(project_id) BETWEEN 1 AND 128),
    connection TEXT NOT NULL CHECK (length(connection) BETWEEN 1 AND 128),
    source_id TEXT NOT NULL CHECK (length(source_id) BETWEEN 1 AND 128),
    window_id TEXT NOT NULL CHECK (length(window_id) BETWEEN 1 AND 128),
    revision INTEGER NOT NULL CHECK (revision > 0),
    basis TEXT NOT NULL CHECK (basis IN ('subscription', 'local')),
    unit TEXT NOT NULL CHECK (length(unit) <= 32),
    -- Half open: `starts_at` is inside and `ends_at` is not.
    starts_at INTEGER NOT NULL,
    ends_at INTEGER NOT NULL CHECK (ends_at > starts_at),
    -- The accepted observation as JSON.
    body TEXT NOT NULL CHECK (length(body) <= 2048),
    principal_id TEXT NOT NULL,
    recorded_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, connection, source_id, window_id, revision)
) STRICT;

CREATE VIEW allowance_active AS
    SELECT a.* FROM allowance_windows a
    WHERE a.revision = (SELECT MAX(b.revision) FROM allowance_windows b
        WHERE b.project_id = a.project_id AND b.connection = a.connection
        AND b.source_id = a.source_id AND b.window_id = a.window_id);

CREATE TRIGGER allowance_windows_no_update BEFORE UPDATE ON allowance_windows
BEGIN SELECT RAISE(ABORT, 'allowance observations are append-only'); END;
CREATE TRIGGER allowance_windows_no_delete BEFORE DELETE ON allowance_windows
BEGIN SELECT RAISE(ABORT, 'allowance observations are append-only'); END;

-- Compressor and renderer attempts, whose charges are subtotalled apart.
CREATE TABLE helper_attempts (
    project_id TEXT NOT NULL,
    attempt_id TEXT NOT NULL,
    PRIMARY KEY (project_id, attempt_id),
    FOREIGN KEY (project_id, attempt_id) REFERENCES attempts (project_id, id)
) STRICT;
