-- The emergency bypass switch: one append-only row per change, apart from
-- traces. The row with the highest revision is the switch; none is off.

CREATE TABLE bypass_changes (
    project_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    reason_code TEXT NOT NULL CHECK (length(reason_code) BETWEEN 1 AND 64),
    principal_id TEXT NOT NULL,
    changed_at_unix_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, revision)
) STRICT;

CREATE TRIGGER bypass_changes_no_update BEFORE UPDATE ON bypass_changes
BEGIN SELECT RAISE(ABORT, 'bypass changes are append-only'); END;

CREATE TRIGGER bypass_changes_no_delete BEFORE DELETE ON bypass_changes
BEGIN SELECT RAISE(ABORT, 'bypass changes are append-only'); END;
