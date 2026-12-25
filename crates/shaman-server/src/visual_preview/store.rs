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

use bytes::Bytes;

use crate::{
    clock::ServerClock,
    protocol::{PreviewId, SessionId, SessionTimestamp, TurnId},
};

/// Maximum number of unpublished previews kept per Session at once.
const MAX_PREVIEWS_PER_SESSION: usize = 16;

/// Maximum total unpublished previews kept across the entire Server at once.
const MAX_PREVIEWS_TOTAL: usize = 128;

/// Distinguishes authored embedded assets from server-bundled library assets so
/// bundled libraries stay outside the 25 MiB authored document allowance and
/// licence notices stay out of the untrusted preview page while still being
/// bound on publication for offline export.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CapturedAssetKind {
    /// Local PNG, JPEG, GIF, or WebP image embedded from the caller's scope.
    EmbeddedImage,
    /// Verified runtime file (script, module, stylesheet, font, etc.) from a
    /// server-bundled library requested by the document.
    BundledLibraryRuntime,
    /// Pinned licence notice for a requested bundled library, persisted on
    /// publication for standalone export and not served to the preview page.
    BundledLibraryLicense,
}

/// One captured asset held beside an unpublished preview (for example, an
/// embedded local image or a pinned bundled library asset) so publication
/// persists the exact previewed bytes without rereading the filesystem.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapturedVisualAsset {
    pub key: String,
    pub content_hash: String,
    pub mime_type: String,
    pub bytes: Bytes,
    pub kind: CapturedAssetKind,
}

impl CapturedVisualAsset {
    /// Whether this asset counts toward the 25 MiB authored document allowance.
    /// Bundled libraries and their licence notices stay outside that allowance.
    pub const fn counts_toward_authored_limit(&self) -> bool {
        matches!(self.kind, CapturedAssetKind::EmbeddedImage)
    }

    /// Whether this asset is served to the isolated preview page over CDP.
    pub const fn served_in_preview(&self) -> bool {
        matches!(
            self.kind,
            CapturedAssetKind::EmbeddedImage | CapturedAssetKind::BundledLibraryRuntime
        )
    }
}

/// One unpublished preview stored privately on the owning Server until either
/// consumed by publication (`#1223`), discarded at Turn settlement, or
/// expired as abandoned work.
#[derive(Clone, Debug)]
pub struct StoredPreview {
    pub id: PreviewId,
    pub session_id: SessionId,
    pub turn_id: Option<TurnId>,
    pub html: Arc<str>,
    pub png: Arc<[u8]>,
    pub assets: Vec<CapturedVisualAsset>,
    pub viewport_width: u32,
    pub content_width: u32,
    pub content_height: u32,
    pub captured_height: u32,
    pub truncated: bool,
    pub horizontal_overflow: bool,
    pub created_at: SessionTimestamp,
}

struct StoreInner {
    entries: HashMap<PreviewId, StoredPreview>,
    /// Monotonic discard generation per Session, incremented whenever
    /// `discard_for_session` runs (Turn settlement or Session deletion).
    /// Renders that started under an older generation are discarded on
    /// completion instead of lingering until TTL expiry.
    generations: HashMap<SessionId, (u64, SessionTimestamp)>,
    /// Count of in-flight preview renders per Session so `prune_expired_locked`
    /// never evicts a Session's generation counter while a render is active.
    in_flight: HashMap<SessionId, usize>,
}

/// RAII guard keeping a Session's generation counter pinned while a preview
/// render is in flight.
pub(crate) struct InFlightRenderGuard {
    inner: Arc<Mutex<StoreInner>>,
    session_id: SessionId,
}

impl Drop for InFlightRenderGuard {
    fn drop(&mut self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = guard.in_flight.get_mut(&self.session_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                guard.in_flight.remove(&self.session_id);
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct PreviewStore {
    inner: Arc<Mutex<StoreInner>>,
    clock: ServerClock,
    ttl: Duration,
}

impl PreviewStore {
    pub(crate) fn new(clock: ServerClock, ttl: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(StoreInner {
                entries: HashMap::new(),
                generations: HashMap::new(),
                in_flight: HashMap::new(),
            })),
            clock,
            ttl,
        }
    }

    /// Marks a render as in flight for `session_id` and returns an RAII guard
    /// alongside the Session's current discard generation. While the guard is
    /// held, `prune_expired_locked` preserves the Session's generation entry so
    /// a TTL sweep cannot cause a live render to be falsely dropped.
    pub(crate) fn begin_render(&self, session_id: SessionId) -> (InFlightRenderGuard, u64) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        *guard.in_flight.entry(session_id).or_insert(0) += 1;
        let generation = guard
            .generations
            .get(&session_id)
            .map_or(0, |(generation, _)| *generation);
        (
            InFlightRenderGuard {
                inner: Arc::clone(&self.inner),
                session_id,
            },
            generation,
        )
    }

    /// Inserts a newly captured preview only if `session_id` has not been
    /// discarded since `expected_generation` was sampled. Returns `true` if
    /// stored, or `false` if discarded as stale.
    pub(crate) fn insert_if_generation(
        &self,
        preview: StoredPreview,
        expected_generation: u64,
    ) -> bool {
        let now = self.clock.now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired_locked(&mut guard, now, self.ttl);

        let session_id = preview.session_id;
        let current_generation = guard
            .generations
            .get(&session_id)
            .map_or(0, |(generation, _)| *generation);
        if current_generation != expected_generation {
            return false;
        }

        // Enforce per-session bound by evicting the oldest entries for this session.
        evict_oldest_matching(
            &mut guard.entries,
            |entry| entry.session_id == session_id,
            MAX_PREVIEWS_PER_SESSION.saturating_sub(1),
        );
        // Enforce global bound across all sessions.
        evict_oldest_matching(
            &mut guard.entries,
            |_| true,
            MAX_PREVIEWS_TOTAL.saturating_sub(1),
        );

        guard.entries.insert(preview.id.clone(), preview);
        true
    }

    /// Inserts a newly captured preview unconditionally (for unit tests).
    #[cfg(test)]
    pub(crate) fn insert(&self, preview: StoredPreview) {
        let (_guard, generation) = self.begin_render(preview.session_id);
        let _ = self.insert_if_generation(preview, generation);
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
            .entries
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
        self.take_with_generation(session_id, preview_id)
            .map(|(preview, _)| preview)
    }

    /// Removes and returns a stored preview along with its session's current
    /// discard generation, if and only if it belongs to `session_id` and has
    /// not expired. Callers can restore the preview with
    /// [`Self::insert_if_generation`] if a downstream commit fails while the
    /// turn is still live.
    pub(crate) fn take_with_generation(
        &self,
        session_id: SessionId,
        preview_id: &PreviewId,
    ) -> Option<(StoredPreview, u64)> {
        let now = self.clock.now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired_locked(&mut guard, now, self.ttl);
        let owned = guard
            .entries
            .get(preview_id)
            .is_some_and(|entry| entry.session_id == session_id);
        if owned {
            let generation = guard
                .generations
                .get(&session_id)
                .map_or(0, |(generation, _)| *generation);
            guard
                .entries
                .remove(preview_id)
                .map(|preview| (preview, generation))
        } else {
            None
        }
    }

    /// Discards every unpublished preview belonging to `session_id` (called on
    /// Turn settlement and Session deletion) and advances its discard
    /// generation so in-flight renders cannot store stale previews afterwards.
    pub(crate) fn discard_for_session(&self, session_id: SessionId) -> usize {
        let now = self.clock.now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.generations.entry(session_id).or_insert((0, now));
        entry.0 = entry.0.wrapping_add(1);
        entry.1 = now;
        let before = guard.entries.len();
        guard
            .entries
            .retain(|_, preview| preview.session_id != session_id);
        before.saturating_sub(guard.entries.len())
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
            .entries
            .values()
            .filter(|entry| entry.session_id == session_id)
            .count()
    }
}

fn prune_expired_locked(inner: &mut StoreInner, now: SessionTimestamp, ttl: Duration) -> usize {
    let ttl_ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
    let before = inner.entries.len();
    inner
        .entries
        .retain(|_, entry| now.0.saturating_sub(entry.created_at.0) < ttl_ms);
    inner.generations.retain(|session_id, (_, updated_at)| {
        now.0.saturating_sub(updated_at.0) < ttl_ms
            || inner.in_flight.get(session_id).copied().unwrap_or(0) > 0
            || inner
                .entries
                .values()
                .any(|entry| entry.session_id == *session_id)
    });
    before.saturating_sub(inner.entries.len())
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
            assets: Vec::new(),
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

    #[test]
    fn in_flight_render_survives_ttl_sweep_of_previous_discard_generation() {
        let (clock, hand) = ServerClock::manual();
        let store = PreviewStore::new(clock.clone(), Duration::from_secs(60));
        let session = SessionId::new();

        // Previous turn settled at t=0, bumping generation to 1.
        assert_eq!(store.discard_for_session(session), 0);

        // Just before the TTL of that discard record, a new render starts.
        hand.advance(Duration::from_secs(59));
        let (guard, start_gen) = store.begin_render(session);
        assert_eq!(start_gen, 1);

        // Clock crosses TTL and a sweep runs while the render is still in flight.
        hand.advance(Duration::from_secs(2));
        store.expire_abandoned();

        // Render completes: generation was pinned by the in-flight guard, so it stores cleanly.
        let preview = sample_preview(session, clock.now());
        let id = preview.id.clone();
        assert!(store.insert_if_generation(preview, start_gen));
        drop(guard);
        assert!(store.get(session, &id).is_some());
    }
}
