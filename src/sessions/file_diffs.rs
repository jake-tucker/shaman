//! The diffs a Session's File Changes hold, kept beside their Activities and
//! never in them (ADR-0085): recorded as a Provider reports them, answered
//! when a Client asks for one File Change's, saved and read back with the
//! rest of the Session's history, and gone with it.

use anyhow::anyhow;

use crate::file_diffs::{KeptDiffs, ReportedFileDiff};
use crate::protocol::{
    Activity, ActivityId, FileChangeDiffs, FileChangePatches, SessionChange, SessionId,
    SessionUpdate,
};

use super::SessionStore;

impl SessionStore {
    /// Commits `changes` as Agent output, with `reported` taking the place of
    /// whatever the File Change `activity_id` held of its diffs before, said
    /// ahead of them in the same revision. A report that gives no diff of any
    /// file, or that keeps exactly what is kept already, leaves the diffs as
    /// they stand, and `changes` are committed alone.
    pub(crate) fn publish_file_change_diffs(
        &self,
        session_id: SessionId,
        activity_id: ActivityId,
        reported: &[ReportedFileDiff],
        mut changes: Vec<SessionChange>,
    ) -> anyhow::Result<SessionUpdate> {
        let kept = crate::file_diffs::keep(reported);
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let record = state
            .sessions
            .get(&session_id)
            .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
        let Some(Activity::FileChange { diffs: held, .. }) = record
            .snapshot
            .activities
            .iter()
            .find(|activity| activity.id() == activity_id)
        else {
            return Err(anyhow!(
                "Provider reported diffs of an Activity that is no File Change"
            ));
        };
        let held_patches = record.file_diffs.get(&activity_id);
        let unchanged = held.as_ref().is_some_and(|held| held.files == kept.files)
            && held_patches.map_or(&[][..], |held| &held.files) == kept.patches.as_slice();
        if kept.is_empty() || unchanged {
            return state.publish_agent_output(&self.storage, session_id, changes);
        }
        let revision = held
            .as_ref()
            .map_or(0, |held| held.revision)
            .saturating_add(1);
        let KeptDiffs { files, patches } = kept;
        changes.insert(
            0,
            SessionChange::FileChangeDiffsChanged {
                activity_id,
                diffs: FileChangeDiffs { revision, files },
            },
        );
        let update = state.publish_agent_output(&self.storage, session_id, changes)?;
        // Within the lock that committed the revision, so no save taken of it
        // finds the Activity saying more than the patches it is saved with.
        state
            .sessions
            .get_mut(&session_id)
            .expect("Session was just updated")
            .file_diffs
            .insert(
                activity_id,
                FileChangePatches {
                    revision,
                    files: patches,
                },
            );
        Ok(update)
    }

    /// The patches the Session `session_id` keeps for its File Change
    /// `activity_id`: none where it keeps none, and `None` where the Session
    /// is not held here.
    pub(crate) fn file_change_patches(
        &self,
        session_id: SessionId,
        activity_id: ActivityId,
    ) -> Option<FileChangePatches> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state.is_deferred(session_id) {
            return None;
        }
        let record = state.sessions.get(&session_id)?;
        Some(
            record
                .file_diffs
                .get(&activity_id)
                .cloned()
                .unwrap_or_default(),
        )
    }
}
