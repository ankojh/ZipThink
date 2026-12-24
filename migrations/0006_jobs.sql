-- Scheduled comparison jobs. Also run on its own in memory when nothing is
-- stored, so it refers to no other table. No row holds content.
CREATE TABLE jobs (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    submission_key BLOB NOT NULL CHECK (length(submission_key) = 32),
    input_digest BLOB NOT NULL CHECK (length(input_digest) = 32),
    suite_digest TEXT NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('offline', 'paid')),
    seed INTEGER NOT NULL,
    repeats INTEGER NOT NULL CHECK (repeats > 0),
    cap INTEGER,
    price_revision TEXT,
    state TEXT NOT NULL
        CHECK (state IN ('queued', 'running', 'cancelling', 'completed', 'cancelled')),
    last_seq INTEGER NOT NULL DEFAULT 0,
    created_at_unix_ms INTEGER NOT NULL,
    UNIQUE (project_id, submission_key),
    CHECK (mode = 'offline' OR (cap IS NOT NULL AND price_revision IS NOT NULL))
) STRICT;

CREATE TABLE job_cells (
    job_id TEXT NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    case_id TEXT NOT NULL,
    variant_id TEXT NOT NULL,
    repeat INTEGER NOT NULL,
    cache_stratum TEXT NOT NULL CHECK (cache_stratum IN ('cold', 'warm')),
    state TEXT NOT NULL CHECK (state IN
        ('queued', 'leased', 'sent', 'completed', 'failed', 'unresolved', 'cancelled')),
    -- Grows at every claim. A write by an older holder changes nothing.
    generation INTEGER NOT NULL DEFAULT 0,
    lease_expires_unix_ms INTEGER,
    reason TEXT,
    PRIMARY KEY (job_id, ordinal),
    UNIQUE (job_id, case_id, variant_id, repeat, cache_stratum)
) STRICT;

CREATE INDEX job_cells_by_state ON job_cells (state, job_id);

-- The ledger attempts a cell dispatched, written with the dispatch intent.
CREATE TABLE job_attempts (
    job_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    attempt_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    PRIMARY KEY (job_id, ordinal, attempt_id),
    FOREIGN KEY (job_id, ordinal) REFERENCES job_cells (job_id, ordinal) ON DELETE CASCADE
) STRICT;

CREATE TABLE job_events (
    job_id TEXT NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    cell INTEGER,
    at_unix_ms INTEGER NOT NULL,
    PRIMARY KEY (job_id, seq)
) STRICT;
