-- Spending limits, holds and the journal of what they cost. Identifiers and
-- numbers only. Amounts are nanodollars. Budgets and reservations are running
-- totals of `ledger_journal`, which is the record.

CREATE TABLE budgets (
    project_id TEXT NOT NULL CHECK (length(project_id) BETWEEN 1 AND 128),
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('project', 'job', 'run')),
    -- Empty for the project scope.
    scope_id TEXT NOT NULL CHECK (length(scope_id) <= 128),
    limit_kind TEXT NOT NULL CHECK (limit_kind IN ('unset', 'cap', 'unlimited')),
    cap INTEGER CHECK (cap >= 0),
    spent INTEGER NOT NULL DEFAULT 0 CHECK (spent >= 0),
    held INTEGER NOT NULL DEFAULT 0 CHECK (held >= 0),
    frozen INTEGER NOT NULL DEFAULT 0 CHECK (frozen IN (0, 1)),
    PRIMARY KEY (project_id, scope_kind, scope_id),
    CHECK ((limit_kind = 'cap') = (cap IS NOT NULL))
) STRICT;

-- One row for each scope an attempt is held against.
CREATE TABLE reservations (
    project_id TEXT NOT NULL,
    attempt_id TEXT NOT NULL,
    scope_kind TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    amount INTEGER NOT NULL CHECK (amount >= 0),
    currency TEXT NOT NULL CHECK (length(currency) = 3),
    rate_version TEXT NOT NULL CHECK (length(rate_version) <= 128),
    state TEXT NOT NULL CHECK (state IN ('held', 'released', 'settled')),
    PRIMARY KEY (project_id, attempt_id, scope_kind, scope_id),
    FOREIGN KEY (project_id, attempt_id) REFERENCES attempts (project_id, id),
    FOREIGN KEY (project_id, scope_kind, scope_id)
        REFERENCES budgets (project_id, scope_kind, scope_id)
) STRICT;

CREATE INDEX reservations_by_scope ON reservations (project_id, scope_kind, scope_id);

CREATE TABLE ledger_journal (
    seq INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    attempt_id TEXT NOT NULL,
    kind TEXT NOT NULL
        CHECK (kind IN ('hold', 'release', 'charge', 'adjustment', 'observed')),
    held_delta INTEGER NOT NULL,
    spent_delta INTEGER NOT NULL,
    -- The attempt's whole cost as the evidence stated it.
    charge INTEGER CHECK (charge >= 0),
    currency TEXT NOT NULL CHECK (length(currency) = 3),
    source_id TEXT CHECK (length(source_id) BETWEEN 1 AND 200),
    evidence TEXT CHECK (evidence IN ('receipt', 'usage')),
    -- The priced record as JSON: counters, rates and amounts.
    usage TEXT CHECK (length(usage) <= 16384),
    at_unix_ms INTEGER NOT NULL,
    FOREIGN KEY (project_id, attempt_id) REFERENCES attempts (project_id, id)
) STRICT;

CREATE INDEX ledger_journal_by_attempt ON ledger_journal (project_id, attempt_id);
CREATE UNIQUE INDEX ledger_journal_source ON ledger_journal (project_id, source_id)
    WHERE source_id IS NOT NULL;

-- Evidence that was not applied, kept for review.
CREATE TABLE ledger_conflicts (
    project_id TEXT NOT NULL,
    attempt_id TEXT NOT NULL,
    source_id TEXT NOT NULL CHECK (length(source_id) BETWEEN 1 AND 200),
    currency TEXT NOT NULL CHECK (length(currency) <= 16),
    amount INTEGER NOT NULL CHECK (amount >= 0),
    at_unix_ms INTEGER NOT NULL,
    UNIQUE (project_id, source_id, attempt_id, currency, amount)
) STRICT;

-- Set when the totals above do not match the journal.
CREATE TABLE ledger_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    frozen INTEGER NOT NULL CHECK (frozen IN (0, 1))
) STRICT;

INSERT INTO ledger_state (id, frozen) VALUES (1, 0);

CREATE TRIGGER ledger_journal_no_update BEFORE UPDATE ON ledger_journal
BEGIN SELECT RAISE(ABORT, 'the ledger journal is append-only'); END;
CREATE TRIGGER ledger_journal_no_delete BEFORE DELETE ON ledger_journal
BEGIN SELECT RAISE(ABORT, 'the ledger journal is append-only'); END;
CREATE TRIGGER ledger_conflicts_no_update BEFORE UPDATE ON ledger_conflicts
BEGIN SELECT RAISE(ABORT, 'ledger conflicts are append-only'); END;
CREATE TRIGGER ledger_conflicts_no_delete BEFORE DELETE ON ledger_conflicts
BEGIN SELECT RAISE(ABORT, 'ledger conflicts are append-only'); END;
CREATE TRIGGER reservations_no_delete BEFORE DELETE ON reservations
BEGIN SELECT RAISE(ABORT, 'reservations are never erased'); END;
