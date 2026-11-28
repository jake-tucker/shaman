//! The diffs a Session's File Changes hold, kept beside their Activities and
//! never in them (ADR-0085): recorded as a Provider reports them, saved with
//! the rest of the Session's history, and gone with it.
//!
//! A Session holds in memory only the diffs recorded since it was read in,
//! which its saves write, and only until it is evicted, by when they have
//! landed. Its history read in again brings none of them back: a Client's
//! ask for one File Change's diffs is answered from storage instead, so a
//! Session weighs no more in memory, nor on its stream, for the diffs its
//! File Changes keep.

use anyhow::anyhow;

use crate::file_diffs::{KeptDiffs, ReportedFileDiff};
use crate::protocol::{
    Activity, ActivityId, FileChangeDiffSummary, FileChangeDiffs, SessionChange, SessionId,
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
        // Only an open File Change is reported, and a Session read in has
        // none open, so the diffs a report would replace are held here.
        let unchanged = held
            .as_ref()
            .is_some_and(|held| held.files == kept.summaries)
            && record
                .file_diffs
                .get(&activity_id)
                .is_some_and(|held| held.files == kept.diffs);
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
            .file_diffs
            .insert(
                activity_id,
                FileChangeDiffs {
                    revision,
                    files: diffs,
                },
            );
        Ok(update)
    }

    /// Where the diffs the Session `session_id` keeps for its File Change
    /// `activity_id` are to be read from.
    pub(crate) fn file_change_diffs(
        &self,
        session_id: SessionId,
        activity_id: ActivityId,
    ) -> HeldFileChangeDiffs {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state.is_deferred(session_id) {
            return HeldFileChangeDiffs::SessionNotHeld;
        }
        let Some(record) = state.sessions.get(&session_id) else {
            return HeldFileChangeDiffs::SessionNotHeld;
        };
        if let Some(recorded) = record.file_diffs.get(&activity_id) {
            return HeldFileChangeDiffs::Here(recorded.clone());
        }
        let keeps_some = record.snapshot.activities.iter().any(|activity| {
            matches!(activity, Activity::FileChange { id, diff_summary: Some(_), .. }
                if *id == activity_id)
        });
        if keeps_some {
            HeldFileChangeDiffs::InStorage
        } else {
            HeldFileChangeDiffs::Here(FileChangeDiffs::default())
        }
    }
}

/// Where a File Change's diffs are to be read from.
pub(crate) enum HeldFileChangeDiffs {
    /// The Session is not held on this Server.
    SessionNotHeld,
    /// They are these: recorded since the Session was read in, or none, for
    /// what keeps none.
    Here(FileChangeDiffs),
    /// They were recorded before the Session was last read in, and storage
    /// holds them.
    InStorage,
}
