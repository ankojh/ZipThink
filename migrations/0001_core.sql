-- Metadata only: no prompt, body, header or free text belongs in any table.
-- Times are UTC milliseconds since the Unix epoch.

CREATE TABLE projects (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) BETWEEN 1 AND 128),
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE sessions (
    project_id TEXT NOT NULL REFERENCES projects (id),
    id TEXT NOT NULL CHECK (length(id) BETWEEN 1 AND 128),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, id)
) STRICT;

CREATE TABLE tasks (
    project_id TEXT NOT NULL REFERENCES projects (id),
    id TEXT NOT NULL CHECK (length(id) BETWEEN 1 AND 128),
    session_id TEXT,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, id),
    FOREIGN KEY (project_id, session_id) REFERENCES sessions (project_id, id)
) STRICT;

CREATE TABLE runs (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL CHECK (length(id) BETWEEN 1 AND 128),
    task_id TEXT NOT NULL,
    session_id TEXT,
    principal_id TEXT NOT NULL CHECK (length(principal_id) BETWEEN 1 AND 128),
    trace_id TEXT NOT NULL CHECK (length(trace_id) BETWEEN 1 AND 128),
    endpoint TEXT NOT NULL CHECK (length(endpoint) BETWEEN 1 AND 128),
    -- SHA-256 digests. The client's key and request are never stored.
    idempotency_key BLOB CHECK (length(idempotency_key) = 32),
    fingerprint BLOB NOT NULL CHECK (length(fingerprint) = 32),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, id),
    FOREIGN KEY (project_id, task_id) REFERENCES tasks (project_id, id),
    FOREIGN KEY (project_id, session_id) REFERENCES sessions (project_id, id)
) STRICT;

CREATE UNIQUE INDEX runs_idempotency
    ON runs (project_id, principal_id, endpoint, idempotency_key)
    WHERE idempotency_key IS NOT NULL;

CREATE TABLE attempts (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL CHECK (length(id) BETWEEN 1 AND 128),
    run_id TEXT NOT NULL,
    state TEXT NOT NULL
        CHECK (state IN ('reserved', 'dispatch_intent', 'completed', 'unresolved')),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    dispatched_at INTEGER,
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, run_id, id),
    FOREIGN KEY (project_id, run_id) REFERENCES runs (project_id, id)
) STRICT;

CREATE TABLE events (
    project_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    seq INTEGER NOT NULL CHECK (seq > 0),
    version TEXT NOT NULL CHECK (length(version) BETWEEN 1 AND 16),
    attempt_id TEXT,
    at_unix_ms INTEGER NOT NULL,
    stage TEXT NOT NULL CHECK (length(stage) <= 32),
    kind TEXT NOT NULL CHECK (length(kind) <= 32),
    reason_code TEXT CHECK (length(reason_code) <= 128),
    delivery TEXT CHECK (length(delivery) <= 32),
    -- Token counters as JSON.
    usage TEXT CHECK (length(usage) <= 1024),
    PRIMARY KEY (project_id, run_id, seq),
    FOREIGN KEY (project_id, run_id) REFERENCES runs (project_id, id),
    FOREIGN KEY (project_id, run_id, attempt_id) REFERENCES attempts (project_id, run_id, id)
) STRICT;

CREATE INDEX sessions_by_time ON sessions (project_id, created_at DESC, id DESC);
CREATE INDEX tasks_by_time ON tasks (project_id, created_at DESC, id DESC);
CREATE INDEX runs_by_time ON runs (project_id, created_at DESC, id DESC);
CREATE INDEX runs_by_task ON runs (project_id, task_id);
CREATE INDEX attempts_by_time ON attempts (project_id, created_at DESC, id DESC);
CREATE INDEX attempts_unresolved ON attempts (project_id, created_at DESC, id DESC)
    WHERE state = 'unresolved';
CREATE INDEX attempts_in_flight ON attempts (state) WHERE state = 'dispatch_intent';
