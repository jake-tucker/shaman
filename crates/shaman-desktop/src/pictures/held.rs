//! Images fetched through a Server, held in memory alone: their bytes up to a budget, least recently shown dropped
//! first, what Rune decoded of each, the fetches in flight and those that came to nothing. A Transcript's pictures
//! ([`super::PictureStore`]) and a Forge's images ([`crate::forge_media`]) are each held in one of their own.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::Arc;

use rune::{Image, ImageCache, ImageLimits};
use shaman_client_model::forge_media::MediaRetry;
use shaman_client_model::pictures::ByteCache;
use shaman_protocol::SessionTimestamp;

/// The most images remembered as not fetched yet, each of which is asked for again in any case: past it the one longest
/// so is forgotten.
const LAPSING_FAILURES_KEPT: usize = 512;

/// The most remembered as coming to nothing for good, each of which cost a fetch to learn and would cost another to
/// learn again. So many are some megabytes of addresses; past it the one longest so, of those not in view, is forgotten.
const LASTING_FAILURES_KEPT: usize = 16_384;

/// What the view draws for an image right now.
pub(crate) enum PictureState<'a> {
    Ready(&'a Image),
    Failed,
    Loading,
}

/// How the images held are decoded.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Decoding {
    /// Whole, each kept decoded for as long as its bytes are held.
    Whole,
    /// Each to a preview, for images that may be as large as their author likes.
    Previews {
        /// The most a preview's longer side measures, in pixels.
        side: f32,
        /// What an image may measure at all, read from its header before any of it is decoded.
        limits: ImageLimits,
        /// The most bytes the previews take between them, but for those in view, which are all kept whatever they take.
        /// Past it those least recently shown are let go, and decoded again from the bytes held as they are next shown.
        budget: usize,
    },
}

struct Decoded {
    image: Image,
    ready_reported: bool,
    /// When it was last shown, counted in showings.
    shown: u64,
}

/// What an image that came to nothing is remembered by.
struct Failure {
    retry: MediaRetry,
    /// How many times running it has.
    times: u32,
    /// When it last did, counted in failures.
    at: u64,
}

/// Images keyed by `K`, each fetched under a request `R` of its own.
pub(crate) struct HeldImages<K, R> {
    bytes: ByteCache<K>,
    cache: ImageCache,
    decoding: Decoding,
    decoded: HashMap<K, Decoded>,
    fetching: HashMap<R, K>,
    failed: HashMap<K, Failure>,
    /// What was in view as it was last said ([`Self::show_only`]): never let go for want of room, since it would only be
    /// wanted again as it is next drawn.
    in_view: HashSet<K>,
    number: fn(u64) -> R,
    next_request: u64,
    showings: u64,
    failures: u64,
    revision: u64,
}

impl<K: Clone + Eq + Hash, R: Copy + Eq + Hash> HeldImages<K, R> {
    /// Holds none yet, and at most `budget` bytes as they were fetched, decoding each as `decoding` says; `number` makes
    /// the request each fetch is asked under.
    pub(crate) fn new(budget: usize, decoding: Decoding, number: fn(u64) -> R) -> Self {
        Self {
            bytes: ByteCache::with_budget(budget),
            cache: ImageCache::new(Arc::new(|| {})),
            decoding,
            decoded: HashMap::new(),
            fetching: HashMap::new(),
            failed: HashMap::new(),
            in_view: HashSet::new(),
            number,
            next_request: 1,
            showings: 0,
            failures: 0,
            revision: 0,
        }
    }

    /// Decodes on `cache` from here on, which wakes the window as it finishes, and decodes again what is held already
    /// (seeded by a debug scene, say).
    pub(crate) fn attach_cache(&mut self, cache: ImageCache) {
        self.cache = cache;
        let ids: Vec<(K, bool)> = self
            .decoded
            .iter()
            .map(|(id, entry)| (id.clone(), entry.ready_reported))
            .collect();
        for (id, was_ready) in ids {
            if let Some(bytes) = self.bytes.peek(&id).cloned() {
                let image = self.decode(bytes);
                if was_ready {
                    let _ = image.wait();
                }
                self.keep_decoded(id, image);
            }
        }
    }

    pub(crate) fn cache(&self) -> &ImageCache {
        &self.cache
    }

    fn decode(&self, bytes: Arc<[u8]>) -> Image {
        match self.decoding {
            Decoding::Whole => self.cache.load(bytes),
            Decoding::Previews { side, limits, .. } => {
                self.cache.load_scaled_with_limits(bytes, side, 1.0, limits)
            }
        }
    }

    fn keep_decoded(&mut self, id: K, image: Image) {
        self.showings += 1;
        self.decoded.insert(
            id,
            Decoded {
                ready_reported: image.is_ready(),
                image,
                shown: self.showings,
            },
        );
        self.trim_decoded();
    }

    /// Lets go of the previews least recently shown until what is left is within their budget, or is all in view.
    fn trim_decoded(&mut self) {
        let Decoding::Previews { budget, .. } = self.decoding else {
            return;
        };
        let mut taken: usize = self
            .decoded
            .values()
            .map(|entry| entry.image.decoded_bytes())
            .sum();
        while taken > budget {
            let oldest = self
                .decoded
                .iter()
                .filter(|(id, entry)| entry.image.is_ready() && !self.in_view.contains(*id))
                .min_by_key(|(_, entry)| entry.shown)
                .map(|(id, _)| id.clone());
            let Some(let_go) = oldest.and_then(|id| self.decoded.remove(&id)) else {
                return;
            };
            taken = taken.saturating_sub(let_go.image.decoded_bytes());
            self.changed();
        }
    }

    /// Moves whenever what is drawn of any image may have.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// What is drawn of `id`. One that failed stays so while it is fetched again, until that comes to something.
    pub(crate) fn state_of(&self, id: &K) -> PictureState<'_> {
        if self.failed.contains_key(id) {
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

    /// `id`'s bytes as they were fetched, where they are held.
    pub(crate) fn bytes_of(&self, id: &K) -> Option<Arc<[u8]>> {
        self.bytes.peek(id).cloned()
    }

    /// Every fetch in flight, which the runtime is told to keep.
    pub(crate) fn awaited(&self) -> HashSet<R> {
        self.fetching.keys().copied().collect()
    }

    /// What `request` fetches, where its answer is still waited on.
    pub(crate) fn awaits(&self, request: R) -> Option<&K> {
        self.fetching.get(&request)
    }

    /// How many times running `id` has come to nothing.
    pub(crate) fn times_failed(&self, id: &K) -> u32 {
        self.failed.get(id).map_or(0, |failure| failure.times)
    }

    /// Marks `id` as the most recently shown, answering whether there is something of it to draw or to decode.
    pub(crate) fn show(&mut self, id: &K) -> bool {
        let held = self.bytes.touch(id);
        self.showings += 1;
        if let Some(entry) = self.decoded.get_mut(id) {
            entry.shown = self.showings;
            return true;
        }
        if held && let Some(bytes) = self.bytes_of(id) {
            let image = self.decode(bytes);
            self.keep_decoded(id.clone(), image);
            self.changed();
        }
        held
    }

    /// Takes `shown` as all that is in view, fetching nothing of it.
    pub(crate) fn say_in_view(&mut self, shown: impl IntoIterator<Item = K>) {
        self.in_view = shown.into_iter().collect();
        self.trim_decoded();
    }

    /// Takes `shown` as all that is in view, at `now`, and marks each as shown, answering the request to fetch each
    /// under that [`Self::want`] answers. What left the view is let go as room is wanted.
    pub(crate) fn show_only(
        &mut self,
        shown: impl IntoIterator<Item = K>,
        now: SessionTimestamp,
    ) -> Vec<(R, K)> {
        let shown: Vec<K> = shown.into_iter().collect();
        self.in_view = shown.iter().cloned().collect();
        let wanted = shown
            .into_iter()
            .filter_map(|id| Some((self.want(&id, now)?, id)))
            .collect();
        self.trim_decoded();
        wanted
    }

    /// The requests to fetch under what is in view and may be asked for at `now` as it might not before: what could not
    /// be fetched and has waited long enough, or was owed by a run that ended.
    pub(crate) fn show_again(&mut self, now: SessionTimestamp) -> Vec<(R, K)> {
        let missing: Vec<K> = self
            .in_view
            .iter()
            .filter(|id| !self.decoded.contains_key(*id) && !self.waits(id, now))
            .cloned()
            .collect();
        missing
            .into_iter()
            .filter_map(|id| Some((self.want(&id, now)?, id)))
            .collect()
    }

    /// The next moment after `now` something in view may be asked for again.
    pub(crate) fn next_retry(&self, now: SessionTimestamp) -> Option<SessionTimestamp> {
        self.in_view
            .iter()
            .filter_map(|id| match self.failed.get(id)?.retry {
                MediaRetry::From(at) if at.0 > now.0 => Some(at),
                MediaRetry::From(_) | MediaRetry::Never => None,
            })
            .min_by_key(|at| at.0)
    }

    /// Whether `id` came to nothing and is not to be asked for again at `now`.
    fn waits(&self, id: &K, now: SessionTimestamp) -> bool {
        self.failed
            .get(id)
            .is_some_and(|failure| match failure.retry {
                MediaRetry::Never => true,
                MediaRetry::From(at) => now.0 < at.0,
            })
    }

    /// Marks `id` as shown at `now`, answering the request to fetch it under where it is neither held, on its way, nor
    /// one that came to nothing and is not yet to be asked for again.
    pub(crate) fn want(&mut self, id: &K, now: SessionTimestamp) -> Option<R> {
        if self.show(id)
            || self.waits(id, now)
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

    /// Re-keys cached bytes, decoded images, in-flight fetches, failures, and
    /// visible entries (for example when paired Remotes are renamed).
    pub(crate) fn rekey(&mut self, mut remap: impl FnMut(&mut K)) {
        self.bytes.rekey(&mut remap);
        self.decoded = self
            .decoded
            .drain()
            .map(|(mut key, value)| {
                remap(&mut key);
                (key, value)
            })
            .collect();
        for key in self.fetching.values_mut() {
            remap(key);
        }
        self.failed = self
            .failed
            .drain()
            .map(|(mut key, value)| {
                remap(&mut key);
                (key, value)
            })
            .collect();
        self.in_view = self
            .in_view
            .drain()
            .map(|mut key| {
                remap(&mut key);
                key
            })
            .collect();
        self.changed();
    }

    /// Lands what `request` fetched, or when it may be fetched again where it fetched nothing, answering whether it was
    /// still waited on.
    pub(crate) fn land(&mut self, request: R, fetched: Result<Arc<[u8]>, MediaRetry>) -> bool {
        let Some(id) = self.fetching.remove(&request) else {
            return false;
        };
        match fetched {
            Ok(bytes) => self.hold(id, bytes, None),
            Err(retry) => {
                self.fail(id, retry);
                self.changed();
            }
        }
        true
    }

    /// Holds `bytes` as `id`'s, drawn as `decoded` already shows them where it does. What they push past the budget is
    /// dropped, with what was decoded of it but for what is in view.
    pub(crate) fn hold(&mut self, id: K, bytes: Arc<[u8]>, decoded: Option<Image>) {
        for old in self.bytes.insert(id.clone(), bytes.clone()) {
            if !self.in_view.contains(&old) {
                self.decoded.remove(&old);
            }
        }
        if self.bytes.contains(&id) {
            let image = decoded.unwrap_or_else(|| self.decode(bytes));
            if image.error().is_some() {
                self.fail(id, MediaRetry::Never);
            } else {
                self.failed.remove(&id);
                self.keep_decoded(id, image);
            }
        } else {
            self.fail(id, MediaRetry::Never);
        }
        self.changed();
    }

    /// Remembers that `id` came to nothing, forgetting the one that did so longest ago where too many have, of those as
    /// lasting as it is: one that would only come to the same is never asked for again to make room for one that lapses.
    fn fail(&mut self, id: K, retry: MediaRetry) {
        self.bytes.remove(&id);
        self.decoded.remove(&id);
        self.failures += 1;
        let failure = Failure {
            retry,
            times: self.times_failed(&id).saturating_add(1),
            at: self.failures,
        };
        self.failed.insert(id, failure);
        let lasting = retry == MediaRetry::Never;
        let alike = |failure: &Failure| (failure.retry == MediaRetry::Never) == lasting;
        let most = if lasting {
            LASTING_FAILURES_KEPT
        } else {
            LAPSING_FAILURES_KEPT
        };
        if self.failed.len() <= most
            || self
                .failed
                .values()
                .filter(|failure| alike(failure))
                .count()
                <= most
        {
            return;
        }
        let oldest = self
            .failed
            .iter()
            .filter(|(id, failure)| alike(failure) && !self.in_view.contains(*id))
            .min_by_key(|(_, failure)| failure.at)
            .map(|(id, _)| id.clone());
        if let Some(oldest) = oldest {
            self.failed.remove(&oldest);
        }
    }

    /// Notes the decodes that finished since the last frame, answering whether any did. One that cannot be drawn, or is
    /// larger than one may be, comes to nothing for good.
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
            self.fail(id, MediaRetry::Never);
        }
        if changed {
            self.trim_decoded();
            self.changed();
        }
        changed
    }

    /// Forgets every fetch in flight, as the run that would answer them ends, so the next fetches them afresh, and with
    /// them whatever a Server that may be another by then could not give.
    pub(crate) fn end_run(&mut self) {
        self.fetching.clear();
        let kept = self.failed.len();
        self.failed
            .retain(|_, failure| failure.retry == MediaRetry::Never);
        if self.failed.len() != kept {
            self.changed();
        }
    }

    /// Holds `bytes` as `id`'s and waits for Rune to decode them, so a debug scene (`--snap`) and a fixture test draw
    /// them on frame zero.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn seed_ready(&mut self, id: K, bytes: Vec<u8>) {
        let bytes: Arc<[u8]> = Arc::from(bytes);
        let image = self.decode(bytes.clone());
        let _ = image.wait();
        self.hold(id, bytes, Some(image));
    }

    /// Has `id` come to nothing, for a debug scene or a test.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn seed_failed(&mut self, id: K) {
        self.fail(id, MediaRetry::Never);
        self.changed();
    }
}

#[cfg(test)]
impl<K: Clone + Eq + Hash, R: Copy + Eq + Hash> HeldImages<K, R> {
    pub(crate) fn wait_all_decoded(&mut self) {
        for entry in self.decoded.values_mut() {
            let _ = entry.image.wait();
            entry.ready_reported = false;
        }
        self.poll_decoded();
        self.changed();
    }

    pub(crate) fn set_budget(&mut self, budget: usize) {
        self.bytes = ByteCache::with_budget(budget);
        self.decoded.clear();
        self.changed();
    }

    pub(crate) fn set_preview_budget(&mut self, bytes: usize) {
        if let Decoding::Previews { budget, .. } = &mut self.decoding {
            *budget = bytes;
        }
    }

    pub(crate) fn budget(&self) -> usize {
        self.bytes.budget()
    }

    pub(crate) fn total_bytes(&self) -> usize {
        self.bytes.total_bytes()
    }

    /// What the images decoded take between them.
    pub(crate) fn decoded_bytes(&self) -> usize {
        self.decoded
            .values()
            .map(|entry| entry.image.decoded_bytes())
            .sum()
    }

    pub(crate) fn failures(&self) -> usize {
        self.failed.len()
    }

    pub(crate) fn contains(&self, id: &K) -> bool {
        self.bytes.contains(id)
    }

    pub(crate) fn image(&self, id: &K) -> Option<&Image> {
        self.decoded.get(id).map(|entry| &entry.image)
    }
}
