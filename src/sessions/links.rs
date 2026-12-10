//! What a Session's links are held by, whatever they name — an issue
//! (ADR-0110) or a pull request: which Sessions hold any, and how a change of
//! them lands.
//!
//! Only a top-level Session holds links: a Subagent's Session, here or a
//! Peer's, is part of the work its parent's links already name, and a
//! Sidekick's own Session works across Shaman rather than on any one thing.

use crate::protocol::{SessionCatalogChange, SessionChange, SessionId};

use super::{SessionStore, SessionStoreState};

/// The most pull requests, and the most issues, one Session links: each is
/// kept, told every reader, and read again by whatever follows it.
pub(crate) const MOST_LINKS: usize = 100;

/// Why a Session holds no links.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HoldsNoLinks {
    SessionNotFound,
    /// It is a Subagent's.
    Subagent,
    /// It is a Sidekick's own.
    Sidekick,
}

impl SessionStore {
    /// Whether `session_id` may hold links.
    pub(crate) fn may_hold_links(&self, session_id: SessionId) -> Result<(), HoldsNoLinks> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .may_hold_links(session_id)
    }
}

impl SessionStoreState {
    pub(super) fn may_hold_links(&self, session_id: SessionId) -> Result<(), HoldsNoLinks> {
        let session = &self
            .sessions
            .get(&session_id)
            .ok_or(HoldsNoLinks::SessionNotFound)?
            .summary
            .session;
        if session.is_subagent() {
            return Err(HoldsNoLinks::Subagent);
        }
        if self
            .sidekick_workspace
            .as_ref()
            .is_some_and(|sidekick| sidekick.is_sidekicks(session))
        {
            return Err(HoldsNoLinks::Sidekick);
        }
        Ok(())
    }

    /// Commits `change`, which carries every link of one kind `session_id`
    /// holds from now on, as the Session's own, and tells every reader listing
    /// it as `told` says. Its next save replaces them in storage, in the
    /// transaction that writes the Session.
    pub(super) fn commit_links(
        &mut self,
        storage: &crate::storage::StorageSink,
        session_id: SessionId,
        change: SessionChange,
        told: SessionCatalogChange,
    ) -> anyhow::Result<()> {
        self.sessions
            .get_mut(&session_id)
            .ok_or_else(|| anyhow::anyhow!("Session does not exist on this server instance"))?
            .commit_derived(storage, session_id, vec![change])?;
        self.publish_catalog_change(told);
        Ok(())
    }
}
