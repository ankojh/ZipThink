-- Who may continue a stored OpenAI response, and for how long. No content.
CREATE TABLE response_links (
    project_id TEXT NOT NULL,
    response_id TEXT NOT NULL CHECK (length(response_id) BETWEEN 1 AND 512),
    principal_id TEXT NOT NULL,
    -- A digest of the model connection that made it. No key material.
    connection BLOB NOT NULL CHECK (length(connection) = 32),
    expires_at INTEGER NOT NULL,
    -- The model the request named, which counted the history.
    model TEXT NOT NULL,
    -- Reported input and output tokens: the history of the next turn.
    history_tokens INTEGER CHECK (history_tokens >= 0),
    PRIMARY KEY (project_id, response_id)
) STRICT;

CREATE INDEX response_links_expiry ON response_links (expires_at);
