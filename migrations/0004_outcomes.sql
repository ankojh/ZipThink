-- Task outcomes, the route chosen for a run, and a note of captured content that
-- cleanup removed. Identifiers, hashes and fixed words only.

-- A correction is a new revision. The latest revision of each kind is active.
CREATE TABLE task_outcomes (
    project_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0),
    kind TEXT NOT NULL CHECK (kind IN ('caller', 'evaluator')),
    result TEXT NOT NULL CHECK (result IN ('succeeded', 'failed', 'unknown')),
    source TEXT NOT NULL CHECK (length(source) BETWEEN 1 AND 128),
    evidence TEXT NOT NULL CHECK (length(evidence) BETWEEN 1 AND 128),
    principal_id TEXT NOT NULL,
    idempotency_key BLOB NOT NULL CHECK (length(idempotency_key) = 32),
    fingerprint BLOB NOT NULL CHECK (length(fingerprint) = 32),
    recorded_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, task_id, revision),
    UNIQUE (project_id, principal_id, idempotency_key),
    FOREIGN KEY (project_id, task_id) REFERENCES tasks (project_id, id)
) STRICT;

CREATE TRIGGER task_outcomes_no_update BEFORE UPDATE ON task_outcomes
BEGIN SELECT RAISE(ABORT, 'outcomes are append-only'); END;
CREATE TRIGGER task_outcomes_no_delete BEFORE DELETE ON task_outcomes
BEGIN SELECT RAISE(ABORT, 'outcomes are append-only'); END;

CREATE TABLE run_routes (
    project_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    model TEXT NOT NULL CHECK (length(model) BETWEEN 1 AND 200),
    policy_revision TEXT NOT NULL CHECK (length(policy_revision) BETWEEN 1 AND 128),
    policy_mode TEXT NOT NULL CHECK (length(policy_mode) BETWEEN 1 AND 32),
    PRIMARY KEY (project_id, run_id),
    FOREIGN KEY (project_id, run_id) REFERENCES runs (project_id, id)
) STRICT;

-- Tells expired content from content that was never captured, once cleanup has
-- removed the ciphertext.
CREATE TABLE content_removed (
    project_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    stage TEXT NOT NULL,
    PRIMARY KEY (project_id, run_id, stage)
) STRICT;

CREATE TRIGGER content_note_removed AFTER DELETE ON content
BEGIN
    INSERT OR IGNORE INTO content_removed (project_id, run_id, stage)
    VALUES (OLD.project_id, OLD.run_id, OLD.stage);
END;

CREATE INDEX tasks_by_session ON tasks (project_id, session_id);
