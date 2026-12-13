//! The jittered exponential schedule a reader waits on between one failed
//! attempt and the next (Spec #1130 "Capacity", Decision #1124).

use std::time::Duration;

use shaman_pairing::JitteredBackoff;

/// One jittered exponential retry schedule, which the managed connection, the
/// Session catalog, Session, Subagent tree, and thin-client readers all keep,
/// so each honours the same configured policy without synchronized reconnect
/// storms.
pub struct RecoveryBackoff {
    inner: JitteredBackoff,
}

impl RecoveryBackoff {
    /// A schedule that waits in `[initial / 2, initial]` first and doubles the
    /// base wait each step up to `max`, applying equal jitter (`[base / 2, base]`)
    /// on every step.
    pub fn new(initial: Duration, max: Duration) -> Self {
        Self {
            inner: JitteredBackoff::new(initial, max),
        }
    }

    /// A deterministic jittered schedule seeded with `seed` for CI tests.
    pub fn with_seed(initial: Duration, max: Duration, seed: u64) -> Self {
        Self {
            inner: JitteredBackoff::with_seed(initial, max, seed),
        }
    }

    /// A deterministic schedule with a fixed jitter fraction in basis points
    /// (`0` => `base / 2`, `10_000` => `base`) for boundary tests.
    pub fn with_fraction_bps(initial: Duration, max: Duration, fraction_bps: u16) -> Self {
        Self {
            inner: JitteredBackoff::with_fraction_bps(initial, max, fraction_bps),
        }
    }

    /// How long to wait before the next attempt. The schedule never ends, so
    /// it is no iterator.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Duration {
        self.inner.next()
    }

    /// Starts the schedule again from its first wait.
    pub fn reset(&mut self) {
        self.inner.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_wait_doubles_within_equal_jitter_bounds_and_reset_starts_again() {
        let mut backoff = RecoveryBackoff::with_fraction_bps(
            Duration::from_millis(2),
            Duration::from_millis(10),
            10_000,
        );
        let waits: Vec<_> = (0..5).map(|_| backoff.next()).collect();
        assert_eq!(waits, [2, 4, 8, 10, 10].map(Duration::from_millis));

        backoff.reset();
        assert_eq!(backoff.next(), Duration::from_millis(2));

        let mut jittered =
            RecoveryBackoff::with_seed(Duration::from_millis(100), Duration::from_millis(800), 42);
        let expected_bases = [100u64, 200, 400, 800, 800];
        for base in expected_bases {
            let wait = jittered.next();
            assert!(
                wait >= Duration::from_millis(base / 2) && wait <= Duration::from_millis(base),
                "wait {wait:?} outside [{}, {}]ms",
                base / 2,
                base
            );
        }
    }
}
