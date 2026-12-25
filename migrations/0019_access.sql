-- A principal is unique to one revision of a membership or service token.
-- Reissuing the same subject cannot revive old jobs, continuations or sessions.
CREATE TABLE workspace (
    project TEXT PRIMARY KEY, issuer TEXT NOT NULL, client TEXT NOT NULL
);
CREATE TABLE workspace_access (
    project TEXT NOT NULL REFERENCES workspace(project),
    subject TEXT NOT NULL,
    service INTEGER NOT NULL,
    principal TEXT NOT NULL UNIQUE,
    role TEXT NOT NULL CHECK(role IN ('viewer','reviewer','operator','admin')),
    content INTEGER NOT NULL,
    expires INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    verifier BLOB UNIQUE,
    PRIMARY KEY(project,service,subject)
);
CREATE TABLE workspace_audit (
    id INTEGER PRIMARY KEY, project TEXT NOT NULL, actor TEXT NOT NULL,
    action TEXT NOT NULL, target TEXT NOT NULL, result TEXT NOT NULL,
    at INTEGER NOT NULL DEFAULT (unixepoch())
);
