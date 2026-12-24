-- Sources kept for later turns of a session. The only payload column is
-- `sealed`, encrypted like captured content. Handles are kept as digests.
-- Times are UTC milliseconds.

CREATE TABLE retained_sources (
    handle_digest TEXT NOT NULL PRIMARY KEY CHECK (length(handle_digest) = 64),
    project_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    source_id TEXT NOT NULL CHECK (length(source_id) BETWEEN 1 AND 256),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    ranges TEXT NOT NULL,
    destinations TEXT NOT NULL,
    length INTEGER NOT NULL CHECK (length >= 0),
    key_ref TEXT NOT NULL CHECK (length(key_ref) BETWEEN 1 AND 128),
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    nonce BLOB NOT NULL CHECK (length(nonce) = 24),
    sealed BLOB NOT NULL,
    FOREIGN KEY (project_id, run_id) REFERENCES runs (project_id, id)
) STRICT;

CREATE INDEX retained_sources_by_run ON retained_sources (project_id, run_id);
CREATE INDEX retained_sources_by_expiry ON retained_sources (expires_at);
