//! What the Forge layer holds in memory between requests, and how: behind a
//! lock a panic elsewhere never poisons for good, until moments reckoned
//! without overflow, in maps that forget what has lapsed and never grow past
//! their capacity.

use std::{
    collections::HashMap,
    hash::Hash,
    sync::{Mutex, MutexGuard},
    time::Duration,
};

use crate::protocol::SessionTimestamp;

/// `mutex`, locked, whatever a thread that panicked holding it left: what
/// the Forge layer holds is remembered, never relied on.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The moment `by` after `at`, the latest there is where that is later.
pub(crate) fn after(at: SessionTimestamp, by: Duration) -> SessionTimestamp {
    SessionTimestamp(at.0.saturating_add(millis(by)))
}

/// `duration` in milliseconds, the most there are where it is longer.
pub(crate) fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Values each kept until a moment of its own, at most `capacity` of them:
/// a value is gone once its moment comes, and room for a new one is made by
/// dropping what has lapsed and then what lapses soonest.
pub(crate) struct Expiring<K, V> {
    entries: HashMap<K, (V, SessionTimestamp)>,
    capacity: usize,
}

impl<K: Clone + Eq + Hash, V: Clone> Expiring<K, V> {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            capacity,
        }
    }

    /// The value kept for `key`, where its moment has yet to come at `now`.
    pub(crate) fn get(&self, key: &K, now: SessionTimestamp) -> Option<V> {
        self.entries
            .get(key)
            .filter(|(_, until)| *until > now)
            .map(|(value, _)| value.clone())
    }

    /// Keeps `value` for `key` until `until`; nothing, where that has come
    /// already at `now`.
    pub(crate) fn insert(
        &mut self,
        key: K,
        value: V,
        until: SessionTimestamp,
        now: SessionTimestamp,
    ) {
        if until <= now {
            self.entries.remove(&key);
            return;
        }
        if !self.entries.contains_key(&key) && self.entries.len() >= self.capacity {
            self.entries.retain(|_, (_, kept)| *kept > now);
            while self.entries.len() >= self.capacity {
                let Some(soonest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, (_, kept))| *kept)
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                self.entries.remove(&soonest);
            }
        }
        self.entries.insert(key, (value, until));
    }

    pub(crate) fn remove(&mut self, key: &K) {
        self.entries.remove(key);
    }

    /// Keeps only the values whose key `keep` holds to.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        self.entries.retain(|key, _| keep(key));
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_lapses_at_its_moment_and_room_is_made_from_the_soonest() {
        let at = |millis| SessionTimestamp(millis);
        let mut held = Expiring::new(2);
        held.insert("a", 1, at(10), at(0));
        held.insert("b", 2, at(20), at(0));
        assert_eq!(held.get(&"a", at(9)), Some(1));
        assert_eq!(held.get(&"a", at(10)), None);
        // Full: the one lapsing soonest makes room.
        held.insert("c", 3, at(30), at(5));
        assert_eq!(held.get(&"a", at(5)), None);
        assert_eq!(held.get(&"b", at(5)), Some(2));
        assert_eq!(held.get(&"c", at(5)), Some(3));
        // What has lapsed makes room first.
        held.insert("d", 4, at(40), at(25));
        assert_eq!(held.get(&"c", at(25)), Some(3));
        assert_eq!(held.get(&"d", at(25)), Some(4));
        // Nothing is kept until a moment already come.
        held.insert("e", 5, at(25), at(25));
        assert_eq!(held.get(&"e", at(0)), None);
        assert_eq!(
            after(at(u64::MAX - 1), Duration::from_secs(1)),
            at(u64::MAX)
        );
    }
}
