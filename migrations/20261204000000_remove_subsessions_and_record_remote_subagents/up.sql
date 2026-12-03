-- Subsessions are gone (ADR-0094): no Session is begun on the user's behalf
-- by a Sidekick any more, and nothing tracks the Sessions a Sidekick acted
-- on. What a Subsession left behind is converted, beforehand or after, by
-- scripts/migrate-subsessions.py; this migration only reshapes the schema.
DROP TABLE IF EXISTS sidekick_acts;
ALTER TABLE sessions DROP COLUMN begun_by;

-- The Session on a Peer that spawned this one as a remote brokered Subagent
-- (ADR-0095), as JSON of a RemoteParent: which Peer owns it, its spawner and
-- tree there, and the ceilings that tree's Server set. Nullable: every
-- Session spawned here, or begun by the user, carries none.
ALTER TABLE sessions ADD COLUMN remote_parent TEXT;

-- The brokered Subagents this Server's Sessions spawned on Remotes
-- (ADR-0095): each lives as a Session of its own there, so nothing of it is
-- held here but which Session spawned it, where, what was last read of it,
-- and what is owed to it while its Remote does not answer. A row outlives
-- its parent Session while a delete of the Subagent is still owed to its
-- Remote, so the parent holds no foreign key.
CREATE TABLE remote_subagents (
    remote_session_id TEXT PRIMARY KEY NOT NULL,
    parent_session_id TEXT NOT NULL,
    -- The Remote, by the name this Server knows it by, and by the key
    -- fingerprint of its Pairing, which tells it apart from a Remote once
    -- known by the same name.
    remote_name TEXT NOT NULL,
    pairing_fingerprint TEXT NOT NULL,
    spawn_order INTEGER NOT NULL,
    -- What was last read of it, as JSON, so its parent's tree names it while
    -- its Remote does not answer.
    cached_meta_json TEXT NOT NULL,
    -- The sequence number of the latest event of its brokered-events stream
    -- taken up, which a reconnect asks to replay after.
    last_seq INTEGER NOT NULL DEFAULT 0,
    last_reported_turn_id TEXT,
    -- A delete or a stop asked while its Remote did not answer, owed to it
    -- once it does.
    pending_delete BOOLEAN NOT NULL DEFAULT FALSE,
    pending_stop BOOLEAN NOT NULL DEFAULT FALSE,
    created_at BIGINT NOT NULL
);

CREATE INDEX remote_subagents_parent_idx ON remote_subagents(parent_session_id);
CREATE INDEX remote_subagents_pairing_idx ON remote_subagents(pairing_fingerprint);
