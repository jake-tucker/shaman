-- A session can follow a workflow independently of any pull request. Keep
-- pending reports alongside the active attempts until a provider takes them.
CREATE TABLE session_workflow_watches (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    watches_json TEXT NOT NULL
);
