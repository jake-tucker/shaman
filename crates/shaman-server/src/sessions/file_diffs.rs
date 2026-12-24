//! The diffs a Session's File Changes hold, kept beside their Activities and
//! never in them (ADR-0085): recorded as a Provider reports them, saved with
//! the rest of the Session's history, and gone with it.
//!
//! A Session holds a File Change's diffs in memory only from when they are
//! recorded until the File Change has settled and the save that writes them
//! has landed, and holds none once evicted; its history read in again brings
//! none back. A Client's ask for a File Change's diffs is answered from
//! memory while they are held there and from storage after, so what a
//! Session weighs in memory, and on its stream, does not grow with the diffs
//! its settled File Changes keep. A save refused or found out of step has not
//! landed, so the diffs it carried stay held until one that writes them does.

use anyhow::anyhow;

use crate::file_diffs::{KeptDiffs, ReportedFileDiff};
use crate::protocol::{
    Activity, ActivityId, ActivityStatus, FileChangeDiffSummary, FileChangeDiffs, SessionChange,
    SessionId, SessionUpdate,
};
use crate::storage::{HeldDiffs, SessionSave, StorageError};

use super::{SessionRecord, SessionStore};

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
        let Some(Activity::FileChange {
            diff_summary: held, ..
        }) = record
            .snapshot
            .activities
            .iter()
            .find(|activity| activity.id() == activity_id)
        else {
            return Err(anyhow!(
                "Provider reported diffs of an Activity that is no File Change"
            ));
        };
        // Only an open File Change is reported, and its diffs are held until
        // it settles, so the diffs a report would replace are held here.
        let unchanged = held
            .as_ref()
            .is_some_and(|held| held.files == kept.summaries)
            && record
                .live()
                .and_then(|live| live.file_diffs.get(&activity_id))
                .is_some_and(|held| held.diffs().files == kept.diffs);
        if kept.is_empty() || unchanged {
            return state.publish_agent_output(&self.storage, session_id, changes);
        }
        let revision = held
            .as_ref()
            .map_or(0, |held| held.revision)
            .saturating_add(1);
        let KeptDiffs { summaries, diffs } = kept;
        changes.insert(
            0,
            SessionChange::FileChangeDiffSummaryChanged {
                activity_id,
                diff_summary: FileChangeDiffSummary {
                    revision,
                    files: summaries,
                },
            },
        );
        let update = state.publish_agent_output(&self.storage, session_id, changes)?;
        // Within the lock that committed the revision, so no save taken of it
        // finds the Activity saying more than the diffs it is saved with.
        state
            .sessions
            .get_mut(&session_id)
            .expect("Session was just updated")
            .live_mut()
            .file_diffs
            .insert(
                activity_id,
                HeldDiffs::recorded(FileChangeDiffs {
                    revision,
                    files: diffs,
                }),
            );
        Ok(update)
    }

    /// The diffs the Session `session_id` keeps for its File Change
    /// `activity_id`, wherever they are: none where it keeps none, and
    /// `None` where the Session is not held here.
    pub(crate) async fn file_change_diffs(
        &self,
        session_id: SessionId,
        activity_id: ActivityId,
    ) -> Result<Option<FileChangeDiffs>, StorageError> {
        let repository = {
            let state = self
                .state
                .lock()
                .expect("Session store lock is not poisoned");
            if state.is_deferred(session_id) {
                return Ok(None);
            }
            let Some(record) = state.sessions.get(&session_id) else {
                return Ok(None);
            };
            if let Some(held) = record
                .live()
                .and_then(|live| live.file_diffs.get(&activity_id))
            {
                return Ok(Some(held.diffs().clone()));
            }
            let keeps_some = record.snapshot.activities.iter().any(|activity| {
                matches!(activity, Activity::FileChange { id, diff_summary: Some(_), .. }
                    if *id == activity_id)
            });
            match state.deferred.as_ref() {
                Some(deferred) if keeps_some => deferred.repository.clone(),
                // What keeps none is answered without asking storage, as is
                // a store holding no storage to ask.
                _ => return Ok(Some(FileChangeDiffs::default())),
            }
        };
        // Diffs are let go only once storage holds them, so once they are not
        // held, storage has them.
        Ok(Some(
            repository
                .file_change_diffs(session_id, activity_id)
                .await?
                .unwrap_or_default(),
        ))
    }
}

impl SessionRecord {
    /// Lets go of the diffs of each File Change that has settled and whose
    /// diffs a landed save wrote, which storage answers for from now on.
    pub(super) fn let_go_of_landed_diffs(&mut self) {
        let Some(live) = self.live.as_deref_mut() else {
            return;
        };
        if live.file_diffs.is_empty() {
            return;
        }
        let activities = &self.snapshot.activities;
        live.file_diffs.retain(|activity_id, held| {
            let open = activities.iter().any(|activity| {
                matches!(activity, Activity::FileChange { id, status: ActivityStatus::Active, .. }
                    if id == activity_id)
            });
            open || !held.landed()
        });
    }

    /// Notes that `save`, just taken from this Session, writes the diffs it
    /// names.
    pub(super) fn note_diffs_saved(&mut self, save: &SessionSave) {
        let Some(live) = self.live.as_deref_mut() else {
            return;
        };
        for activity_id in save.file_change_diffs_written() {
            if let Some(held) = live.file_diffs.get_mut(activity_id) {
                held.saved_by(save.landed());
            }
        }
    }
}
