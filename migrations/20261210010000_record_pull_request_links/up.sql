-- The pull requests each Session links (Pull Request Links): which, why,
-- since when, and what was last read of it. Keyed by the Session alone, never
-- by where it works, so a link Moves with its Session; deleting the Session
-- takes its links with it. A pull request is named by its Forge, its host and
-- its `owner/name` repository, lower-cased, and its number.
CREATE TABLE session_pr_links (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    forge TEXT NOT NULL,
    host TEXT NOT NULL,
    repository TEXT NOT NULL,
    number BIGINT NOT NULL,
    url TEXT,
    -- What made the Session link it: `manual`, `created`, `checkout` or
    -- `agent`.
    source TEXT NOT NULL,
    linked_at BIGINT NOT NULL,
    -- What was last read of the pull request, as JSON, where anything was.
    snapshot TEXT,
    PRIMARY KEY (session_id, forge, host, repository, number)
);

-- Which Sessions link a pull request.
CREATE INDEX session_pr_links_by_pull_request
    ON session_pr_links (forge, host, repository, number);
