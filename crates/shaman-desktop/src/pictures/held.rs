//! Images fetched through a Server, held in memory alone: their bytes up to a budget, least recently shown dropped
//! first, what Rune decoded of each, the fetches in flight and those that came to nothing. A Transcript's pictures
//! ([`super::PictureStore`]) and a Forge's images ([`crate::forge_media`]) are each held in one of their own.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::Arc;

use rune::{Image, ImageCache};
use shaman_client_model::pictures::ByteCache;

/// What the view draws for an image right now.
pub(crate) enum PictureState<'a> {
    Ready(&'a Image),
    Failed,
    Loading,
}

struct Decoded {
    image: Image,
    ready_reported: bool,
}

impl Decoded {
    fn of(image: Image) -> Self {
        let ready_reported = image.is_ready();
        Self {
            image,
            ready_reported,
        }
    }
}

/// Images keyed by `K`, each fetched under a request `R` of its own.
pub(crate) struct HeldImages<K, R> {
    bytes: ByteCache<K>,
    cache: ImageCache,
    decoded: HashMap<K, Decoded>,
    fetching: HashMap<R, K>,
    failed: HashSet<K>,
    number: fn(u64) -> R,
    next_request: u64,
    revision: u64,
}

impl<K: Clone + Eq + Hash, R: Copy + Eq + Hash> HeldImages<K, R> {
    /// Holds none yet, and at most `budget` bytes; `number` makes the request each fetch is asked under.
    pub(crate) fn with_budget(budget: usize, number: fn(u64) -> R) -> Self {
        Self {
            bytes: ByteCache::with_budget(budget),
            cache: ImageCache::new(Arc::new(|| {})),
            decoded: HashMap::new(),
            fetching: HashMap::new(),
            failed: HashSet::new(),
            number,
            next_request: 1,
            revision: 0,
        }
    }

    /// Decodes on `cache` from here on, which wakes the window as it finishes, and decodes again what is held already
    /// (seeded by a debug scene, say).
    pub(crate) fn attach_cache(&mut self, cache: ImageCache) {
        self.cache = cache;
        let ids: Vec<K> = self.decoded.keys().cloned().collect();
        for id in ids {
            if let Some(bytes) = self.bytes.peek(&id).cloned() {
                let was_ready = self
                    .decoded
                    .get(&id)
                    .is_some_and(|entry| entry.ready_reported);
                let image = self.cache.load(bytes);
                if was_ready {
                    let _ = image.wait();
                }
                self.decoded.insert(id, Decoded::of(image));
            }
        }
    }

    pub(crate) fn cache(&self) -> &ImageCache {
        &self.cache
    }

    /// Moves whenever what is drawn of any image may have.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub(crate) fn state_of(&self, id: &K) -> PictureState<'_> {
        if self.failed.contains(id) {
            return PictureState::Failed;
        }
        if let Some(entry) = self.decoded.get(id)
            && entry.image.is_ready()
        {
            if entry.image.error().is_some() {
                return PictureState::Failed;
            }
            return PictureState::Ready(&entry.image);
        }
        PictureState::Loading
    }

    /// Every fetch in flight, which the runtime is told to keep.
    pub(crate) fn awaited(&self) -> HashSet<R> {
        self.fetching.keys().copied().collect()
    }

    /// What `request` fetches, where its answer is still waited on.
    pub(crate) fn awaits(&self, request: R) -> Option<&K> {
        self.fetching.get(&request)
    }

    /// Marks `id` as the most recently shown, answering whether its bytes are held.
    pub(crate) fn show(&mut self, id: &K) -> bool {
        if !self.bytes.touch(id) {
            return false;
        }
        if !self.decoded.contains_key(id)
            && let Some(bytes) = self.bytes.peek(id).cloned()
        {
            let image = self.cache.load(bytes);
            self.decoded.insert(id.clone(), Decoded::of(image));
            self.changed();
        }
        true
    }

    /// Marks `id` as shown, answering the request to fetch it under where it is neither held, on its way, nor one
    /// that came to nothing.
    pub(crate) fn want(&mut self, id: &K) -> Option<R> {
        if self.show(id)
            || self.failed.contains(id)
            || self.fetching.values().any(|fetched| fetched == id)
        {
            return None;
        }
        let request = (self.number)(self.next_request);
        self.next_request = self.next_request.wrapping_add(1);
        self.fetching.insert(request, id.clone());
        Some(request)
    }

    /// Forgets what `id` came to, so it is fetched afresh.
    pub(crate) fn forget(&mut self, id: &K) {
        self.failed.remove(id);
        self.decoded.remove(id);
        self.bytes.remove(id);
        self.changed();
    }

    /// Lands what `request` fetched, or that it fetched nothing, answering whether it was still waited on.
    pub(crate) fn land(&mut self, request: R, bytes: Option<Arc<[u8]>>) -> bool {
        let Some(id) = self.fetching.remove(&request) else {
            return false;
        };
        match bytes {
            Some(bytes) => self.hold(id, bytes, None),
            None => {
                self.failed.insert(id);
                self.changed();
            }
        }
        true
    }

    /// Holds `bytes` as `id`'s, drawn as `decoded` already shows them where it does. What they push past the budget is
    /// dropped, with what was decoded of it.
    pub(crate) fn hold(&mut self, id: K, bytes: Arc<[u8]>, decoded: Option<Image>) {
        for old in self.bytes.insert(id.clone(), bytes.clone()) {
            self.decoded.remove(&old);
        }
        self.failed.remove(&id);
        if self.bytes.contains(&id) {
            let image = decoded.unwrap_or_else(|| self.cache.load(bytes));
            if image.error().is_some() {
                self.fail(id);
            } else {
                self.decoded.insert(id, Decoded::of(image));
            }
        } else {
            self.failed.insert(id);
        }
        self.changed();
    }

    fn fail(&mut self, id: K) {
        self.bytes.remove(&id);
        self.decoded.remove(&id);
        self.failed.insert(id);
    }

    /// Notes the decodes that finished since the last frame, answering whether any did.
    pub(crate) fn poll_decoded(&mut self) -> bool {
        let mut changed = false;
        let mut newly_failed = Vec::new();
        for (id, entry) in &mut self.decoded {
            if !entry.ready_reported && entry.image.is_ready() {
                entry.ready_reported = true;
                if entry.image.error().is_some() {
                    newly_failed.push(id.clone());
                }
                changed = true;
            }
        }
        for id in newly_failed {
            self.fail(id);
        }
        if changed {
            self.changed();
        }
        changed
    }

    /// Forgets every fetch in flight, as the run that would answer them ends, so the next fetches them afresh.
    pub(crate) fn clear_fetches(&mut self) {
        self.fetching.clear();
    }

    /// Holds `bytes` as `id`'s and waits for Rune to decode them, so a debug scene (`--snap`) and a fixture test draw
    /// them on frame zero.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn seed_ready(&mut self, id: K, bytes: Vec<u8>) {
        let bytes: Arc<[u8]> = Arc::from(bytes);
        let image = self.cache.load(bytes.clone());
        let _ = image.wait();
        self.hold(id, bytes, Some(image));
    }

    /// Has `id` come to nothing, for a debug scene or a test.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn seed_failed(&mut self, id: K) {
        self.decoded.remove(&id);
        self.failed.insert(id);
        self.changed();
    }

    #[cfg(test)]
    pub(crate) fn wait_all_decoded(&mut self) {
        for entry in self.decoded.values_mut() {
            let _ = entry.image.wait();
            entry.ready_reported = false;
        }
        self.poll_decoded();
        self.changed();
    }

    #[cfg(test)]
    pub(crate) fn set_budget(&mut self, budget: usize) {
        self.bytes = ByteCache::with_budget(budget);
        self.decoded.clear();
        self.changed();
    }

    #[cfg(test)]
    pub(crate) fn budget(&self) -> usize {
        self.bytes.budget()
    }

    #[cfg(test)]
    pub(crate) fn total_bytes(&self) -> usize {
        self.bytes.total_bytes()
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, id: &K) -> bool {
        self.bytes.contains(id)
    }

    #[cfg(test)]
    pub(crate) fn image(&self, id: &K) -> Option<&Image> {
        self.decoded.get(id).map(|entry| &entry.image)
    }
}
