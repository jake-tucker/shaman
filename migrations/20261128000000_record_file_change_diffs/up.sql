-- The patches a File Change keeps, beside its Activity and never in it
-- (ADR-0085): one row a File Change, holding its kept patches as the JSON its
-- route answers them in, written again whenever they are replaced. The
-- Activity says what a closed row needs of them. Deleting the Session takes
-- its rows here with it.
CREATE TABLE file_change_diffs (
    activity_id TEXT PRIMARY KEY NOT NULL,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    payload TEXT NOT NULL
);

CREATE INDEX file_change_diffs_session_idx ON file_change_diffs(session_id);
