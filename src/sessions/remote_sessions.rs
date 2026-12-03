//! What a Remote kept in view last said of the Sessions a Sidekick here is
//! owed Reports of there (see [`super::remote_reports`]).
//!
//! While a Sidekick is owed Reports of a Remote's Session — or waits on a
//! read to learn whether an act it carried there was done — this Server keeps
//! that Remote in view, reading what it holds and then following each change
//! to it, and holds here what it last said of the Sessions owed there: which
//! of them it holds, so the trees they head there are followed, and what each
//! is called, so a Report names it. A Remote that does not answer is held as
//! silent, its Sessions named by what it last said of them. What a Remote
//! says is held only while it is kept in view, and forgotten once nothing is
//! owed there.
//!
//! A Remote's Session found deleted — the Remote says so, or an act on it or
//! a read of it finds it gone — has everything owed of it let go of.

use std::collections::{HashMap, HashSet};

use crate::protocol::{SessionCatalogChange, SessionId, SessionListItem};

use super::{Pairing, SessionStore, SessionStoreState};

/// What each Remote kept in view last said of the Sessions owed there, by
/// the Remote's name.
#[derive(Default)]
pub(super) struct RemoteReadings {
    by_remote: HashMap<String, RemoteReading>,
}

/// What one Remote kept in view last said.
enum RemoteReading {
    /// It answered: each Session owed there that it holds, by the Title it
    /// gives it now.
    Answering(HashMap<SessionId, String>),
    /// It does not answer now: each Session owed there by the Title it last
    /// gave it, which still says which Session it is.
    Silent(HashMap<SessionId, String>),
}

impl RemoteReading {
    fn held_mut(&mut self) -> &mut HashMap<SessionId, String> {
        match self {
            Self::Answering(held) | Self::Silent(held) => held,
        }
    }
}

impl SessionStore {
    /// Whether a Sidekick is owed Reports of a Session of the Remote
    /// `remote`, or waits on a read to learn whether it is, so it is still to
    /// be kept in view.
    pub(crate) fn is_owed_at_remote(&self, remote: &str) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .remote_reports
            .owes_at(remote)
    }

    /// Takes up what the Remote `remote` holds, `listed` as its own listing
    /// of its top-level Sessions gives them through `pairing`: each Session
    /// owed there stands as listed. What was owed through a Pairing made
    /// before `pairing` has ended with it.
    pub(crate) fn remote_read(
        &self,
        remote: &str,
        pairing: &Pairing,
        listed: Vec<SessionListItem>,
    ) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state.keep_remote_reports_pairing(remote, pairing);
        let owed = state.remote_reports.sessions_at(remote);
        let held = listed
            .into_iter()
            .filter_map(|item| match item {
                SessionListItem::Readable(summary) if owed.contains(&summary.session.id) => {
                    Some((summary.session.id, summary.title))
                }
                _ => None,
            })
            .collect::<HashMap<_, _>>();
        state
            .remote_readings
            .by_remote
            .insert(remote.to_owned(), RemoteReading::Answering(held));
    }

    /// Lets go of everything owed of the Session `session_id` of the Remote
    /// `remote`, which a read of it, or an act on it, found the Remote no
    /// longer holds.
    pub(crate) fn forget_remote_session(&self, remote: &str, session_id: SessionId) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state.drop_remote_session(remote, session_id);
    }

    /// Takes up one change the Remote `remote` said of what it holds, as its
    /// own catalog said it.
    pub(crate) fn remote_changed(&self, remote: &str, change: SessionCatalogChange) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        match change {
            SessionCatalogChange::Deleted { session_id } => {
                state.drop_remote_session(remote, session_id);
            }
            SessionCatalogChange::TitleChanged {
                session_id, title, ..
            } => {
                if let Some(RemoteReading::Answering(held)) =
                    state.remote_readings.by_remote.get_mut(remote)
                    && let Some(held) = held.get_mut(&session_id)
                {
                    *held = title;
                }
            }
            // Nothing else a Remote says moves what is held here of it.
            _ => {}
        }
    }

    /// Takes up that the Remote `remote` does not answer now: its Sessions
    /// are named by what it last said of them.
    pub(crate) fn remote_silent(&self, remote: &str) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let last = match state.remote_readings.by_remote.remove(remote) {
            Some(RemoteReading::Answering(held) | RemoteReading::Silent(held)) => held,
            None => HashMap::new(),
        };
        state
            .remote_readings
            .by_remote
            .insert(remote.to_owned(), RemoteReading::Silent(last));
    }

    /// Forgets what the Remote `remote` said: its Pairing has ended, or it is
    /// kept in view no longer, so it is read afresh when it is again.
    pub(crate) fn forget_remote_reading(&self, remote: &str) {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .remote_readings
            .by_remote
            .remove(remote);
    }

    /// Re-keys what the Remote `from` last said, and every Report owed
    /// there, to `to`, when a paired Remote is renamed.
    pub(crate) fn rename_remote(&self, from: &str, to: &str) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if let Some(reading) = state.remote_readings.by_remote.remove(from) {
            state
                .remote_readings
                .by_remote
                .insert(to.to_owned(), reading);
        }
        state.remote_reports.rename_remote(from, to);
    }

    /// The Sessions of the Remote `remote` whose trees there are to be
    /// followed now: each it answered it holds that heads what a Sidekick is
    /// owed Reports of there.
    pub(crate) fn remote_trees_wanted(&self, remote: &str) -> HashSet<SessionId> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(RemoteReading::Answering(held)) = state.remote_readings.by_remote.get(remote)
        else {
            return HashSet::new();
        };
        state
            .remote_reports
            .heads_at(remote)
            .into_iter()
            .filter(|head| held.contains_key(head))
            .collect()
    }
}

impl SessionStoreState {
    /// Lets go of everything owed of the Session `session_id` of the Remote
    /// `remote`, and what was last said of it: it is gone there.
    fn drop_remote_session(&mut self, remote: &str, session_id: SessionId) {
        self.let_go_of_remote_session_reports(remote, session_id);
        if let Some(reading) = self.remote_readings.by_remote.get_mut(remote) {
            reading.held_mut().remove(&session_id);
        }
    }

    /// The Title the Remote `remote` last gave its Session `session_id`,
    /// where it gave one since it was kept in view.
    pub(super) fn remote_session_title(
        &self,
        remote: &str,
        session_id: SessionId,
    ) -> Option<String> {
        match self.remote_readings.by_remote.get(remote)? {
            RemoteReading::Answering(held) | RemoteReading::Silent(held) => {
                held.get(&session_id).cloned()
            }
        }
    }
}
