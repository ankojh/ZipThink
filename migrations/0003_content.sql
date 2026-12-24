-- Opt-in captured content. The only payload column is `sealed`, which is
-- encrypted with a key that is never stored here. Times are UTC milliseconds.

CREATE TABLE content (
    project_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    stage TEXT NOT NULL CHECK (stage IN ('request', 'response')),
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

CREATE INDEX content_by_expiry ON content (expires_at);

CREATE TABLE content_grants (
    project_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    stage TEXT NOT NULL,
    revision INTEGER NOT NULL,
    principal_id TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, run_id, stage, revision, principal_id)
) STRICT;

-- Proves that a key reference still names the key that sealed its items.
CREATE TABLE content_keys (
    key_ref TEXT NOT NULL PRIMARY KEY,
    nonce BLOB NOT NULL CHECK (length(nonce) = 24),
    sealed BLOB NOT NULL
) STRICT;

-- No foreign key: a revocation also applies to a run a restored copy lacks.
CREATE TABLE content_revocations (
    project_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    revoked_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, run_id)
) STRICT;

-- The revocation list outside the database that this database belongs to.
CREATE TABLE content_list (
    one INTEGER NOT NULL PRIMARY KEY CHECK (one = 1),
    list_id TEXT NOT NULL CHECK (length(list_id) = 32)
) STRICT;

-- Objects built from a run's content, such as diffs or search records.
CREATE TABLE content_derived (
    project_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('diff', 'search_record', 'export', 'cached_view')),
    ref TEXT NOT NULL CHECK (length(ref) BETWEEN 1 AND 128),
    version INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, run_id, kind, ref)
) STRICT;

CREATE INDEX content_derived_by_expiry ON content_derived (expires_at);

-- Cleanup still to do. A row is removed once its object is gone.
CREATE TABLE content_purges (
    id INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    kind TEXT NOT NULL
        CHECK (kind IN ('ciphertext', 'diff', 'search_record', 'export', 'cached_view')),
    ref TEXT NOT NULL,
    version INTEGER NOT NULL,
    failures INTEGER NOT NULL DEFAULT 0,
    UNIQUE (project_id, run_id, kind, ref, version)
) STRICT;

CREATE INDEX runs_by_trace ON runs (project_id, trace_id);
