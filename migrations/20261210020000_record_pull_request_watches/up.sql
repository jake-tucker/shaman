-- The Watch each Pull Request Link has, or last had (ADR-0111): run by the
-- Server rather than any Provider, so kept through every restart. One row a
-- link, gone with it: unlinking the pull request or deleting the Session
-- stops its Watch.
CREATE TABLE session_pr_watches (
    session_id TEXT NOT NULL,
    forge TEXT NOT NULL,
    host TEXT NOT NULL,
    repository TEXT NOT NULL,
    number BIGINT NOT NULL,
    -- Whether a Watch follows the pull request now.
    active BOOLEAN NOT NULL,
    -- Until when it holds its Session Monitoring: `checks` or `merged`.
    until TEXT NOT NULL,
    -- Since when it holds it, while it does.
    holding_since BIGINT,
    -- What the Watch remembers of the pull request, as JSON, while active.
    watch_json TEXT,
    -- What the last one to end remembered, as JSON, which the next goes on
    -- from, so it tells nothing twice.
    ended_watch_json TEXT,
    -- What the Session's Agent has yet to be told, as JSON, and how many
    -- times waking it to be told has failed.
    pending_wake_json TEXT,
    pending_wake_attempts INTEGER NOT NULL DEFAULT 0,
    -- When the Forge last answered for it.
    last_checked_at BIGINT,
    PRIMARY KEY (session_id, forge, host, repository, number),
    FOREIGN KEY (session_id, forge, host, repository, number)
        REFERENCES session_pr_links (session_id, forge, host, repository, number)
        ON DELETE CASCADE
);

CREATE INDEX session_pr_watches_active ON session_pr_watches (active);
