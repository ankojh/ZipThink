-- What an input strategy did in a cell, by stage: reason codes and counts.
-- Also run in memory after 0010. NULL: no input strategy. No content.
ALTER TABLE job_trials ADD COLUMN input_stages TEXT;
