//! What an ACP runtime keeps of each Shaman Session across that Session's Provider processes, in
//! the Server's memory alone: what the user allowed for the rest of the Session (ADR 0093), and
//! the last the Provider said of the Models and options the Session's session offers.
//!
//! A Session whose process stops while it waits idle, or whose Provider is relaunched under it,
//! finds both where it left them; a Session deleted takes both with it
//! ([`crate::provider::ProviderRuntime::forget_session`]); and a Server stopping forgets them
//! all, since nothing here is ever written anywhere.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex as StdMutex},
};

use super::{catalog::Surface, permission::Scope};
use crate::protocol::SessionId;

/// Every Session's memory on one runtime, by the Shaman Session it belongs to.
#[derive(Clone, Default)]
pub(super) struct SessionMemory(Arc<StdMutex<HashMap<SessionId, Kept>>>);

/// What is kept of one Session.
#[derive(Default)]
struct Kept {
    allowed: HashSet<Scope>,
    surface: Option<Surface>,
}

impl SessionMemory {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, Kept>> {
        self.0
            .lock()
            .expect("ACP Session memory lock is not poisoned")
    }

    /// Whether the Session has been allowed `scope`.
    pub(super) fn allows(&self, session_id: SessionId, scope: &Scope) -> bool {
        self.lock()
            .get(&session_id)
            .is_some_and(|kept| kept.allowed.contains(scope))
    }

    /// Allows `scope` in the Session from now on.
    pub(super) fn allow(&self, session_id: SessionId, scope: Scope) {
        self.lock()
            .entry(session_id)
            .or_default()
            .allowed
            .insert(scope);
    }

    /// The last the Session's Provider said of its Models and options, where it has said any.
    pub(super) fn surface(&self, session_id: SessionId) -> Option<Surface> {
        self.lock().get(&session_id)?.surface.clone()
    }

    /// Keeps `surface` as the last the Session's Provider said of its Models and options.
    pub(super) fn keep_surface(&self, session_id: SessionId, surface: &Surface) {
        self.lock().entry(session_id).or_default().surface = Some(surface.clone());
    }

    /// Lets go of everything kept of the Session.
    pub(super) fn forget(&self, session_id: SessionId) {
        self.lock().remove(&session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowances_are_kept_for_each_session_apart_until_it_is_forgotten() {
        let memory = SessionMemory::default();
        let (one, two) = (SessionId::new(), SessionId::new());
        memory.allow(one, Scope::Reads);

        assert!(memory.allows(one, &Scope::Reads));
        assert!(!memory.allows(one, &Scope::Searches));
        assert!(!memory.allows(two, &Scope::Reads));

        memory.forget(one);
        assert!(
            !memory.allows(one, &Scope::Reads),
            "a Session gone takes its allowances"
        );
    }
}
