-- Immutable visuals published by an Agent inside a Session (#1223, #1211).
-- Each visual belongs strictly to one Session (`ON DELETE CASCADE`) and stores
-- its exact authored HTML document, captured still preview, measurements, and
-- metadata. Revisions always insert a new row with a fresh visual_id.
CREATE TABLE session_visuals (
    id TEXT PRIMARY KEY NOT NULL,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    viewport_width INTEGER NOT NULL,
    content_width INTEGER NOT NULL,
    content_height INTEGER NOT NULL,
    captured_height INTEGER NOT NULL,
    truncated INTEGER NOT NULL DEFAULT 0,
    horizontal_overflow INTEGER NOT NULL DEFAULT 0,
    still_mime_type TEXT NOT NULL,
    still_width INTEGER NOT NULL,
    still_height INTEGER NOT NULL,
    still_bytes BLOB NOT NULL,
    document_html BLOB NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX session_visuals_session_idx ON session_visuals(session_id);

-- Content-addressed immutable asset blobs referenced by published visuals
-- (embedded images, bundled library assets, etc.). Never served by hash alone:
-- every read verifies membership in `session_visual_assets` for an authorised
-- `(session_id, visual_id)`.
CREATE TABLE visual_asset_blobs (
    content_hash TEXT PRIMARY KEY NOT NULL,
    mime_type TEXT NOT NULL,
    byte_length INTEGER NOT NULL,
    bytes BLOB NOT NULL,
    created_at INTEGER NOT NULL
);

-- Joins a published visual to the exact captured assets it binds. Deleting the
-- owning Session cascades through `session_visuals` into this table, after
-- which unreferenced rows in `visual_asset_blobs` are pruned.
CREATE TABLE session_visual_assets (
    visual_id TEXT NOT NULL REFERENCES session_visuals(id) ON DELETE CASCADE,
    asset_key TEXT NOT NULL,
    content_hash TEXT NOT NULL REFERENCES visual_asset_blobs(content_hash),
    PRIMARY KEY (visual_id, asset_key)
);

CREATE INDEX session_visual_assets_hash_idx ON session_visual_assets(content_hash);
