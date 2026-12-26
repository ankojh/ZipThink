-- What a comparison job holds still, and what each cell sent and saw. Also run
-- in memory after 0006, so it refers to no other table. No row holds content.
CREATE TABLE job_controls (
    job_id TEXT PRIMARY KEY REFERENCES jobs (id) ON DELETE CASCADE,
    model TEXT NOT NULL,
    cheap_model TEXT,
    effort TEXT CHECK (effort IN ('low', 'medium', 'high', 'xhigh', 'max')),
    max_output_tokens INTEGER NOT NULL,
    brevity_version TEXT NOT NULL,
    order_version TEXT NOT NULL
) STRICT;

CREATE TABLE job_trials (
    job_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    variant_group TEXT NOT NULL CHECK (variant_group IN ('compression', 'model_change')),
    spec_digest TEXT NOT NULL,
    case_digest TEXT NOT NULL,
    model TEXT NOT NULL,
    -- JSON arrays: declared tool names, and where the request differs.
    tools TEXT NOT NULL,
    differences TEXT NOT NULL,
    observed_model TEXT,
    observed_cache TEXT NOT NULL DEFAULT 'unknown'
        CHECK (observed_cache IN ('cold', 'warm', 'unknown')),
    stop TEXT,
    PRIMARY KEY (job_id, ordinal),
    FOREIGN KEY (job_id, ordinal) REFERENCES job_cells (job_id, ordinal) ON DELETE CASCADE
) STRICT;
