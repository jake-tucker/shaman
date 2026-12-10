-- The Peers whose words a Session has taken (ADR-0107), by their key
-- fingerprints, as a JSON array: what a Peer said stays in the conversation,
-- so a Sidekick that took it is held to that Peer's Posture Ceiling for as
-- long as its Session stands. Nullable: a Session no Peer has prompted, and
-- one from before this was recorded, carries none.
ALTER TABLE sessions ADD COLUMN heard_peers TEXT;
