//! Jittered exponential backoff, per-remote automatic reconnect coalescing
//! preserving way races, and explicit user-retry bypass (Spec #1130 "Capacity",
//! Decision #1124, Issue #1145).
//!
//! # Invariants
//!
//! - **Jittered exponential backoff**: every automatic retry schedule (servers,
//!   thin clients / phones, and relay recovery) applies equal jitter in
//!   `[base / 2, base]` where `base` doubles from `initial` up to `max`. Equal
//!   jitter spreads synchronized reconnect storms across a 2× window without
//!   exceeding `max` or collapsing to zero-delay spin loops.
//! - **Per-remote coalescing preserving way races**: multiple concurrent
//!   automatic callers for the same remote share one in-flight way-race dial
//!   (direct and WSL ways with `direct_head_start` racing relay ways) and one
//!   shared backoff gate rather than launching parallel reconnect storms.
//! - **Explicit user retry bypass**: an explicit user retry clears any active
//!   automatic backoff wait immediately, wakes coalesced waiters, and starts a
//!   fresh attempt without waiting out the backoff delay.
//! - **Transient shedding without trust loss**: failures recorded here are
//!   purely transient transport/overload signals and never modify pairings,
//!   keys, logins, or grants.

use std::{
    fmt,
    future::Future,
    sync::{
        Arc, Mutex as StdMutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use futures_util::{
    FutureExt as _,
    future::{BoxFuture, Shared},
};
use tokio::sync::{Notify, watch};

use crate::{client::race, protocol::Way};

/// Deterministic or OS-seeded source of uniform `u64` entropy for backoff
/// jitter.
#[derive(Clone, Debug)]
enum JitterEngine {
    /// SplitMix64 PRNG seeded from OS entropy (via `Uuid::new_v4`) or an
    /// explicit deterministic test seed.
    SplitMix64(u64),
    /// Fixed fraction in basis points (`0..=10_000`) for deterministic boundary
    /// testing (`0` = `base / 2`, `10_000` = `base`).
    FixedBps(u16),
}

impl JitterEngine {
    fn os_seeded() -> Self {
        let bytes = uuid::Uuid::new_v4().into_bytes();
        let hi = u64::from_le_bytes(bytes[0..8].try_into().expect("8 bytes"));
        let lo = u64::from_le_bytes(bytes[8..16].try_into().expect("8 bytes"));
        // Fold both 64-bit halves so every bit of OS entropy influences the seed.
        Self::SplitMix64(hi ^ lo.rotate_left(31))
    }

    fn next_u64(&mut self) -> u64 {
        match self {
            Self::SplitMix64(state) => {
                *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = *state;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^ (z >> 31)
            }
            Self::FixedBps(bps) => {
                let clamped = u64::from((*bps).min(10_000));
                if clamped == 10_000 {
                    u64::MAX
                } else {
                    (u128::from(clamped) * u128::from(u64::MAX) / 10_000) as u64
                }
            }
        }
    }
}

/// Equal-jitter exponential backoff schedule (`[base / 2, base]`, doubling from
/// `initial` up to `max`).
///
/// Guarantees:
/// - Never exceeds `max` (or `initial` when `initial > max`).
/// - Never collapses to zero when `initial > Duration::ZERO` (floor is
///   `base / 2`).
/// - Spreads simultaneous reconnect bursts across `[base / 2, base]` using
///   independent OS-seeded entropy per instance by default, while supporting
///   deterministic seeds in CI.
#[derive(Clone, Debug)]
pub struct JitteredBackoff {
    current: Duration,
    initial: Duration,
    max: Duration,
    attempts: u32,
    engine: JitterEngine,
}

impl JitteredBackoff {
    /// Creates an OS-seeded equal-jitter exponential backoff schedule.
    pub fn new(initial: Duration, max: Duration) -> Self {
        Self {
            current: Duration::ZERO,
            initial,
            max: max.max(initial),
            attempts: 0,
            engine: JitterEngine::os_seeded(),
        }
    }

    /// Creates a deterministic equal-jitter schedule seeded with `seed` for
    /// reproducible CI tests.
    pub fn with_seed(initial: Duration, max: Duration, seed: u64) -> Self {
        Self {
            current: Duration::ZERO,
            initial,
            max: max.max(initial),
            attempts: 0,
            engine: JitterEngine::SplitMix64(seed),
        }
    }

    /// Creates a deterministic schedule with a fixed jitter fraction in basis
    /// points (`0` => always `base / 2`, `10_000` => always `base`).
    pub fn with_fraction_bps(initial: Duration, max: Duration, fraction_bps: u16) -> Self {
        Self {
            current: Duration::ZERO,
            initial,
            max: max.max(initial),
            attempts: 0,
            engine: JitterEngine::FixedBps(fraction_bps.min(10_000)),
        }
    }

    /// Advances the schedule and returns the next equal-jittered wait duration
    /// in `[base / 2, base]`.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Duration {
        self.current = if self.current.is_zero() {
            self.initial
        } else {
            self.current.saturating_mul(2).min(self.max)
        };
        self.attempts = self.attempts.saturating_add(1);
        self.apply_equal_jitter(self.current)
    }

    /// Returns the unjittered current exponential base duration.
    pub const fn current_base(&self) -> Duration {
        self.current
    }

    /// Returns how many consecutive backoff steps have been issued since the
    /// last reset.
    pub const fn attempts(&self) -> u32 {
        self.attempts
    }

    /// Resets the schedule back to its initial step after recovery or an
    /// explicit user retry.
    pub fn reset(&mut self) {
        self.current = Duration::ZERO;
        self.attempts = 0;
    }

    fn apply_equal_jitter(&mut self, base: Duration) -> Duration {
        let base_nanos = base.as_nanos();
        if base_nanos <= 1 {
            return base;
        }
        let half = base_nanos / 2;
        let span = base_nanos - half;
        let sample = self.engine.next_u64();
        let extra = if sample == u64::MAX {
            span
        } else {
            // Multiply in u128 to avoid overflow for long durations.
            (span.saturating_mul(u128::from(sample))) >> 64
        };
        let total_nanos = (half + extra).min(base_nanos);
        let secs = (total_nanos / 1_000_000_000) as u64;
        let subsec_nanos = (total_nanos % 1_000_000_000) as u32;
        Duration::new(secs, subsec_nanos)
    }
}

/// Whether a reconnect attempt was triggered automatically in the background or
/// explicitly by the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReconnectTrigger {
    /// Background automatic reconnect (stream recovery, relay reconnect,
    /// periodic recovery). Respects jittered exponential backoff and coalesces
    /// per remote.
    Automatic,
    /// Explicit user retry ("Try again", foregrounding, explicit command).
    /// Bypasses any active backoff delay immediately.
    ExplicitUserRetry,
}

/// Secret-free failure returned when a coalesced per-remote reconnect attempt
/// fails across all ways or is cancelled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconnectFailure {
    /// Whether the attempt failed because all callers dropped/cancelled it.
    pub cancelled: bool,
    /// Ways attempted during this coalesced race that failed transiently.
    pub failed_ways: Vec<Way>,
    /// Secret-free diagnostic summary.
    pub reason: String,
}

impl fmt::Display for ReconnectFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for ReconnectFailure {}

/// Secret-free snapshot of coalescing, backoff, way-race wins, and explicit
/// user-retry bypasses for one remote or workload.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReconnectMetricsSnapshot {
    /// Distinct per-remote way-race attempts actually launched.
    pub attempts_started: u64,
    /// Concurrent callers coalesced onto an already-in-flight attempt for the
    /// same remote.
    pub attempts_coalesced: u64,
    /// Distinct way-race attempts that established a usable connection.
    pub attempts_succeeded: u64,
    /// Distinct way-race attempts where every way failed transiently.
    pub attempts_failed: u64,
    /// Distinct way-race attempts cancelled when all waiters departed.
    pub attempts_cancelled: u64,
    /// Number of times an automatic caller waited on jittered exponential
    /// backoff.
    pub backoff_waits: u64,
    /// Number of explicit user retries that bypassed an active backoff delay.
    pub explicit_retry_bypasses: u64,
    /// Winning way breakdown across succeeded attempts.
    pub direct_wins: u64,
    pub wsl_wins: u64,
    pub relay_wins: u64,
}

#[derive(Default)]
struct ReconnectMetrics {
    attempts_started: AtomicU64,
    attempts_coalesced: AtomicU64,
    attempts_succeeded: AtomicU64,
    attempts_failed: AtomicU64,
    attempts_cancelled: AtomicU64,
    backoff_waits: AtomicU64,
    explicit_retry_bypasses: AtomicU64,
    direct_wins: AtomicU64,
    wsl_wins: AtomicU64,
    relay_wins: AtomicU64,
}

impl ReconnectMetrics {
    fn snapshot(&self) -> ReconnectMetricsSnapshot {
        ReconnectMetricsSnapshot {
            attempts_started: self.attempts_started.load(Ordering::Acquire),
            attempts_coalesced: self.attempts_coalesced.load(Ordering::Acquire),
            attempts_succeeded: self.attempts_succeeded.load(Ordering::Acquire),
            attempts_failed: self.attempts_failed.load(Ordering::Acquire),
            attempts_cancelled: self.attempts_cancelled.load(Ordering::Acquire),
            backoff_waits: self.backoff_waits.load(Ordering::Acquire),
            explicit_retry_bypasses: self.explicit_retry_bypasses.load(Ordering::Acquire),
            direct_wins: self.direct_wins.load(Ordering::Acquire),
            wsl_wins: self.wsl_wins.load(Ordering::Acquire),
            relay_wins: self.relay_wins.load(Ordering::Acquire),
        }
    }

    fn record_win(&self, way: &Way) {
        match way {
            Way::Direct(_) | Way::Hostname { .. } => {
                self.direct_wins.fetch_add(1, Ordering::AcqRel);
            }
            Way::Wsl { .. } => {
                self.wsl_wins.fetch_add(1, Ordering::AcqRel);
            }
            Way::Relay(_) => {
                self.relay_wins.fetch_add(1, Ordering::AcqRel);
            }
            Way::Unknown => {}
        }
    }
}

type SharedRaceFuture<T> = Shared<BoxFuture<'static, Result<(Way, T), ReconnectFailure>>>;

struct InFlightRace<T> {
    id: u64,
    ways: Vec<Way>,
    future: SharedRaceFuture<T>,
    waiting: Weak<watch::Sender<()>>,
    abort: tokio::task::AbortHandle,
}

struct CoordinatorState<T> {
    next_id: u64,
    backoff: JitteredBackoff,
    next_allowed_at: Option<tokio::time::Instant>,
    in_flight: Option<InFlightRace<T>>,
}

/// Coalesces automatic reconnects per remote while preserving the intended
/// direct/WSL-vs-relay way race, enforcing jittered exponential backoff for
/// automatic retries, and allowing explicit user retries to bypass backoff
/// delays immediately.
pub struct RemoteReconnectCoordinator<T> {
    state: Arc<StdMutex<CoordinatorState<T>>>,
    bypass: watch::Sender<u64>,
    direct_head_start: Duration,
    metrics: Arc<ReconnectMetrics>,
}

impl<T> Clone for RemoteReconnectCoordinator<T> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
            bypass: self.bypass.clone(),
            direct_head_start: self.direct_head_start,
            metrics: Arc::clone(&self.metrics),
        }
    }
}

struct RaceWaiterGuard<T> {
    state: Arc<StdMutex<CoordinatorState<T>>>,
    id: u64,
    waiting: Option<Arc<watch::Sender<()>>>,
}

impl<T> Drop for RaceWaiterGuard<T> {
    fn drop(&mut self) {
        drop(self.waiting.take());
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state
            .in_flight
            .as_ref()
            .is_some_and(|flight| flight.id == self.id && flight.waiting.strong_count() == 0)
            && let Some(flight) = state.in_flight.take()
        {
            flight.abort.abort();
        }
    }
}

impl<T: Clone + Send + Sync + 'static> RemoteReconnectCoordinator<T> {
    /// Creates a coordinator for one remote with OS-seeded equal-jitter
    /// exponential backoff (`initial`..=`max`) and `direct_head_start`.
    pub fn new(initial: Duration, max: Duration, direct_head_start: Duration) -> Self {
        Self::with_backoff(JitteredBackoff::new(initial, max), direct_head_start)
    }

    /// Creates a coordinator with an explicit [`JitteredBackoff`] (for
    /// deterministic seeds in CI).
    pub fn with_backoff(backoff: JitteredBackoff, direct_head_start: Duration) -> Self {
        Self {
            state: Arc::new(StdMutex::new(CoordinatorState {
                next_id: 1,
                backoff,
                next_allowed_at: None,
                in_flight: None,
            })),
            bypass: watch::Sender::new(0),
            direct_head_start,
            metrics: Arc::new(ReconnectMetrics::default()),
        }
    }

    /// Returns a secret-free snapshot of coalescing, backoff, and way-race
    /// metrics.
    pub fn metrics_snapshot(&self) -> ReconnectMetricsSnapshot {
        self.metrics.snapshot()
    }

    /// Returns the currently scheduled automatic backoff deadline, if any.
    pub fn next_allowed_at(&self) -> Option<tokio::time::Instant> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .next_allowed_at
    }

    /// Resets automatic backoff state once a connection is established or
    /// answers outside the coordinator.
    pub fn notify_connected(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.backoff.reset();
        state.next_allowed_at = None;
    }

    /// Explicitly bypasses any active automatic backoff delay for this remote,
    /// resetting the backoff schedule and waking any waiting callers at once.
    ///
    /// Returns `true` if an active backoff wait was actually bypassed.
    pub fn bypass_backoff(&self) -> bool {
        let had_active_backoff = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = tokio::time::Instant::now();
            let active = state.next_allowed_at.is_some_and(|until| until > now);
            state.next_allowed_at = None;
            state.backoff.reset();
            // Signal bypass while holding `state` so a caller subscribing under
            // the same lock can never miss a concurrent wakeup.
            self.bypass
                .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
            active
        };
        if had_active_backoff {
            self.metrics
                .explicit_retry_bypasses
                .fetch_add(1, Ordering::AcqRel);
        }
        had_active_backoff
    }

    /// Abandons any currently in-flight reconnect race (for example, on
    /// foreground network change or shutdown).
    pub fn abandon_in_flight(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(flight) = state.in_flight.take() {
            flight.abort.abort();
        }
    }

    /// Connects to this remote across `ways`, preserving the direct/WSL head
    /// start racing relay ways:
    /// - Coalesces concurrent callers for the same `ways` onto one in-flight
    ///   race.
    /// - Automatic callers wait out the shared jittered exponential backoff
    ///   between failed attempts.
    /// - Explicit user retries bypass backoff immediately and wake coalesced
    ///   waiters.
    pub async fn connect<D, DFut>(
        &self,
        ways: &[Way],
        trigger: ReconnectTrigger,
        dial_way: D,
    ) -> Result<(Way, T), ReconnectFailure>
    where
        D: Fn(Way, watch::Receiver<()>) -> DFut + Send + Sync + 'static,
        DFut: Future<Output = Result<T, String>> + Send + 'static,
    {
        if ways.is_empty() {
            return Err(ReconnectFailure {
                cancelled: false,
                failed_ways: Vec::new(),
                reason: "no ways configured for remote".to_owned(),
            });
        }
        if trigger == ReconnectTrigger::ExplicitUserRetry {
            self.bypass_backoff();
        }
        let dial_way = Arc::new(dial_way);
        enum Step<T> {
            Join(u64, SharedRaceFuture<T>, Arc<watch::Sender<()>>),
            WaitUntil(tokio::time::Instant, watch::Receiver<u64>),
            Started(u64, SharedRaceFuture<T>, Arc<watch::Sender<()>>),
        }
        loop {
            let step = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(flight) = state.in_flight.as_ref()
                    && flight.ways == ways
                    && let Some(waiting) = flight.waiting.upgrade()
                {
                    Step::Join(flight.id, flight.future.clone(), waiting)
                } else if trigger == ReconnectTrigger::Automatic
                    && let Some(until) = state.next_allowed_at
                    && until > tokio::time::Instant::now()
                {
                    // Subscribe while holding `state` so an ExplicitUserRetry
                    // calling `bypass_backoff()` cannot slip between unlock and
                    // subscribe.
                    Step::WaitUntil(until, self.bypass.subscribe())
                } else {
                    // Cleanly retire any prior in-flight race (for example,
                    // when `ways` changed mid-dial) so it cannot be stranded or
                    // double-advance backoff.
                    if let Some(prev) = state.in_flight.take() {
                        prev.abort.abort();
                    }
                    let id = state.next_id;
                    state.next_id = state.next_id.wrapping_add(1);
                    let waiting = Arc::new(watch::Sender::new(()));
                    let interest = waiting.subscribe();
                    let ways_owned = ways.to_vec();
                    let state_for_task = Arc::clone(&self.state);
                    let metrics_for_task = Arc::clone(&self.metrics);
                    let head_start = self.direct_head_start;
                    let dial = Arc::clone(&dial_way);

                    self.metrics.attempts_started.fetch_add(1, Ordering::AcqRel);
                    let task = tokio::spawn(async move {
                        let result = run_way_race(&ways_owned, head_start, interest, dial).await;
                        let mut guard = state_for_task
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let is_current = guard.in_flight.as_ref().is_some_and(|f| f.id == id);
                        if is_current {
                            guard.in_flight = None;
                        }
                        match &result {
                            Ok((way, _)) => {
                                if is_current {
                                    guard.backoff.reset();
                                    guard.next_allowed_at = None;
                                }
                                metrics_for_task
                                    .attempts_succeeded
                                    .fetch_add(1, Ordering::AcqRel);
                                metrics_for_task.record_win(way);
                            }
                            Err(failure) if failure.cancelled => {
                                metrics_for_task
                                    .attempts_cancelled
                                    .fetch_add(1, Ordering::AcqRel);
                            }
                            Err(_) => {
                                if is_current {
                                    let delay = guard.backoff.next();
                                    guard.next_allowed_at =
                                        Some(tokio::time::Instant::now() + delay);
                                }
                                metrics_for_task
                                    .attempts_failed
                                    .fetch_add(1, Ordering::AcqRel);
                            }
                        }
                        result
                    });
                    let abort = task.abort_handle();
                    let future: SharedRaceFuture<T> = async move {
                        task.await.unwrap_or_else(|_| {
                            Err(ReconnectFailure {
                                cancelled: true,
                                failed_ways: Vec::new(),
                                reason: "reconnect race abandoned".to_owned(),
                            })
                        })
                    }
                    .boxed()
                    .shared();
                    state.in_flight = Some(InFlightRace {
                        id,
                        ways: ways.to_vec(),
                        future: future.clone(),
                        waiting: Arc::downgrade(&waiting),
                        abort,
                    });
                    Step::Started(id, future, waiting)
                }
            };

            match step {
                Step::Join(id, future, waiting) => {
                    self.metrics
                        .attempts_coalesced
                        .fetch_add(1, Ordering::AcqRel);
                    let _guard = RaceWaiterGuard {
                        state: Arc::clone(&self.state),
                        id,
                        waiting: Some(waiting),
                    };
                    return future.await;
                }
                Step::WaitUntil(until, mut bypass_rx) => {
                    self.metrics.backoff_waits.fetch_add(1, Ordering::AcqRel);
                    tokio::select! {
                        biased;
                        _ = bypass_rx.changed() => {}
                        () = tokio::time::sleep_until(until) => {}
                    }
                }
                Step::Started(id, future, waiting) => {
                    let _guard = RaceWaiterGuard {
                        state: Arc::clone(&self.state),
                        id,
                        waiting: Some(waiting),
                    };
                    return future.await;
                }
            }
        }
    }
}

async fn run_way_race<T, D, DFut>(
    ways: &[Way],
    direct_head_start: Duration,
    mut interest: watch::Receiver<()>,
    dial_way: Arc<D>,
) -> Result<(Way, T), ReconnectFailure>
where
    D: Fn(Way, watch::Receiver<()>) -> DFut + Send + Sync + 'static,
    DFut: Future<Output = Result<T, String>> + Send + 'static,
{
    let direct_ways: Vec<Way> = ways
        .iter()
        .filter(|way| matches!(way, Way::Direct(_) | Way::Wsl { .. }))
        .cloned()
        .collect();
    let relay_ways: Vec<Way> = ways
        .iter()
        .filter(|way| matches!(way, Way::Relay(_)))
        .cloned()
        .collect();

    let (direct_cancel_tx, _) = watch::channel(());
    let (relay_cancel_tx, _) = watch::channel(());
    let mut direct_failed = Vec::new();
    let mut relay_failed = Vec::new();
    let mut direct_error: Option<String> = None;
    let mut relay_error: Option<String> = None;

    let racing = async {
        let dialling = async {
            for way in &direct_ways {
                match dial_way(way.clone(), direct_cancel_tx.subscribe()).await {
                    Ok(handle) => return Some((way.clone(), handle)),
                    Err(err) => {
                        direct_failed.push(way.clone());
                        direct_error = Some(err);
                    }
                }
            }
            None
        };
        let joining = async {
            for way in &relay_ways {
                match dial_way(way.clone(), relay_cancel_tx.subscribe()).await {
                    Ok(handle) => return Some((way.clone(), handle)),
                    Err(err) => {
                        relay_failed.push(way.clone());
                        relay_error = Some(err);
                    }
                }
            }
            None
        };
        race(dialling, joining, direct_head_start).await
    };

    let outcome = tokio::select! {
        biased;
        () = async { while interest.changed().await.is_ok() {} } => {
            drop(direct_cancel_tx);
            drop(relay_cancel_tx);
            return Err(ReconnectFailure {
                cancelled: true,
                failed_ways: Vec::new(),
                reason: "reconnect cancelled because no caller remained".to_owned(),
            });
        }
        outcome = racing => outcome,
    };

    // Dropping both senders cancels whichever losing branch may still hold a
    // subscription.
    drop(direct_cancel_tx);
    drop(relay_cancel_tx);

    match outcome {
        Some(winner) => Ok(winner),
        None => {
            let mut failed_ways = direct_failed;
            failed_ways.extend(relay_failed);
            Err(ReconnectFailure {
                cancelled: false,
                failed_ways,
                reason: relay_error
                    .or(direct_error)
                    .unwrap_or_else(|| "no way to remote answered".to_owned()),
            })
        }
    }
}

/// Coordinates jittered exponential backoff and explicit user-retry bypass for
/// automatic relay recovery loops.
pub struct RelayRecoveryBackoff {
    backoff: StdMutex<JitteredBackoff>,
    retry_now: Arc<Notify>,
    waits: AtomicU64,
    bypasses: AtomicU64,
}

impl RelayRecoveryBackoff {
    /// Creates an OS-seeded jittered relay recovery backoff.
    pub fn new(initial: Duration, max: Duration) -> Self {
        Self::with_backoff(JitteredBackoff::new(initial, max))
    }

    /// Creates a deterministic relay recovery backoff for CI tests.
    pub fn with_backoff(backoff: JitteredBackoff) -> Self {
        Self {
            backoff: StdMutex::new(backoff),
            retry_now: Arc::new(Notify::new()),
            waits: AtomicU64::new(0),
            bypasses: AtomicU64::new(0),
        }
    }

    /// Explicit user retry handle: calling [`Notify::notify_one`] bypasses the
    /// current wait and resets the backoff schedule.
    pub fn retry_handle(&self) -> Arc<Notify> {
        Arc::clone(&self.retry_now)
    }

    /// Triggers an immediate retry bypassing any active backoff delay.
    pub fn retry_now(&self) {
        self.backoff
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reset();
        self.retry_now.notify_one();
    }

    /// Resets the schedule after a successful connection.
    pub fn reset(&self) {
        self.backoff
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reset();
    }

    /// Waits for the next jittered exponential delay, or returns early with
    /// `true` if bypassed by an explicit retry.
    pub async fn wait_next(&self) -> bool {
        let delay = self
            .backoff
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .next();
        self.waits.fetch_add(1, Ordering::AcqRel);
        let bypassed = tokio::select! {
            biased;
            () = self.retry_now.notified() => true,
            () = tokio::time::sleep(delay) => false,
        };
        if bypassed {
            self.bypasses.fetch_add(1, Ordering::AcqRel);
            self.reset();
        }
        bypassed
    }

    /// Total backoff waits entered.
    pub fn waits(&self) -> u64 {
        self.waits.load(Ordering::Acquire)
    }

    /// Total explicit retry bypasses observed.
    pub fn bypasses(&self) -> u64 {
        self.bypasses.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn equal_jitter_stays_within_half_to_full_base_and_spreads_across_seeds() {
        let initial = Duration::from_millis(100);
        let max = Duration::from_millis(800);

        let mut low = JitteredBackoff::with_fraction_bps(initial, max, 0);
        let lows: Vec<_> = (0..5).map(|_| low.next()).collect();
        assert_eq!(
            lows,
            [50, 100, 200, 400, 400].map(Duration::from_millis),
            "0 bps yields exact base / 2 floor"
        );

        let mut high = JitteredBackoff::with_fraction_bps(initial, max, 10_000);
        let highs: Vec<_> = (0..5).map(|_| high.next()).collect();
        assert_eq!(
            highs,
            [100, 200, 400, 800, 800].map(Duration::from_millis),
            "10_000 bps yields exact base ceiling"
        );

        // Independent seeds spread across the interval rather than colliding in lockstep.
        let mut first_waits = std::collections::HashSet::new();
        for seed in 1u64..=32 {
            let mut b = JitteredBackoff::with_seed(initial, max, seed);
            let d = b.next();
            assert!(
                d >= Duration::from_millis(50) && d <= Duration::from_millis(100),
                "jittered duration {d:?} outside [50ms, 100ms]"
            );
            first_waits.insert(d);
        }
        assert!(
            first_waits.len() > 20,
            "32 independent seeds must spread across jitter window, got {} distinct values",
            first_waits.len()
        );

        // Reset returns to initial step.
        high.reset();
        assert_eq!(high.attempts(), 0);
        assert_eq!(high.next(), Duration::from_millis(100));
    }

    #[tokio::test(start_paused = true)]
    async fn coalesces_concurrent_automatic_reconnects_and_preserves_way_race() {
        let coordinator = RemoteReconnectCoordinator::<u64>::with_backoff(
            JitteredBackoff::with_fraction_bps(
                Duration::from_millis(100),
                Duration::from_secs(1),
                10_000,
            ),
            Duration::from_millis(250),
        );
        let direct_way = Way::Direct("127.0.0.1:7777".parse().unwrap());
        let relay_way = Way::Relay("https://relay.example.com".to_owned());
        let ways = vec![direct_way.clone(), relay_way.clone()];

        let direct_dials = Arc::new(AtomicUsize::new(0));
        let relay_dials = Arc::new(AtomicUsize::new(0));

        // Direct stalls for 1s; relay answers 20ms after the 250ms direct head start.
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let c = coordinator.clone();
            let w = ways.clone();
            let dd = Arc::clone(&direct_dials);
            let rd = Arc::clone(&relay_dials);
            tasks.push(tokio::spawn(async move {
                c.connect(&w, ReconnectTrigger::Automatic, move |way, _cancel| {
                    let dd = Arc::clone(&dd);
                    let rd = Arc::clone(&rd);
                    async move {
                        match way {
                            Way::Direct(_) => {
                                dd.fetch_add(1, Ordering::AcqRel);
                                tokio::time::sleep(Duration::from_secs(1)).await;
                                Ok(1u64)
                            }
                            Way::Relay(_) => {
                                rd.fetch_add(1, Ordering::AcqRel);
                                tokio::time::sleep(Duration::from_millis(20)).await;
                                Ok(2u64)
                            }
                            _ => Err("unsupported".to_owned()),
                        }
                    }
                })
                .await
            }));
        }

        let start = tokio::time::Instant::now();
        let results = futures_util::future::join_all(tasks).await;
        let elapsed = start.elapsed();

        assert_eq!(
            elapsed,
            Duration::from_millis(270),
            "direct head start (250ms) + relay establishment (20ms)"
        );
        assert_eq!(
            direct_dials.load(Ordering::Acquire),
            1,
            "8 concurrent automatic callers must coalesce into 1 direct dial"
        );
        assert_eq!(
            relay_dials.load(Ordering::Acquire),
            1,
            "8 concurrent automatic callers must coalesce into 1 relay race"
        );
        for res in results {
            assert_eq!(res.unwrap(), Ok((relay_way.clone(), 2u64)));
        }
        let metrics = coordinator.metrics_snapshot();
        assert_eq!(metrics.attempts_started, 1);
        assert_eq!(metrics.attempts_coalesced, 7);
        assert_eq!(metrics.attempts_succeeded, 1);
        assert_eq!(metrics.relay_wins, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn explicit_user_retry_bypasses_automatic_backoff_immediately() {
        let coordinator = RemoteReconnectCoordinator::<u64>::with_backoff(
            JitteredBackoff::with_fraction_bps(
                Duration::from_secs(30),
                Duration::from_secs(60),
                10_000,
            ),
            Duration::from_millis(50),
        );
        let ways = vec![Way::Direct("127.0.0.1:7777".parse().unwrap())];

        // First automatic attempt fails -> arms 30s backoff.
        let first = coordinator
            .connect(&ways, ReconnectTrigger::Automatic, |_way, _cancel| async {
                Err("transient overload".to_owned())
            })
            .await;
        assert!(first.is_err());
        assert!(coordinator.next_allowed_at().is_some());

        // Start a background automatic reconnect that must sleep on the 30s backoff.
        let c_auto = coordinator.clone();
        let w_auto = ways.clone();
        let auto_attempts = Arc::new(AtomicUsize::new(0));
        let auto_attempts_c = Arc::clone(&auto_attempts);
        let auto_task = tokio::spawn(async move {
            c_auto
                .connect(
                    &w_auto,
                    ReconnectTrigger::Automatic,
                    move |_way, _cancel| {
                        let count = Arc::clone(&auto_attempts_c);
                        async move {
                            count.fetch_add(1, Ordering::AcqRel);
                            Ok(99u64)
                        }
                    },
                )
                .await
        });

        // Advance only 100ms — automatic retry MUST still be waiting in backoff!
        tokio::time::advance(Duration::from_millis(100)).await;
        tokio::task::yield_now().await;
        assert_eq!(
            auto_attempts.load(Ordering::Acquire),
            0,
            "automatic reconnect must respect backoff delay"
        );

        // Explicit user retry bypasses the remaining 29.9s immediately!
        let before = tokio::time::Instant::now();
        let explicit = coordinator
            .connect(
                &ways,
                ReconnectTrigger::ExplicitUserRetry,
                |_way, _cancel| async { Ok(42u64) },
            )
            .await
            .expect("explicit user retry succeeds immediately");
        assert_eq!(explicit.1, 42);
        assert_eq!(
            before.elapsed(),
            Duration::ZERO,
            "explicit retry must not wait out backoff"
        );
        assert!(
            coordinator.next_allowed_at().is_none(),
            "backoff cleared on explicit retry & success"
        );

        let auto_res = auto_task
            .await
            .unwrap()
            .expect("coalesced/woken auto succeeds");
        assert!(auto_res.1 == 42 || auto_res.1 == 99);
        let metrics = coordinator.metrics_snapshot();
        assert_eq!(metrics.backoff_waits, 1);
        assert_eq!(metrics.explicit_retry_bypasses, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn relay_recovery_backoff_jitters_and_bypasses_on_explicit_retry() {
        let recovery = RelayRecoveryBackoff::with_backoff(JitteredBackoff::with_fraction_bps(
            Duration::from_secs(10),
            Duration::from_secs(60),
            5_000,
        ));
        let start = tokio::time::Instant::now();
        let bypassed = recovery.wait_next().await;
        assert!(!bypassed);
        assert!(
            start.elapsed() >= Duration::from_secs(5) && start.elapsed() <= Duration::from_secs(10),
            "first wait jittered in [5s, 10s], got {:?}",
            start.elapsed()
        );

        // Second wait (20s base -> ~15s) bypassed immediately by explicit retry.
        let recovery = Arc::new(recovery);
        let r2 = Arc::clone(&recovery);
        let waiter = tokio::spawn(async move { r2.wait_next().await });
        tokio::task::yield_now().await;
        let before_bypass = tokio::time::Instant::now();
        recovery.retry_now();
        assert!(waiter.await.unwrap(), "explicit retry must bypass backoff");
        assert_eq!(before_bypass.elapsed(), Duration::ZERO);
        assert_eq!(recovery.bypasses(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn ways_mismatch_aborts_prior_in_flight_race_without_double_advancing_backoff() {
        let coordinator = RemoteReconnectCoordinator::<u64>::with_backoff(
            JitteredBackoff::with_fraction_bps(
                Duration::from_secs(10),
                Duration::from_secs(60),
                10_000,
            ),
            Duration::from_millis(50),
        );
        let ways_a = vec![Way::Direct("127.0.0.1:7001".parse().unwrap())];
        let ways_b = vec![Way::Direct("127.0.0.1:7002".parse().unwrap())];

        let started_a = Arc::new(Notify::new());
        let started_a_c = Arc::clone(&started_a);
        let c1 = coordinator.clone();
        let w1 = ways_a.clone();
        let task_a = tokio::spawn(async move {
            c1.connect(&w1, ReconnectTrigger::Automatic, move |_way, _cancel| {
                let s = Arc::clone(&started_a_c);
                async move {
                    s.notify_one();
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    Err("stale ways failed".to_owned())
                }
            })
            .await
        });
        started_a.notified().await;

        // A concurrent caller with updated ways cleanly aborts the prior race
        // and only advances backoff once when the new race fails.
        let res_b = coordinator
            .connect(
                &ways_b,
                ReconnectTrigger::Automatic,
                |_way, _cancel| async { Err("updated ways failed".to_owned()) },
            )
            .await;
        assert!(res_b.is_err());

        let res_a = task_a.await.unwrap();
        assert!(
            res_a.as_ref().is_err_and(|err| err.cancelled),
            "superseded race must abort cleanly as cancelled, got {res_a:?}"
        );
        let backoff_attempts = coordinator.state.lock().unwrap().backoff.attempts();
        assert_eq!(
            backoff_attempts, 1,
            "superseded race must not double-advance backoff"
        );
    }
}
