-- The renderer a job froze, and how a trial's final text was made: digests of
-- the decision and of the provisional expansion, versions and the renderer's
-- state. Neither holds content.
ALTER TABLE job_controls ADD COLUMN renderer_model TEXT;
ALTER TABLE job_trials ADD COLUMN rendering TEXT;
