//! Knowing a Sidekick's Session: a top-level Session of the Sidekick
//! Workspace (CONTEXT.md: Sidekick). What a Sidekick does to other Sessions
//! is kept nowhere: a Session it acts on stands in no tree of its, and what
//! it is owed of work it set going there is held in memory alone (see
//! [`super::sidekick_reports`] and [`super::remote_reports`]).

use crate::protocol::SessionId;
use crate::sidekick::SidekickWorkspace;

use super::{SessionStore, SessionStoreState};

impl SessionStore {
    /// Knows Sidekicks' Sessions by `workspace`. The server always chains
    /// this; a test that omits it holds no Sidekick.
    pub(crate) fn with_sidekicks(self, workspace: SidekickWorkspace) -> Self {
        {
            let mut state = self
                .state
                .lock()
                .expect("Session store lock is not poisoned");
            state.sidekick_workspace = Some(workspace);
            // Restored before the Sidekick Workspace was known, so its
            // Sessions have yet to wear its standing Icon.
            let state = &mut *state;
            let sidekick = state.sidekick_workspace.as_ref();
            for record in state.sessions.values_mut() {
                for session in [&mut record.snapshot.session, &mut record.summary.session] {
                    super::dress_workspace(&state.workspaces, sidekick, &mut session.workspace);
                }
            }
            for unreadable in state.unreadable_sessions.values_mut() {
                if let Some(workspace) = &mut unreadable.summary.workspace {
                    super::dress_workspace(&state.workspaces, sidekick, workspace);
                }
            }
        }
        self
    }
}

impl SessionStoreState {
    /// Whether `session_id` is a Sidekick's Session: a top-level Session of
    /// the Sidekick Workspace.
    pub(super) fn is_sidekicks(&self, session_id: SessionId) -> bool {
        self.sidekick_workspace.as_ref().is_some_and(|workspace| {
            self.sessions
                .get(&session_id)
                .is_some_and(|record| workspace.is_sidekicks(&record.snapshot.session))
        })
    }
}
