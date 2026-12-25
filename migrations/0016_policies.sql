-- Workload policies: immutable revisions of a document, an append-only audit
-- of activations, and apart from it the pointer to what is active.

CREATE TABLE policy_revisions (
    project_id TEXT NOT NULL,
    policy_id TEXT NOT NULL CHECK (length(policy_id) BETWEEN 1 AND 64),
    revision TEXT NOT NULL,
    document TEXT NOT NULL,
    parent TEXT,
    principal_id TEXT NOT NULL,
    reason_code TEXT NOT NULL CHECK (length(reason_code) BETWEEN 1 AND 64),
    created_at_unix_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, policy_id, revision)
) STRICT;

CREATE TRIGGER policy_revisions_no_update BEFORE UPDATE ON policy_revisions
BEGIN SELECT RAISE(ABORT, 'policy revisions are immutable'); END;

CREATE TRIGGER policy_revisions_no_delete BEFORE DELETE ON policy_revisions
BEGIN SELECT RAISE(ABORT, 'policy revisions are immutable'); END;

CREATE TABLE policy_events (
    project_id TEXT NOT NULL,
    policy_id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    audit_id TEXT NOT NULL UNIQUE,
    action TEXT NOT NULL CHECK (action IN ('activate', 'rollback')),
    revision TEXT NOT NULL,
    previous TEXT,
    -- The revision a run records: the document under the installation policy.
    effective_revision TEXT NOT NULL,
    evidence_id TEXT,
    principal_id TEXT NOT NULL,
    reason_code TEXT NOT NULL CHECK (length(reason_code) BETWEEN 1 AND 64),
    at_unix_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, policy_id, sequence),
    FOREIGN KEY (project_id, policy_id, revision)
        REFERENCES policy_revisions (project_id, policy_id, revision)
) STRICT;

CREATE TRIGGER policy_events_no_update BEFORE UPDATE ON policy_events
BEGIN SELECT RAISE(ABORT, 'policy events are append-only'); END;

CREATE TRIGGER policy_events_no_delete BEFORE DELETE ON policy_events
BEGIN SELECT RAISE(ABORT, 'policy events are append-only'); END;

CREATE TABLE policy_active (
    project_id TEXT NOT NULL,
    policy_id TEXT NOT NULL,
    revision TEXT NOT NULL,
    audit_id TEXT NOT NULL,
    PRIMARY KEY (project_id, policy_id),
    FOREIGN KEY (project_id, policy_id, revision)
        REFERENCES policy_revisions (project_id, policy_id, revision)
) STRICT;
