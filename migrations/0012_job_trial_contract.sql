-- The size of each sent request and, for a compact arm, the versions of what it
-- asked for. Neither holds content.
ALTER TABLE job_trials ADD COLUMN request_bytes INTEGER;
ALTER TABLE job_trials ADD COLUMN answer_contract TEXT;
