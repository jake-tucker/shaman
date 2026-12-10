//! Reads of a Forge kept in memory alone (ADR-0109): one read of a key under
//! way at once, however many ask; each answer kept for as long as what it
//! read stays fresh — seconds for checks, minutes for what was merged or
//! closed — and for ten minutes past that the last good answer: served at
//! once while it is read again behind it, where the reader asks for that and
//! nothing has invalidated it, and otherwise in place of a fresh read the
//! host refused for its rate limit or did not answer. A read the host
//! refuses outright — a credential refused, a want of permission, nothing
//! there — forgets the last good answer, as it no longer holds. Bumping an
//! epoch makes everything read before it stale at once. Nothing here is ever
//! written to disk.

use std::{
    collections::HashMap,
    future::Future,
    hash::Hash,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::{FutureExt as _, future::Shared};

use super::{
    ForgeError,
    held::{after, lock},
};
use crate::{
    clock::ServerClock,
    protocol::{ForgeErrorKind, SessionTimestamp},
};

/// How long reads of each kind are kept fresh.
pub mod ttl {
    use std::time::Duration;

    /// A pull request's checks, and a Watch's fingerprint of one.
    pub const CHECKS: Duration = Duration::from_secs(15);
    /// A listing.
    pub const LISTS: Duration = Duration::from_secs(30);
    /// An open pull request's or issue's detail.
    pub const OPEN_DETAIL: Duration = Duration::from_secs(60);
    /// What was merged or closed, which hardly changes again.
    pub const SETTLED: Duration = Duration::from_secs(10 * 60);
    /// How long the last good answer stands in, while it is read again or
    /// for a read that failed for the host's rate limit or its silence.
    pub const LAST_GOOD: Duration = Duration::from_secs(10 * 60);
}

/// How a cached read was answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cached<V> {
    /// By a read made now, or one still fresh.
    Fresh(V),
    /// By the last good answer, while a fresh read runs behind it.
    Revalidating(V),
    /// By the last good answer, the fresh read having failed as `because`
    /// says.
    Stale { value: V, because: ForgeError },
}

impl<V> Cached<V> {
    pub fn value(&self) -> &V {
        match self {
            Self::Fresh(value) | Self::Revalidating(value) | Self::Stale { value, .. } => value,
        }
    }

    pub fn into_value(self) -> V {
        match self {
            Self::Fresh(value) | Self::Revalidating(value) | Self::Stale { value, .. } => value,
        }
    }
}

type Flight<V> = Shared<Pin<Box<dyn Future<Output = Result<V, ForgeError>> + Send>>>;

/// A value read since the last invalidation, fresh until its time is up.
struct FreshValue<V> {
    value: V,
    read_at: SessionTimestamp,
    fresh_for: Duration,
    /// The epoch it was read in.
    epoch: u64,
}

/// The last value a read of its key answered.
#[derive(Clone)]
struct GoodValue<V> {
    value: V,
    read_at: SessionTimestamp,
    /// The epoch the read that answered it began in.
    epoch: u64,
    /// Whether its key was invalidated since, so it stands in only for a
    /// read that fails, never while one runs.
    invalidated: bool,
}

/// A read of a key under way.
struct Flying<V> {
    /// Which read it is, so only it lands as itself.
    number: u64,
    /// The epoch it began in.
    epoch: u64,
    flight: Flight<V>,
}

struct Entry<V> {
    fresh: Option<FreshValue<V>>,
    last_good: Option<GoodValue<V>>,
    flying: Option<Flying<V>>,
}

impl<V> Default for Entry<V> {
    fn default() -> Self {
        Self {
            fresh: None,
            last_good: None,
            flying: None,
        }
    }
}

struct State<K, V> {
    entries: HashMap<K, Entry<V>>,
    /// Moves on with every invalidation, so nothing read before it is fresh.
    epoch: u64,
    /// The last read's number.
    flights: u64,
}

/// Reads kept in memory by key.
pub struct ReadCache<K, V> {
    state: Arc<Mutex<State<K, V>>>,
    clock: ServerClock,
    capacity: usize,
    last_good: Duration,
}

impl<K, V> Clone for ReadCache<K, V> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
            clock: self.clock.clone(),
            capacity: self.capacity,
            last_good: self.last_good,
        }
    }
}

/// What a reader does with a value no longer fresh while it is read again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WhileReading {
    /// Waits for the read, answering the last good value only where it
    /// fails for the host's rate limit or silence.
    Wait,
    /// Answers the last good value at once, the read landing behind it.
    AnswerLastGood,
}

impl<K, V> ReadCache<K, V>
where
    K: Clone + Eq + Hash + Send + 'static,
    V: Clone + Send + Sync + 'static,
{
    /// A cache of at most `capacity` keys, reading time from `clock`, whose
    /// last good answers stand for `last_good`.
    pub fn new(clock: ServerClock, capacity: usize, last_good: Duration) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                entries: HashMap::new(),
                epoch: 0,
                flights: 0,
            })),
            clock,
            capacity,
            last_good,
        }
    }

    /// The value of `key`: kept, where it is still fresh and was read since
    /// the last invalidation; otherwise read by `load` — joining a read of
    /// it already under way — and kept for as long as `fresh_for` says of
    /// what it read. Where that read fails for the host's rate limit or its
    /// silence, the last good value read within the last-good window answers
    /// in its place.
    pub async fn get<F>(
        &self,
        key: K,
        fresh_for: impl Fn(&V) -> Duration + Clone + Send + 'static,
        load: impl FnOnce() -> F,
    ) -> Result<Cached<V>, ForgeError>
    where
        F: Future<Output = Result<V, ForgeError>> + Send + 'static,
    {
        self.read(key, fresh_for, load, WhileReading::Wait).await
    }

    /// The value of `key` as [`Self::get`] reads it, but stale while it
    /// revalidates: a value no longer fresh, read within the last-good
    /// window, is answered at once as [`Cached::Revalidating`] while `load`
    /// reads it again behind it — what a listing or a detail a person waits
    /// on is read by.
    pub async fn get_revalidating<F>(
        &self,
        key: K,
        fresh_for: impl Fn(&V) -> Duration + Clone + Send + 'static,
        load: impl FnOnce() -> F,
    ) -> Result<Cached<V>, ForgeError>
    where
        F: Future<Output = Result<V, ForgeError>> + Send + 'static,
    {
        self.read(key, fresh_for, load, WhileReading::AnswerLastGood)
            .await
    }

    async fn read<F>(
        &self,
        key: K,
        fresh_for: impl Fn(&V) -> Duration + Clone + Send + 'static,
        load: impl FnOnce() -> F,
        while_reading: WhileReading,
    ) -> Result<Cached<V>, ForgeError>
    where
        F: Future<Output = Result<V, ForgeError>> + Send + 'static,
    {
        let now = self.clock.now();
        let (number, epoch, flight, answerable) = {
            let mut state = lock(&self.state);
            let current = state.epoch;
            let next = state.flights + 1;
            let entry = state.entries.entry(key.clone()).or_default();
            if let Some(fresh) = &entry.fresh
                && fresh.epoch == current
                && after(fresh.read_at, fresh.fresh_for) > now
            {
                return Ok(Cached::Fresh(fresh.value.clone()));
            }
            // What may answer while the read runs: a last good value read
            // since the last invalidation, of the key or of every key.
            let answerable = entry
                .last_good
                .as_ref()
                .filter(|good| after(good.read_at, self.last_good) > now)
                .filter(|good| good.epoch == current && !good.invalidated)
                .map(|good| good.value.clone());
            let (number, epoch, flight, started) = match &entry.flying {
                Some(flying) => (flying.number, flying.epoch, flying.flight.clone(), false),
                None => {
                    let flight: Flight<V> = load().boxed().shared();
                    entry.flying = Some(Flying {
                        number: next,
                        epoch: current,
                        flight: flight.clone(),
                    });
                    (next, current, flight, true)
                }
            };
            if started {
                state.flights = next;
                // Lands whether or not anyone waits for it.
                let cache = self.clone();
                let landing = flight.clone();
                let landed_key = key.clone();
                let fresh_for = fresh_for.clone();
                tokio::spawn(async move {
                    let answer = landing.await;
                    cache.land(landed_key, number, epoch, answer, fresh_for);
                });
            }
            (number, epoch, flight, answerable)
        };
        if while_reading == WhileReading::AnswerLastGood
            && let Some(value) = answerable
        {
            return Ok(Cached::Revalidating(value));
        }
        let answer = flight.await;
        // Landed here as well as by the task, so whoever asks next finds it
        // landed.
        self.land(key.clone(), number, epoch, answer.clone(), fresh_for);
        match answer {
            Ok(value) => Ok(Cached::Fresh(value)),
            Err(error) if falls_back(&error) => {
                let last_good = lock(&self.state)
                    .entries
                    .get(&key)
                    .and_then(|entry| entry.last_good.clone())
                    .filter(|good| after(good.read_at, self.last_good) > self.clock.now());
                match last_good {
                    Some(good) => Ok(Cached::Stale {
                        value: good.value,
                        because: error,
                    }),
                    None => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    }

    /// Keeps what the read numbered `number` of `key` answered.
    fn land(
        &self,
        key: K,
        number: u64,
        epoch: u64,
        answer: Result<V, ForgeError>,
        fresh_for: impl Fn(&V) -> Duration,
    ) {
        let now = self.clock.now();
        let mut state = lock(&self.state);
        let current = state.epoch;
        let Some(entry) = state.entries.get_mut(&key) else {
            return;
        };
        if entry
            .flying
            .as_ref()
            .is_none_or(|flying| flying.number != number)
        {
            // Landed already, or forgotten.
            return;
        }
        entry.flying = None;
        if let Err(error) = &answer
            && !falls_back(error)
        {
            // The host said outright that it no longer holds: nothing read
            // before stands in for it.
            entry.fresh = None;
            entry.last_good = None;
        }
        if let Ok(value) = answer {
            // A read begun before an invalidation is kept as the last good
            // answer, but is never fresh.
            if epoch == current {
                entry.fresh = Some(FreshValue {
                    fresh_for: fresh_for(&value),
                    value: value.clone(),
                    read_at: now,
                    epoch,
                });
            }
            entry.last_good = Some(GoodValue {
                value,
                read_at: now,
                epoch,
                invalidated: false,
            });
        }
        if state.entries.len() > self.capacity {
            let oldest = state
                .entries
                .iter()
                .filter(|(_, entry)| entry.flying.is_none())
                .min_by_key(|(_, entry)| entry.last_good.as_ref().map(|good| good.read_at))
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                state.entries.remove(&oldest);
            }
        }
    }

    /// Makes every value read until now stale, so the next read of each
    /// reads afresh; the last good values still stand in for a read that
    /// fails.
    pub fn invalidate_all(&self) {
        lock(&self.state).epoch += 1;
    }

    /// Makes `key`'s value stale, so its next read reads afresh; its last
    /// good value still stands in for a read that fails.
    pub fn invalidate(&self, key: &K) {
        if let Some(entry) = lock(&self.state).entries.get_mut(key) {
            entry.fresh = None;
            if let Some(good) = &mut entry.last_good {
                good.invalidated = true;
            }
        }
    }

    /// Forgets everything of `key`, its last good value too: what a read
    /// the host refused the credential for leaves.
    pub fn forget(&self, key: &K) {
        lock(&self.state).entries.remove(key);
    }
}

/// Whether a read failing so is answered by the last good value: the host
/// is rate limited, or did not answer.
fn falls_back(error: &ForgeError) -> bool {
    matches!(
        error.kind,
        ForgeErrorKind::RateLimited { .. } | ForgeErrorKind::UpstreamUnavailable
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn limited() -> ForgeError {
        ForgeError::new(
            ForgeErrorKind::RateLimited {
                retry_at: None,
                secondary: false,
            },
            "spent",
        )
    }

    #[tokio::test]
    async fn reads_of_one_key_under_way_together_are_one_read() {
        let (clock, _hand) = ServerClock::manual();
        let cache = ReadCache::<&str, u32>::new(clock, 8, ttl::LAST_GOOD);
        let reads = Arc::new(AtomicUsize::new(0));
        let (release, released) = tokio::sync::watch::channel(false);
        let read = || {
            let reads = Arc::clone(&reads);
            let mut released = released.clone();
            move || async move {
                reads.fetch_add(1, Ordering::SeqCst);
                let _ = released.wait_for(|released| *released).await;
                Ok(7)
            }
        };
        let first = cache.get("k", |_| ttl::LISTS, read());
        let second = cache.get("k", |_| ttl::LISTS, read());
        let releasing = async {
            tokio::task::yield_now().await;
            release.send_replace(true);
        };
        let (first, second, ()) = tokio::join!(first, second, releasing);
        assert_eq!(first.unwrap(), Cached::Fresh(7));
        assert_eq!(second.unwrap(), Cached::Fresh(7));
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_value_stays_fresh_for_as_long_as_what_it_read_says() {
        let (clock, hand) = ServerClock::manual();
        let cache = ReadCache::<&str, &str>::new(clock, 8, ttl::LAST_GOOD);
        let fresh_for = |state: &&str| {
            if *state == "merged" {
                ttl::SETTLED
            } else {
                ttl::OPEN_DETAIL
            }
        };
        let reads = Arc::new(AtomicUsize::new(0));
        let read = |answer: &'static str| {
            let reads = Arc::clone(&reads);
            move || async move {
                reads.fetch_add(1, Ordering::SeqCst);
                Ok(answer)
            }
        };
        assert_eq!(
            cache.get("pr", fresh_for, read("open")).await.unwrap(),
            Cached::Fresh("open")
        );
        settle().await;
        assert_eq!(
            cache.get("pr", fresh_for, read("x")).await.unwrap(),
            Cached::Fresh("open")
        );
        hand.advance(ttl::OPEN_DETAIL);
        assert_eq!(
            cache.get("pr", fresh_for, read("merged")).await.unwrap(),
            Cached::Fresh("merged")
        );
        settle().await;
        hand.advance(ttl::OPEN_DETAIL * 5);
        assert_eq!(
            cache.get("pr", fresh_for, read("x")).await.unwrap(),
            Cached::Fresh("merged")
        );
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        cache.invalidate_all();
        assert_eq!(
            cache.get("pr", fresh_for, read("closed")).await.unwrap(),
            Cached::Fresh("closed")
        );
    }

    #[tokio::test]
    async fn the_last_good_value_answers_for_a_rate_limited_read_for_ten_minutes() {
        let (clock, hand) = ServerClock::manual();
        let cache = ReadCache::<&str, u32>::new(clock, 8, ttl::LAST_GOOD);
        cache
            .get("k", |_| ttl::CHECKS, || async { Ok(1) })
            .await
            .unwrap();
        settle().await;
        hand.advance(ttl::CHECKS);
        let answered = cache
            .get("k", |_| ttl::CHECKS, || async { Err(limited()) })
            .await
            .unwrap();
        assert_eq!(
            answered,
            Cached::Stale {
                value: 1,
                because: limited()
            }
        );
        // A refusal of permission is no reason to answer from before.
        let forbidden = cache
            .get(
                "k",
                |_| ttl::CHECKS,
                || async { Err(ForgeError::new(ForgeErrorKind::Forbidden, "no")) },
            )
            .await;
        assert_eq!(forbidden.unwrap_err().kind, ForgeErrorKind::Forbidden);
        hand.advance(ttl::LAST_GOOD);
        assert!(
            cache
                .get("k", |_| ttl::CHECKS, || async { Err(limited()) })
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_value_past_its_time_answers_at_once_while_it_is_read_again() {
        let (clock, hand) = ServerClock::manual();
        let cache = ReadCache::<&str, u32>::new(clock, 8, ttl::LAST_GOOD);
        cache
            .get_revalidating("k", |_| ttl::LISTS, || async { Ok(1) })
            .await
            .unwrap();
        hand.advance(ttl::LISTS);
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let answered = cache
            .get_revalidating(
                "k",
                |_| ttl::LISTS,
                || async move {
                    let _ = released.await;
                    Ok(2)
                },
            )
            .await
            .unwrap();
        assert_eq!(answered, Cached::Revalidating(1));
        release.send(()).unwrap();
        settle().await;
        assert_eq!(
            cache
                .get_revalidating("k", |_| ttl::LISTS, || async { Ok(3) })
                .await
                .unwrap(),
            Cached::Fresh(2)
        );
        // Past the last-good window, a reader waits for the read.
        hand.advance(ttl::LAST_GOOD + ttl::LISTS);
        assert_eq!(
            cache
                .get_revalidating("k", |_| ttl::LISTS, || async { Ok(4) })
                .await
                .unwrap(),
            Cached::Fresh(4)
        );
    }

    #[tokio::test]
    async fn an_invalidated_value_is_never_answered_while_it_is_read_again() {
        let (clock, hand) = ServerClock::manual();
        let cache = ReadCache::<&str, u32>::new(clock, 8, ttl::LAST_GOOD);
        for every_key in [false, true] {
            cache
                .get_revalidating("k", |_| ttl::LISTS, || async { Ok(1) })
                .await
                .unwrap();
            hand.advance(ttl::LISTS);
            if every_key {
                cache.invalidate_all();
            } else {
                cache.invalidate(&"k");
            }
            assert_eq!(
                cache
                    .get_revalidating("k", |_| ttl::LISTS, || async { Ok(2) })
                    .await
                    .unwrap(),
                Cached::Fresh(2)
            );
            cache.forget(&"k");
        }
    }

    #[tokio::test]
    async fn a_read_refused_outright_forgets_the_last_good_value() {
        let (clock, hand) = ServerClock::manual();
        let cache = ReadCache::<&str, u32>::new(clock, 8, ttl::LAST_GOOD);
        cache
            .get_revalidating("k", |_| ttl::LISTS, || async { Ok(1) })
            .await
            .unwrap();
        hand.advance(ttl::LISTS);
        // Answered from before while the read runs behind it, which the host
        // refuses: nothing is there any more.
        assert_eq!(
            cache
                .get_revalidating(
                    "k",
                    |_| ttl::LISTS,
                    || async { Err(ForgeError::new(ForgeErrorKind::NotFound, "gone")) }
                )
                .await
                .unwrap(),
            Cached::Revalidating(1)
        );
        settle().await;
        let refused = cache
            .get_revalidating(
                "k",
                |_| ttl::LISTS,
                || async { Err(ForgeError::new(ForgeErrorKind::NotFound, "gone")) },
            )
            .await
            .unwrap_err();
        assert_eq!(refused.kind, ForgeErrorKind::NotFound);
        // Nor does it stand in for a rate-limited read after that.
        let limited = cache
            .get("k", |_| ttl::LISTS, || async { Err(limited()) })
            .await
            .unwrap_err();
        assert!(matches!(limited.kind, ForgeErrorKind::RateLimited { .. }));
    }

    /// Lets a finished read land.
    async fn settle() {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }
}
