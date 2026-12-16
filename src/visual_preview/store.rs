//! In-memory, session-scoped store for unpublished visual previews.
//!
//! Unpublished previews remain private to the authoring workflow:
//! - every preview ID is bound to the exact Session that produced it, so no
//!   other Session can inspect or consume it;
//! - unpublished previews are discarded when their Session's Turn settles or
//!   when their Session is deleted;
//! - abandoned previews expire against the Server's injectable [`ServerClock`].

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use crate::{
    clock::ServerClock,
    protocol::{PreviewId, SessionId, SessionTimestamp, TurnId},
};

/// Maximum number of unpublished previews kept per Session at once.
const MAX_PREVIEWS_PER_SESSION: usize = 16;

/// Maximum total unpublished previews kept across the entire Server at once.
const MAX_PREVIEWS_TOTAL: usize = 128;

/// One unpublished preview stored privately on the owning Server until either
/// consumed by publication (future `#1223`), discarded at Turn settlement, or
/// expired as abandoned work.
#[derive(Clone, Debug)]
pub struct StoredPreview {
    pub id: PreviewId,
    pub session_id: SessionId,
    pub turn_id: Option<TurnId>,
    pub html: Arc<str>,
    pub png: Arc<[u8]>,
    pub viewport_width: u32,
    pub content_width: u32,
    pub content_height: u32,
    pub captured_height: u32,
    pub truncated: bool,
    pub horizontal_overflow: bool,
    pub created_at: SessionTimestamp,
}

#[derive(Clone)]
pub(crate) struct PreviewStore {
    inner: Arc<Mutex<HashMap<PreviewId, StoredPreview>>>,
    clock: ServerClock,
    ttl: Duration,
}

impl PreviewStore {
    pub(crate) fn new(clock: ServerClock, ttl: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            clock,
            ttl,
        }
    }

    /// Inserts a newly captured preview, pruning expired previews first and
    /// bounding both per-Session and Server-wide counts.
    pub(crate) fn insert(&self, preview: StoredPreview) {
        let now = self.clock.now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired_locked(&mut guard, now, self.ttl);

        // Enforce per-session bound by evicting the oldest entries for this session.
        let session_id = preview.session_id;
        evict_oldest_matching(
            &mut guard,
            |entry| entry.session_id == session_id,
            MAX_PREVIEWS_PER_SESSION.saturating_sub(1),
        );
        // Enforce global bound across all sessions.
        evict_oldest_matching(&mut guard, |_| true, MAX_PREVIEWS_TOTAL.saturating_sub(1));

        guard.insert(preview.id.clone(), preview);
    }

    /// Returns a stored preview if and only if it belongs to `session_id` and
    /// has not expired.
    pub(crate) fn get(
        &self,
        session_id: SessionId,
        preview_id: &PreviewId,
    ) -> Option<StoredPreview> {
        let now = self.clock.now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired_locked(&mut guard, now, self.ttl);
        guard
            .get(preview_id)
            .filter(|entry| entry.session_id == session_id)
            .cloned()
    }

    /// Removes and returns a stored preview if and only if it belongs to
    /// `session_id` and has not expired.
    pub(crate) fn take(
        &self,
        session_id: SessionId,
        preview_id: &PreviewId,
    ) -> Option<StoredPreview> {
        let now = self.clock.now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired_locked(&mut guard, now, self.ttl);
        let owned = guard
            .get(preview_id)
            .is_some_and(|entry| entry.session_id == session_id);
        if owned {
            guard.remove(preview_id)
        } else {
            None
        }
    }

    /// Discards every unpublished preview belonging to `session_id` (called on
    /// Turn settlement and Session deletion). Returns the number discarded.
    pub(crate) fn discard_for_session(&self, session_id: SessionId) -> usize {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let before = guard.len();
        guard.retain(|_, entry| entry.session_id != session_id);
        before.saturating_sub(guard.len())
    }

    /// Expires abandoned unpublished previews older than `self.ttl` against the
    /// Server's clock. Returns the number expired.
    pub(crate) fn expire_abandoned(&self) -> usize {
        let now = self.clock.now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired_locked(&mut guard, now, self.ttl)
    }

    /// Count of live (non-expired) unpublished previews belonging to
    /// `session_id`.
    pub(crate) fn count_for_session(&self, session_id: SessionId) -> usize {
        let now = self.clock.now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired_locked(&mut guard, now, self.ttl);
        guard
            .values()
            .filter(|entry| entry.session_id == session_id)
            .count()
    }
}

fn prune_expired_locked(
    entries: &mut HashMap<PreviewId, StoredPreview>,
    now: SessionTimestamp,
    ttl: Duration,
) -> usize {
    let ttl_ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
    let before = entries.len();
    entries.retain(|_, entry| now.0.saturating_sub(entry.created_at.0) < ttl_ms);
    before.saturating_sub(entries.len())
}

fn evict_oldest_matching(
    entries: &mut HashMap<PreviewId, StoredPreview>,
    predicate: impl Fn(&StoredPreview) -> bool,
    keep_at_most: usize,
) {
    let mut matching: Vec<(PreviewId, SessionTimestamp)> = entries
        .iter()
        .filter(|(_, entry)| predicate(entry))
        .map(|(id, entry)| (id.clone(), entry.created_at))
        .collect();
    if matching.len() <= keep_at_most {
        return;
    }
    matching.sort_by_key(|(_, created_at)| *created_at);
    let to_drop = matching.len() - keep_at_most;
    for (id, _) in matching.into_iter().take(to_drop) {
        entries.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_preview(session_id: SessionId, created_at: SessionTimestamp) -> StoredPreview {
        StoredPreview {
            id: PreviewId::fresh(),
            session_id,
            turn_id: Some(TurnId::new()),
            html: Arc::from("<p>hi</p>"),
            png: Arc::from(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'][..]),
            viewport_width: 760,
            content_width: 760,
            content_height: 200,
            captured_height: 200,
            truncated: false,
            horizontal_overflow: false,
            created_at,
        }
    }

    #[test]
    fn previews_are_session_scoped_discarded_on_settlement_and_expired_by_clock() {
        let (clock, hand) = ServerClock::manual();
        let store = PreviewStore::new(clock.clone(), Duration::from_secs(60));
        let session_a = SessionId::new();
        let session_b = SessionId::new();

        let p_a = sample_preview(session_a, clock.now());
        let p_b = sample_preview(session_b, clock.now());
        store.insert(p_a.clone());
        store.insert(p_b.clone());

        assert!(store.get(session_a, &p_a.id).is_some());
        assert!(
            store.get(session_b, &p_a.id).is_none(),
            "session B cannot access session A's preview ID"
        );
        assert!(
            store.take(session_b, &p_a.id).is_none(),
            "session B cannot consume session A's preview ID"
        );

        // Discarding session A leaves session B intact.
        assert_eq!(store.discard_for_session(session_a), 1);
        assert!(store.get(session_a, &p_a.id).is_none());
        assert!(store.get(session_b, &p_b.id).is_some());

        // Advancing past TTL expires abandoned session B preview.
        hand.advance(Duration::from_secs(60));
        assert_eq!(store.expire_abandoned(), 1);
        assert!(store.get(session_b, &p_b.id).is_none());
    }
}
