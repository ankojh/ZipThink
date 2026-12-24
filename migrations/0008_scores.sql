-- Scores and blind reviews of comparison trials. Also run in memory with the job
-- tables, so it refers only to them. No row holds content: `run_id` names the
-- run whose encrypted capture holds the answer, when there is one.
CREATE TABLE trial_scores (
    job_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    stage TEXT NOT NULL CHECK (stage IN ('decision', 'final_output')),
    -- The deterministic ScoreV1.
    score TEXT NOT NULL,
    run_id TEXT,
    agrees_with_direct INTEGER CHECK (agrees_with_direct IN (0, 1)),
    -- The judge's ScoreV1, kept apart from what code and people decided.
    judge TEXT,
    judge_revision TEXT,
    PRIMARY KEY (job_id, ordinal, stage),
    FOREIGN KEY (job_id, ordinal) REFERENCES job_cells (job_id, ordinal) ON DELETE CASCADE
) STRICT;

-- One reviewer's place on one score. `id` is random and says nothing about it.
CREATE TABLE review_assignments (
    id TEXT PRIMARY KEY,
    job_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    stage TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    adjudicator INTEGER NOT NULL CHECK (adjudicator IN (0, 1)),
    -- Seeded per reviewer, so each sees an independent order.
    order_key BLOB NOT NULL,
    -- 0 until the first review; grows with each revision.
    version INTEGER NOT NULL DEFAULT 0,
    -- Check IDs and pass, fail or inconclusive.
    labels TEXT,
    UNIQUE (job_id, ordinal, stage, principal_id),
    FOREIGN KEY (job_id, ordinal, stage)
        REFERENCES trial_scores (job_id, ordinal, stage) ON DELETE CASCADE
) STRICT;

-- Judge calls, whose spend is inside the job's cap and reported apart.
CREATE TABLE judge_runs (
    job_id TEXT NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    run_id TEXT NOT NULL,
    PRIMARY KEY (job_id, run_id)
) STRICT;
