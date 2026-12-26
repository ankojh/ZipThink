-- Only receiver revision, counters and field verdicts. Never store messages.
ALTER TABLE job_trials ADD COLUMN transfer TEXT;
-- A worker with a different receiver contract must not resume the grid.
ALTER TABLE jobs ADD COLUMN receiver_contract BLOB;
