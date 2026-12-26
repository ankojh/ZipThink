-- Captured content gains two stages: `sent`, kept only when it differs from the
-- request, and `decision`. SQLite cannot widen a CHECK, so the table is rebuilt.
-- Dropping a table fires no delete trigger, so no row is noted as removed.
CREATE TABLE content_rebuilt (
    project_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    stage TEXT NOT NULL CHECK (stage IN ('request', 'sent', 'decision', 'response')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    owner_principal_id TEXT NOT NULL,
    redaction_rule TEXT NOT NULL CHECK (length(redaction_rule) <= 64),
    key_ref TEXT NOT NULL CHECK (length(key_ref) BETWEEN 1 AND 128),
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    nonce BLOB NOT NULL CHECK (length(nonce) = 24),
    sealed BLOB NOT NULL,
    PRIMARY KEY (project_id, run_id, stage, revision),
    FOREIGN KEY (project_id, run_id) REFERENCES runs (project_id, id)
) STRICT;

INSERT INTO content_rebuilt (
    project_id, run_id, stage, revision, owner_principal_id, redaction_rule,
    key_ref, created_at, expires_at, nonce, sealed
)
SELECT
    project_id, run_id, stage, revision, owner_principal_id, redaction_rule,
    key_ref, created_at, expires_at, nonce, sealed
FROM content;

DROP TABLE content;
ALTER TABLE content_rebuilt RENAME TO content;

CREATE INDEX content_by_expiry ON content (expires_at);

CREATE TRIGGER content_note_removed AFTER DELETE ON content BEGIN
    INSERT OR IGNORE INTO content_removed (project_id, run_id, stage)
    VALUES (OLD.project_id, OLD.run_id, OLD.stage);
END;

-- What was sent for a run: positions and fixed codes, never content.
CREATE TABLE run_changes (
    project_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    record TEXT NOT NULL CHECK (length(record) <= 262144),
    PRIMARY KEY (project_id, run_id),
    FOREIGN KEY (project_id, run_id) REFERENCES runs (project_id, id)
) STRICT;
