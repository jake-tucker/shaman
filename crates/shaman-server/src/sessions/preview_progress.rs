//! Ephemeral live progress shown on active `shaman/preview_visual` Tool Call
//! rows while the Server downloads, verifies, and extracts its managed preview
//! browser.
//!
//! Mirrors [`super::subagent_waits`]: each in-flight `preview_visual` call
//! holds a [`VisualPreviewProgressGuard`] that publishes
//! [`SessionChange::ToolCallProgressChanged`] through `commit_derived` (so
//! nothing writes churn to SQLite), attaches automatically if the Provider's
//! `ToolCallStarted` event lands after the Broker call begins, and clears on
//! drop however the call ends.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::protocol::{Activity, ActivityId, ActivityStatus, SessionChange, SessionId};

use super::SessionStore;

/// One active `preview_visual` call tracking browser installation progress on
/// its owning Session.
#[derive(Debug)]
pub(super) struct OpenPreviewProgress {
    id: u64,
    progress: Option<String>,
}

/// RAII guard for one in-flight `preview_visual` call's live progress on its
/// Session's active preview Tool Call row(s).
#[must_use = "live preview progress stays attached only while its guard is held"]
pub(crate) struct VisualPreviewProgressGuard {
    sessions: SessionStore,
    session_id: SessionId,
    id: u64,
}

impl VisualPreviewProgressGuard {
    /// Replaces the current progress label shown on the Session's active
    /// `preview_visual` row(s); `None` clears the progress label.
    pub(crate) fn set_progress(&self, progress: Option<String>) {
        self.sessions
            .update_visual_preview_progress(self.session_id, self.id, progress);
    }
}

impl Drop for VisualPreviewProgressGuard {
    fn drop(&mut self) {
        self.sessions
            .end_visual_preview_progress(self.session_id, self.id);
    }
}

impl SessionStore {
    /// Begins tracking live preview browser preparation progress for
    /// `session_id`. Dropping the returned guard clears the progress label
    /// automatically.
    pub(crate) fn begin_visual_preview_progress(
        &self,
        session_id: SessionId,
    ) -> Option<VisualPreviewProgressGuard> {
        static NEXT_PROGRESS: AtomicU64 = AtomicU64::new(0);
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state.is_deferred(session_id) {
            return None;
        }
        let record = state.sessions.get_mut(&session_id)?;
        let id = NEXT_PROGRESS.fetch_add(1, Ordering::Relaxed);
        record
            .live_mut()
            .visual_preview_progress
            .push(OpenPreviewProgress { id, progress: None });
        Some(VisualPreviewProgressGuard {
            sessions: self.clone(),
            session_id,
            id,
        })
    }

    fn update_visual_preview_progress(
        &self,
        session_id: SessionId,
        id: u64,
        progress: Option<String>,
    ) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(record) = state.sessions.get_mut(&session_id) else {
            return;
        };
        if let Some(entry) = record.live.as_deref_mut().and_then(|live| {
            live.visual_preview_progress
                .iter_mut()
                .find(|entry| entry.id == id)
        }) {
            if entry.progress == progress {
                return;
            }
            entry.progress = progress;
        } else {
            return;
        }
        record.announce_visual_preview_progress(&self.storage, session_id);
    }

    fn end_visual_preview_progress(&self, session_id: SessionId, id: u64) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(record) = state.sessions.get_mut(&session_id) else {
            return;
        };
        if let Some(live) = record.live.as_deref_mut() {
            live.visual_preview_progress.retain(|entry| entry.id != id);
        }
        record.announce_visual_preview_progress(&self.storage, session_id);
    }
}

impl super::SessionRecord {
    /// Latest non-empty progress text held by any in-flight `preview_visual`
    /// call on this Session.
    pub(super) fn current_visual_preview_progress(&self) -> Option<String> {
        self.live()?
            .visual_preview_progress
            .iter()
            .rev()
            .find_map(|entry| entry.progress.clone())
    }

    /// Returns any `ToolCallProgressChanged` changes needed to bring active
    /// `preview_visual` rows into agreement with `target`.
    pub(super) fn pending_visual_preview_progress_changes(
        &self,
        target: Option<&str>,
    ) -> Vec<SessionChange> {
        let mut changes = Vec::new();
        for activity in &self.snapshot.activities {
            if !activity.is_visual_preview() {
                continue;
            }
            if let Activity::ToolCall {
                id,
                status: ActivityStatus::Active,
                progress,
                ..
            } = activity
                && progress.as_deref() != target
            {
                changes.push(SessionChange::ToolCallProgressChanged {
                    activity_id: *id,
                    progress: target.map(str::to_owned),
                });
            }
        }
        changes
    }

    /// Attaches any active visual preview progress onto newly-added active
    /// `preview_visual` rows in the same revision they arrive.
    pub(super) fn attach_visual_preview_progress(&self) -> Vec<(ActivityId, String)> {
        let Some(target) = self.current_visual_preview_progress() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for activity in &self.snapshot.activities {
            if !activity.is_visual_preview() {
                continue;
            }
            if let Activity::ToolCall {
                id,
                status: ActivityStatus::Active,
                progress: None,
                ..
            } = activity
            {
                out.push((*id, target.clone()));
            }
        }
        out
    }

    fn announce_visual_preview_progress(
        &mut self,
        storage: &crate::storage::StorageSink,
        session_id: SessionId,
    ) {
        let target = self.current_visual_preview_progress();
        let changes = self.pending_visual_preview_progress_changes(target.as_deref());
        if changes.is_empty() {
            return;
        }
        if let Err(error) = self.commit_derived(storage, session_id, changes) {
            tracing::warn!(
                %session_id,
                "live visual preview progress could not be published: {error}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        protocol::{
            Activity, ActivityId, ActivityStatus, BROKER_SERVER_NAME, CreateSessionRequest,
            InitialPrompt, PREVIEW_VISUAL_TOOL, PromptId, SessionChange, SessionSnapshot, TurnId,
        },
        sessions::{DeliveredTurnStatus, SessionStore, StoreOutcome},
        storage::{StorageRepository, StorageWriter},
    };

    async fn working_session(
        data_dir: &std::path::Path,
        execution_directory: &std::path::Path,
    ) -> (SessionStore, SessionSnapshot, TurnId) {
        let repository = StorageRepository::open(data_dir)
            .await
            .expect("open Session repository");
        let (_writer, storage) = StorageWriter::spawn(repository);
        let store = SessionStore::new(Default::default(), storage, Vec::new(), Default::default());
        let prompt_id = PromptId::new();
        let StoreOutcome::Created(snapshot) = store
            .create(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: crate::protocol::ExecutionDirectory {
                    path: execution_directory.to_owned(),
                },
                prompt: InitialPrompt {
                    id: prompt_id,
                    text: "Draw a chart".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .expect("create Session")
        else {
            panic!("a fresh Prompt creates a Session")
        };
        let delivered = store
            .deliver_prompt(
                snapshot.session.id,
                prompt_id,
                None,
                DeliveredTurnStatus::Active,
            )
            .expect("deliver Prompt")
            .expect("owed a Turn");
        let snapshot = store.snapshot(snapshot.session.id).expect("Session exists");
        (store, snapshot, delivered.turn_id)
    }

    fn preview_tool_call(turn_id: TurnId) -> Activity {
        Activity::ToolCall {
            id: ActivityId::new(),
            turn_id,
            status: ActivityStatus::Active,
            name: PREVIEW_VISUAL_TOOL.to_owned(),
            server: Some(BROKER_SERVER_NAME.to_owned()),
            input: "html=inline HTML (1.2 KiB)".to_owned(),
            input_truncated: false,
            output: String::new(),
            output_truncated: false,
            omitted_parts: 0,
            pictures: Vec::new(),
            read: None,
            progress: None,
        }
    }

    #[tokio::test]
    async fn updates_active_preview_row_live_and_clears_on_drop() {
        let data_dir = tempfile::tempdir().expect("data dir");
        let workspace = tempfile::tempdir().expect("workspace");
        let (store, snapshot, turn_id) = working_session(data_dir.path(), workspace.path()).await;
        let session_id = snapshot.session.id;

        let activity = preview_tool_call(turn_id);
        let activity_id = activity.id();
        store
            .publish_agent_output(session_id, SessionChange::ActivityAdded { activity })
            .expect("add preview activity");

        let mut feed = store.subscribe(session_id).expect("subscribe").updates;
        let guard = store
            .begin_visual_preview_progress(session_id)
            .expect("begin progress");
        guard.set_progress(Some(
            "Downloading preview browser · 24.5 / 100.0 MiB (25%)".to_owned(),
        ));

        let update = feed.try_recv().expect("progress change broadcast");
        assert_eq!(
            update.changes,
            vec![SessionChange::ToolCallProgressChanged {
                activity_id,
                progress: Some("Downloading preview browser · 24.5 / 100.0 MiB (25%)".to_owned()),
            }]
        );

        drop(guard);
        let cleared = feed.try_recv().expect("clear broadcast on drop");
        assert_eq!(
            cleared.changes,
            vec![SessionChange::ToolCallProgressChanged {
                activity_id,
                progress: None,
            }]
        );
    }

    #[tokio::test]
    async fn attaches_progress_to_preview_row_that_arrives_after_broker_call_starts() {
        let data_dir = tempfile::tempdir().expect("data dir");
        let workspace = tempfile::tempdir().expect("workspace");
        let (store, snapshot, turn_id) = working_session(data_dir.path(), workspace.path()).await;
        let session_id = snapshot.session.id;

        let guard = store
            .begin_visual_preview_progress(session_id)
            .expect("begin progress");
        guard.set_progress(Some("Verifying preview browser".to_owned()));

        let mut feed = store.subscribe(session_id).expect("subscribe").updates;
        let activity = preview_tool_call(turn_id);
        let activity_id = activity.id();
        store
            .publish_agent_output(session_id, SessionChange::ActivityAdded { activity })
            .expect("add preview activity");

        let update = feed
            .try_recv()
            .expect("activity added with attached progress");
        assert!(
            update
                .changes
                .contains(&SessionChange::ToolCallProgressChanged {
                    activity_id,
                    progress: Some("Verifying preview browser".to_owned()),
                }),
            "expected attached progress in same revision: {update:?}"
        );

        drop(guard);
    }
}
