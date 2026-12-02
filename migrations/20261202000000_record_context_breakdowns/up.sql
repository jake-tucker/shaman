-- The latest Context Breakdown recorded for a Session, kept beside it so a
-- Session whose Provider is not running can still answer from what it last
-- measured. Deleting the Session takes its row here with it.
CREATE TABLE session_context_breakdowns (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    payload TEXT NOT NULL
);
