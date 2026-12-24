-- The repositories a Session's Agents may change on a Forge (ADR-0112), as its
-- Repository's remotes named them before its first Turn: kept through every
-- restart, and never written again, since the Agent may write those remotes
-- itself. Only a top-level Session of this Server's own has a row; a Subagent
-- is held to the Session heading its tree. Written before the Session's
-- Provider starts, and perhaps ahead of the Session itself, so nothing ties the
-- two but the id: a row whose Session is gone is taken away as the Server starts.
CREATE TABLE session_forge_pins (
    session_id TEXT PRIMARY KEY NOT NULL,
    -- As JSON: each remote's repository, and everywhere it leads.
    remotes_json TEXT NOT NULL
);
