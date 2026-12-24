-- The helper a comparison job holds still, and what each helper arm's cell used.
-- Also run in memory after 0006 and 0007. NULL: no helper arm. No content.
ALTER TABLE job_controls ADD COLUMN helper_model TEXT;
ALTER TABLE job_controls ADD COLUMN brief_version TEXT;
ALTER TABLE job_trials ADD COLUMN helper_model TEXT;
ALTER TABLE job_trials ADD COLUMN helper_encoder TEXT;
ALTER TABLE job_trials ADD COLUMN helper_snapshot TEXT;
