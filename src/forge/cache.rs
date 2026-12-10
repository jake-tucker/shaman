//! Reads of a Forge kept in memory alone (ADR-0109): one read of a key under
//! way at once, however many ask; each answer kept for as long as what it
//! read stays fresh — seconds for checks, minutes for what was merged or
//! closed — and, once a fresh read fails for a host's rate limit or its
//! silence, the last good answer served for ten minutes more in its place.
//! Bumping an epoch makes everything read before it stale at once. Nothing
//! here is ever written to disk.

use std::{
    collections::HashMap,
    future::Future,
    hash::Hash,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use futures_util::{FutureExt as _, future::Shared};

use super::ForgeError;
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
    /// How long the last good answer stands in for a read that failed for
    /// the host's rate limit or its silence.
    pub const LAST_GOOD: Duration = Duration::from_secs(10 * 60);
}

/// How a cached read was answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cached<V> {
    /// By a read made now, or one still fresh.
    Fresh(V),
    /// By the last good answer, the fresh read having failed as `because`
    /// says.
    Stale { value: V, because: ForgeError },
}

impl<V> Cached<V> {
    pub fn value(&self) -> &V {
        match self {
            Self::Fresh(value) | Self::Stale { value, .. } => value,
        }
    }

    pub fn into_value(self) -> V {
        match self {
            Self::Fresh(value) | Self::Stale { value, .. } => value,
        }
    }
}

type Flight<V> = Shared<Pin<Box<dyn Future<Output = Result<V, ForgeError>> + Send>>>;

struct Entry<V> {
    /// The answer and when it was read, and how long it stays fresh.
    fresh: Option<(V, SessionTimestamp, Duration, u64)>,
    /// The last good answer and when it was read.
    last_good: Option<(V, SessionTimestamp)>,
    /// The read under way: its number, the epoch it began in, and it.
    flight: Option<(u64, u64, Flight<V>)>,
}

impl<V> Default for Entry<V> {
    fn default() -> Self {
        Self {
            fresh: None,
            last_good: None,
            flight: None,
        }
    }
}

struct State<K, V> {
    entries: HashMap<K, Entry<V>>,
    /// Moves on with every invalidation, so nothing read before it is fresh.
    epoch: u64,
    /// The next flight's number.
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

    fn lock(&self) -> MutexGuard<'_, State<K, V>> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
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
        fresh_for: fn(&V) -> Duration,
        load: impl FnOnce() -> F,
    ) -> Result<Cached<V>, ForgeError>
    where
        F: Future<Output = Result<V, ForgeError>> + Send + 'static,
    {
        let now = self.clock.now();
        let (number, epoch, flight) = {
            let mut state = self.lock();
            let epoch = state.epoch;
            let entry = state.entries.entry(key.clone()).or_default();
            if let Some((value, read_at, ttl, read_epoch)) = &entry.fresh
                && *read_epoch == epoch
                && read_at.0.saturating_add(millis(*ttl)) > now.0
            {
                return Ok(Cached::Fresh(value.clone()));
            }
            match &entry.flight {
                Some((number, began, flight)) => (*number, *began, flight.clone()),
                None => {
                    let flight: Flight<V> = load().boxed().shared();
                    state.flights += 1;
                    let number = state.flights;
                    let entry = state.entries.entry(key.clone()).or_default();
                    entry.flight = Some((number, epoch, flight.clone()));
                    let cache = self.clone();
                    let landing = flight.clone();
                    let landed_key = key.clone();
                    tokio::spawn(async move {
                        let answer = landing.await;
                        cache.land(landed_key, number, epoch, answer, fresh_for);
                    });
                    (number, epoch, flight)
                }
            }
        };
        let answer = flight.await;
        // Landed here as well as by the task, so whoever asks next finds it
        // landed.
        self.land(key.clone(), number, epoch, answer.clone(), fresh_for);
        match answer {
            Ok(value) => Ok(Cached::Fresh(value)),
            Err(error) if falls_back(&error) => {
                let last_good = self
                    .lock()
                    .entries
                    .get(&key)
                    .and_then(|entry| entry.last_good.clone())
                    .filter(|(_, read_at)| {
                        read_at.0.saturating_add(millis(self.last_good)) > self.clock.now().0
                    });
                match last_good {
                    Some((value, _)) => Ok(Cached::Stale {
                        value,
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
        fresh_for: fn(&V) -> Duration,
    ) {
        let now = self.clock.now();
        let mut state = self.lock();
        let current = state.epoch;
        let Some(entry) = state.entries.get_mut(&key) else {
            return;
        };
        if entry
            .flight
            .as_ref()
            .is_none_or(|(flying, _, _)| *flying != number)
        {
            // Landed already.
            return;
        }
        entry.flight = None;
        if let Ok(value) = answer {
            // A read begun before an invalidation is kept as the last good
            // answer, but is never fresh.
            if epoch == current {
                entry.fresh = Some((value.clone(), now, fresh_for(&value), epoch));
            }
            entry.last_good = Some((value, now));
        }
        if state.entries.len() > self.capacity {
            let oldest = state
                .entries
                .iter()
                .filter(|(_, entry)| entry.flight.is_none())
                .min_by_key(|(_, entry)| entry.last_good.as_ref().map(|(_, at)| *at))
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
        let mut state = self.lock();
        state.epoch += 1;
    }

    /// Makes `key`'s value stale.
    pub fn invalidate(&self, key: &K) {
        if let Some(entry) = self.lock().entries.get_mut(key) {
            entry.fresh = None;
        }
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

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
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

    /// Lets a finished read land.
    async fn settle() {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }
}
