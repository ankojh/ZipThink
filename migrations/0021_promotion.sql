-- What was planned, measured, attested, activated and withdrawn for one
-- promotion record. A record is the fold of its rows: nothing is changed or
-- deleted, so a withdrawn approval stays withdrawn.
CREATE TABLE promotion_events (
    project_id TEXT NOT NULL,
    record_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    body TEXT NOT NULL,
    actor TEXT NOT NULL,
    at_unix_ms INTEGER NOT NULL
) STRICT;
CREATE TRIGGER promotion_events_no_update BEFORE UPDATE ON promotion_events
BEGIN SELECT RAISE(ABORT, 'promotion events are append-only'); END;
CREATE TRIGGER promotion_events_no_delete BEFORE DELETE ON promotion_events
BEGIN SELECT RAISE(ABORT, 'promotion events are append-only'); END;
