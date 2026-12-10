-- The issues each top-level Session is about (ADR-0110): its Issue Links,
-- each naming its issue by the tracker's own opaque coordinates, lower-cased
-- where case means nothing, beside what was known of it when linked. A link
-- belongs to its Session alone and names no Workspace, so it stands however
-- the Session Moves, and goes with the Session when it is deleted.
CREATE TABLE session_issue_links (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    tracker TEXT NOT NULL,
    host TEXT NOT NULL,
    -- The tenant within the host on a tracker that has them; empty for
    -- GitHub.
    site TEXT NOT NULL DEFAULT '',
    scope TEXT NOT NULL,
    issue_key TEXT NOT NULL,
    connection_id TEXT,
    display_key TEXT NOT NULL,
    title TEXT NOT NULL,
    url TEXT NOT NULL,
    -- manual, created or agent.
    source TEXT NOT NULL,
    linked_at BIGINT NOT NULL,
    -- Where the link stands among its Session's, oldest first.
    position INTEGER NOT NULL,
    PRIMARY KEY (session_id, tracker, host, site, scope, issue_key)
);

-- What a Session started from issues still owes its Agent of them, at the
-- head of its first Turn (ADR-0110), as JSON of an IssueContext: as its
-- trackers told it when the Session began, so a restart before that Turn
-- still owes it. Cleared as the Turn carrying it begins.
ALTER TABLE sessions ADD COLUMN issue_context TEXT;

-- The Saved Views the user keeps on this Server (ADR-0110): a name, the
-- filter it lists by, and the Workspaces it leaves out, so a Workspace added
-- later shows in it. Each as JSON of its wire shape.
CREATE TABLE issue_saved_views (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    filter TEXT NOT NULL,
    hide_workspaces TEXT NOT NULL,
    created_at BIGINT NOT NULL,
    updated_at BIGINT NOT NULL
);
