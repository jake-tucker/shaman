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
    -- Since when the Watch holds its Session Monitoring, while it does.
    holding_since BIGINT,
    -- What the Watch following the pull request remembers of it, as JSON, how
    -- long it holds among that; none while nothing follows it. Every row is
    -- read as the Server starts, and none is ever looked for by what it says.
    watch_json TEXT,
    -- What the last one to end remembered, as JSON, which the next goes on
    -- from, so it tells nothing twice.
    ended_watch_json TEXT,
    -- What no Provider has yet taken for the Session's Agent, as JSON, and how
    -- many times waking it to be told has failed.
    pending_wake_json TEXT,
    pending_wake_attempts INTEGER NOT NULL DEFAULT 0,
    -- When the Forge last answered for it.
    last_checked_at BIGINT,
    PRIMARY KEY (session_id, forge, host, repository, number),
    FOREIGN KEY (session_id, forge, host, repository, number)
        REFERENCES session_pr_links (session_id, forge, host, repository, number)
        ON DELETE CASCADE
);
