//! Bounded signing scheduler implementing the post-quantum "Capacity" policy
//! at the shared [`crate::Signer`] boundary (ADR-0097, ADR-0116, Spec #1130,
//! #1124, #1137).
//!
//! # Policy Invariants
//!
//! - **Hardware and hybrid identities**: one dedicated OS thread and one active
//!   job per loaded identity (hybrid/composite executes both halves as one job).
//!   A stalled native call never spawns a replacement worker.
//! - **Software-only identities**: bounded CPU worker pool sharing the exact
//!   same admission, reservation, fairness, deadline, cancellation, late-discard,
//!   invalidation, and measurement rules.
//! - **Bounded waiting queue**: 16 waiting slots total, 4 reserved for
//!   [`SignOrigin::Local`] work and borrowable by [`SignOrigin::Inbound`] when
//!   idle. When local work arrives at capacity and inbound has borrowed reserved
//!   slots (`waiting_local < 4`), the newest waiting inbound borrower is evicted;
//!   otherwise excess work fails fast immediately.
//! - **Fairness**: FIFO within each class, serving 2 local jobs per 1 inbound
//!   job when both classes wait, and using full capacity when only one waits.
//! - **Deadlines & cancellation**: effective deadline is the earlier of 5 seconds
//!   from submission and any enclosing deadline, covering queueing, both hybrid
//!   signatures, bounded transient retries, and at most one handle reopen.
//!   Waiting capacity is freed immediately on cancellation, disconnect, shutdown,
//!   or expiry, and late worker results are discarded.
//! - **Permanent invalidation**: any permanent signing or reopen failure
//!   immediately invalidates the entire loaded identity, drops handles/keys,
//!   fails queued requests, notifies invalidation listeners, and rejects future
//!   work without touching hardware again.
//! - **Runtime independence**: pure `std` implementation with zero Tokio
//!   dependency so `shaman-thin-client` and `shaman-pairing` remain independent
//!   of a multithreaded Tokio runtime.

use std::{
    cell::{Cell, RefCell},
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, VecDeque},
    fmt,
    future::Future,
    num::NonZeroUsize,
    pin::Pin,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    task::{Context, Poll, Waker},
    thread,
    time::{Duration, Instant},
};

use crate::{
    codec::{CanonicalIdentity, IdentityAlgorithm, IdentityStrategy},
    signer::{SignError, Signer, SoftwareMlDsa87Signer},
};

/// Default maximum wall-clock budget per signing submission, including queueing,
/// both hybrid halves, transient retries, and at most one handle reopen.
pub const DEFAULT_SIGN_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum number of signing requests allowed to wait behind active worker(s).
pub const MAX_WAITING_SIGNATURES: usize = 16;

/// Waiting slots reserved for [`SignOrigin::Local`] work (borrowable by
/// [`SignOrigin::Inbound`] when idle and reclaimable from the newest waiting
/// inbound borrower when full).
pub const LOCAL_RESERVED_SLOTS: usize = 4;

/// Number of waiting local jobs served per waiting inbound job when both wait.
pub const LOCAL_TO_INBOUND_SERVICE_RATIO: u8 = 2;

/// Default maximum attempts when hardware reports a transient busy state.
pub const DEFAULT_BUSY_ATTEMPTS: usize = 3;

/// Default base backoff between transient busy retries.
pub const DEFAULT_BUSY_BACKOFF: Duration = Duration::from_millis(20);

/// Upper cap for default software-only CPU signing parallelism.
pub const MAX_DEFAULT_SOFTWARE_WORKERS: usize = 4;

/// Returns the default bounded CPU worker count for software-only identities.
pub fn default_software_workers() -> usize {
    thread::available_parallelism()
        .map(NonZeroUsize::get)
        .unwrap_or(2)
        .clamp(1, MAX_DEFAULT_SOFTWARE_WORKERS)
}

/// Origin class used for queue reservation and 2:1 fairness scheduling.
///
/// - [`SignOrigin::Local`]: initiating pairing, connecting to remotes,
///   maintaining our own relay logins/waiting connections, and local self-checks.
/// - [`SignOrigin::Inbound`]: serving incoming mTLS handshakes and answering a
///   join requested through a relay (including the proof on the outgoing relay
///   WebSocket opened to accept that join).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SignOrigin {
    Local,
    Inbound,
}

/// Cooperative cancellation token threaded through synchronous and async
/// signing callers (disconnects, future drops, enclosing timeouts, shutdown).
#[derive(Clone, Default)]
pub struct SignCancelToken(Arc<CancelInner>);

#[derive(Default)]
struct CancelInner {
    cancelled: AtomicBool,
    state: Mutex<CancelState>,
}

#[derive(Default)]
struct CancelState {
    next_id: u64,
    hooks: Vec<(u64, Box<dyn FnOnce() + Send>)>,
}

/// RAII handle that unregisters a cancellation hook when dropped, preventing
/// unbounded growth on long-lived shared tokens (such as server shutdown).
pub struct CancelRegistration {
    inner: Arc<CancelInner>,
    id: u64,
}

impl Drop for CancelRegistration {
    fn drop(&mut self) {
        if !self.inner.cancelled.load(Ordering::Acquire) {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.hooks.retain(|(entry_id, _)| *entry_id != self.id);
        }
    }
}

impl SignCancelToken {
    /// Creates a fresh uncancelled token.
    pub fn new() -> Self {
        Self::default()
    }

    /// Signals cancellation and invokes all registered hooks immediately.
    pub fn cancel(&self) {
        if self.0.cancelled.swap(true, Ordering::AcqRel) {
            return;
        }
        let hooks = {
            let mut state = self
                .0
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut state.hooks)
        };
        for (_, hook) in hooks {
            hook();
        }
    }

    /// Returns `true` once [`Self::cancel`] has been called.
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }

    /// Registers `hook` to run once if this token is cancelled. If already
    /// cancelled, runs `hook` immediately and returns `None`.
    pub fn register(&self, hook: impl FnOnce() + Send + 'static) -> Option<CancelRegistration> {
        if self.is_cancelled() {
            hook();
            return None;
        }
        let mut state = self
            .0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.0.cancelled.load(Ordering::Acquire) {
            drop(state);
            hook();
            return None;
        }
        let id = state.next_id;
        state.next_id = state.next_id.wrapping_add(1);
        state.hooks.push((id, Box::new(hook)));
        Some(CancelRegistration {
            inner: Arc::clone(&self.0),
            id,
        })
    }

    /// Creates a child token cancelled whenever `self` is cancelled, returning
    /// the child and an optional registration guard linking it to `self`.
    pub fn linked_child(&self) -> (Self, Option<CancelRegistration>) {
        let child = Self::new();
        let child_for_hook = child.clone();
        let registration = self.register(move || child_for_hook.cancel());
        (child, registration)
    }
}

impl fmt::Debug for SignCancelToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignCancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// Per-request signing context threaded through synchronous `rustls`, relay,
/// and direct callers: origin class, optional enclosing deadline, and
/// cooperative cancellation token.
#[derive(Clone, Debug)]
pub struct SignContext {
    pub origin: SignOrigin,
    pub enclosing_deadline: Option<Instant>,
    pub cancel: SignCancelToken,
}

impl SignContext {
    /// Constructs a signing context for `origin` with no enclosing deadline.
    pub fn new(origin: SignOrigin) -> Self {
        Self {
            origin,
            enclosing_deadline: None,
            cancel: SignCancelToken::new(),
        }
    }

    /// Constructs a [`SignOrigin::Local`] signing context.
    pub fn local() -> Self {
        Self::new(SignOrigin::Local)
    }

    /// Constructs a [`SignOrigin::Inbound`] signing context.
    pub fn inbound() -> Self {
        Self::new(SignOrigin::Inbound)
    }

    /// Bounds signing to finish no later than `deadline` (still capped at 5s
    /// from submission).
    pub fn with_enclosing_deadline(mut self, deadline: Instant) -> Self {
        self.enclosing_deadline = Some(match self.enclosing_deadline {
            Some(existing) => existing.min(deadline),
            None => deadline,
        });
        self
    }

    /// Bounds signing to finish within `budget` from `Instant::now()`.
    pub fn with_budget(self, budget: Duration) -> Self {
        match Instant::now().checked_add(budget) {
            Some(deadline) => self.with_enclosing_deadline(deadline),
            None => self,
        }
    }

    /// Attaches a cooperative cancellation token to this request.
    pub fn with_cancel(mut self, cancel: SignCancelToken) -> Self {
        self.cancel = cancel;
        self
    }
}

impl Default for SignContext {
    fn default() -> Self {
        Self::local()
    }
}

thread_local! {
    static ACTIVE_SIGN_CONTEXT: RefCell<Option<SignContext>> = const { RefCell::new(None) };
    /// Pointer address of the [`SchedulerInner`] currently executing on this
    /// worker thread (`0` on non-worker threads). Prevents
    /// [`SchedulerInner::wait_workers_exit`] from self-deadlocking if an
    /// invalidation listener drops the last `Arc<ScheduledSigner>` on the
    /// worker thread itself.
    static ACTIVE_WORKER_SCHEDULER: Cell<usize> = const { Cell::new(0) };
}

struct ActiveWorkerGuard(usize);

impl ActiveWorkerGuard {
    fn enter(inner: &SchedulerInner) -> Self {
        let ptr = std::ptr::from_ref(inner) as usize;
        let prev = ACTIVE_WORKER_SCHEDULER.with(|cell| cell.replace(ptr));
        Self(prev)
    }
}

impl Drop for ActiveWorkerGuard {
    fn drop(&mut self) {
        ACTIVE_WORKER_SCHEDULER.with(|cell| cell.set(self.0));
    }
}

/// Executes `f` with `context` installed as the thread-local [`SignContext`]
/// observed by synchronous `rustls::sign::Signer::sign` callbacks.
///
/// Panic-safe and nesting-safe: restores any previous context on unwind/return.
pub fn with_sign_context<R>(context: &SignContext, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<SignContext>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE_SIGN_CONTEXT.with(|cell| {
                *cell.borrow_mut() = self.0.take();
            });
        }
    }

    let previous = ACTIVE_SIGN_CONTEXT.with(|cell| cell.borrow_mut().replace(context.clone()));
    let _restore = Restore(previous);
    f()
}

/// Returns the thread-local [`SignContext`] installed by [`with_sign_context`],
/// if any.
pub fn current_sign_context() -> Option<SignContext> {
    ACTIVE_SIGN_CONTEXT.with(|cell| cell.borrow().clone())
}

/// RAII handle for a deadline timer registration on [`SigningClock`].
///
/// Dropping this handle cancels the registration immediately and releases its
/// cloned [`Waker`] without waiting for the deadline to expire.
pub struct DeadlineRegistration {
    cancel: Option<Box<dyn FnOnce() + Send>>,
    deadline: Instant,
    id: u64,
}

impl fmt::Debug for DeadlineRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeadlineRegistration")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Drop for DeadlineRegistration {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

/// Injectable monotonic clock so deadlines, retries, and queue delays can be
/// tested deterministically without production-scale sleeps.
pub trait SigningClock: Send + Sync {
    /// Returns the current monotonic timestamp.
    fn now(&self) -> Instant;

    /// Returns how long a `Condvar::wait_timeout` step should sleep before
    /// re-checking `deadline`, or `None` if `deadline` has already been reached.
    fn condvar_wait_step(&self, deadline: Instant) -> Option<Duration> {
        let now = self.now();
        if now >= deadline {
            None
        } else {
            Some(deadline.saturating_duration_since(now))
        }
    }

    /// Registers a `Condvar` notified whenever a controllable clock advances.
    fn register_condvar(&self, _cv: &Arc<Condvar>) {}

    /// Registers or updates a deduplicated [`Waker`] woken at or before
    /// `deadline`, storing the RAII cancellation guard in `slot` so repeated
    /// polls update in place and completion/drop frees the waker immediately.
    fn register_deadline_waker(
        &self,
        _slot: &mut Option<DeadlineRegistration>,
        _deadline: Instant,
        _waker: &Waker,
    ) {
    }
}

/// Pure-`std` lazy deadline timer shared by [`SystemSigningClock`] so async
/// [`PendingSignature`] and TLS handshake futures wake reliably at their
/// effective deadline without a Tokio timer or retaining completed wakers.
struct SystemDeadlineTimer {
    state: Mutex<SystemTimerState>,
    cv: Condvar,
}

#[derive(Default)]
struct SystemTimerState {
    next_id: u64,
    active: HashMap<u64, Waker>,
    heap: BinaryHeap<Reverse<(Instant, u64)>>,
}

impl SystemDeadlineTimer {
    fn global() -> &'static Self {
        static TIMER: OnceLock<SystemDeadlineTimer> = OnceLock::new();
        TIMER.get_or_init(|| {
            let timer = SystemDeadlineTimer {
                state: Mutex::new(SystemTimerState::default()),
                cv: Condvar::new(),
            };
            // Spawn one lightweight daemon thread lazily on first async deadline wait.
            let _ = thread::Builder::new()
                .name("shaman-sign-timer".to_owned())
                .spawn(|| Self::run_loop(Self::global()));
            timer
        })
    }

    fn register_or_update(
        &'static self,
        slot: &mut Option<DeadlineRegistration>,
        deadline: Instant,
        waker: &Waker,
    ) {
        let now = Instant::now();
        if now >= deadline {
            *slot = None;
            waker.wake_by_ref();
            return;
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        // Reuse existing registration in place when the deadline is unchanged
        // and the entry is still active, avoiding unbounded heap/waker growth
        // across repeated polls.
        if let Some(existing) = slot.as_ref()
            && existing.deadline == deadline
            && let Some(stored) = state.active.get_mut(&existing.id)
        {
            if !stored.will_wake(waker) {
                *stored = waker.clone();
            }
            return;
        }

        // Release any previous registration cleanly before inserting a new one.
        if let Some(mut old) = slot.take() {
            // Remove directly under our lock and disarm its Drop closure so we
            // don't re-lock `self.state`.
            old.cancel = None;
            state.active.remove(&old.id);
        }

        let earliest_before = Self::peek_live_deadline(&mut state);
        let id = state.next_id;
        state.next_id = state.next_id.wrapping_add(1);
        state.active.insert(id, waker.clone());
        state.heap.push(Reverse((deadline, id)));
        if earliest_before.is_none_or(|prev| deadline < prev) {
            self.cv.notify_one();
        }
        drop(state);

        *slot = Some(DeadlineRegistration {
            cancel: Some(Box::new(move || self.cancel(id))),
            deadline,
            id,
        });
    }

    fn cancel(&self, id: u64) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.active.remove(&id);
        // Compact stale heap entries when dead slots exceed live ones so
        // rapid reconnect churn cannot accumulate unbounded heap memory.
        let threshold = state.active.len().saturating_mul(2).max(64);
        if state.heap.len() > threshold {
            let state = &mut *state;
            let active = &state.active;
            let live_entries: Vec<_> = state
                .heap
                .drain()
                .filter(|Reverse((_, entry_id))| active.contains_key(entry_id))
                .collect();
            state.heap = BinaryHeap::from(live_entries);
        }
    }

    fn peek_live_deadline(state: &mut SystemTimerState) -> Option<Instant> {
        while let Some(&Reverse((deadline, id))) = state.heap.peek() {
            if state.active.contains_key(&id) {
                return Some(deadline);
            }
            state.heap.pop();
        }
        None
    }

    #[cfg(test)]
    fn active_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active
            .len()
    }

    fn run_loop(timer: &'static Self) {
        let mut state = timer
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            let now = Instant::now();
            let mut ready = Vec::new();
            while let Some(&Reverse((deadline, id))) = state.heap.peek() {
                if !state.active.contains_key(&id) {
                    state.heap.pop();
                    continue;
                }
                if deadline <= now {
                    state.heap.pop();
                    if let Some(waker) = state.active.remove(&id) {
                        ready.push(waker);
                    }
                } else {
                    break;
                }
            }
            if !ready.is_empty() {
                drop(state);
                for waker in ready {
                    waker.wake();
                }
                state = timer
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                continue;
            }
            state = match Self::peek_live_deadline(&mut state) {
                Some(next_deadline) => {
                    let wait = next_deadline.saturating_duration_since(now);
                    let (guard, _) = timer
                        .cv
                        .wait_timeout(state, wait)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard
                }
                None => timer
                    .cv
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            };
        }
    }
}

#[cfg(test)]
pub(crate) fn system_timer_active_count() -> usize {
    SystemDeadlineTimer::global().active_count()
}

/// Waits on `cv` while holding `guard` for one step toward `deadline` under `clock`.
fn wait_clock_step<'a, T>(
    clock: &dyn SigningClock,
    cv: &Condvar,
    guard: MutexGuard<'a, T>,
    deadline: Instant,
) -> MutexGuard<'a, T> {
    let Some(step) = clock.condvar_wait_step(deadline) else {
        return guard;
    };
    let (guard, _) = cv
        .wait_timeout(guard, step)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
}

/// Production monotonic clock backed by [`Instant::now`].
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemSigningClock;

impl SigningClock for SystemSigningClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn register_deadline_waker(
        &self,
        slot: &mut Option<DeadlineRegistration>,
        deadline: Instant,
        waker: &Waker,
    ) {
        SystemDeadlineTimer::global().register_or_update(slot, deadline, waker);
    }
}

/// Deterministic monotonic clock for tests (zero real sleeps).
#[cfg(any(test, feature = "test-support"))]
pub struct FakeSigningClock {
    origin: Instant,
    inner: Mutex<FakeClockInner>,
}

#[cfg(any(test, feature = "test-support"))]
struct FakeClockInner {
    offset: Duration,
    condvars: Vec<std::sync::Weak<Condvar>>,
    wakers: Vec<Waker>,
    last_wait_deadline: Option<Instant>,
}

#[cfg(any(test, feature = "test-support"))]
impl FakeSigningClock {
    /// Creates a controllable clock anchored at `Instant::now()`.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            origin: Instant::now(),
            inner: Mutex::new(FakeClockInner {
                offset: Duration::ZERO,
                condvars: Vec::new(),
                wakers: Vec::new(),
                last_wait_deadline: None,
            }),
        })
    }

    /// Advances the clock by `delta` and wakes every registered waiter.
    pub fn advance(&self, delta: Duration) {
        let (condvars, wakers) = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.offset += delta;
            let mut live = Vec::with_capacity(inner.condvars.len());
            inner.condvars.retain(|weak| match weak.upgrade() {
                Some(cv) => {
                    live.push(cv);
                    true
                }
                None => false,
            });
            let wakers = std::mem::take(&mut inner.wakers);
            (live, wakers)
        };
        for cv in condvars {
            cv.notify_all();
        }
        for waker in wakers {
            waker.wake();
        }
    }

    /// Returns the total simulated elapsed duration since creation.
    pub fn elapsed(&self) -> Duration {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .offset
    }

    /// Returns the most recent unexpired deadline passed to
    /// [`SigningClock::condvar_wait_step`], allowing tests to synchronize
    /// deterministically with retry-backoff sleeps before calling [`Self::advance`].
    pub fn last_wait_deadline(&self) -> Option<Instant> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last_wait_deadline
    }
}

#[cfg(any(test, feature = "test-support"))]
impl SigningClock for FakeSigningClock {
    fn now(&self) -> Instant {
        self.origin + self.elapsed()
    }

    fn condvar_wait_step(&self, deadline: Instant) -> Option<Duration> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = self.origin + inner.offset;
        if now >= deadline {
            None
        } else {
            inner.last_wait_deadline = Some(deadline);
            // `advance()` notifies registered condvars immediately; the short bound
            // eliminates any theoretical lost-wakeup window between `now()` and `wait`.
            Some(Duration::from_millis(2))
        }
    }

    fn register_condvar(&self, cv: &Arc<Condvar>) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.condvars.retain(|w| w.strong_count() > 0);
        if !inner.condvars.iter().any(|w| {
            w.upgrade()
                .is_some_and(|existing| Arc::ptr_eq(&existing, cv))
        }) {
            inner.condvars.push(Arc::downgrade(cv));
        }
    }

    fn register_deadline_waker(
        &self,
        _slot: &mut Option<DeadlineRegistration>,
        _deadline: Instant,
        waker: &Waker,
    ) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !inner.wakers.iter().any(|w| w.will_wake(waker)) {
            inner.wakers.push(waker.clone());
        }
    }
}

/// Terminal outcome of one signing submission (secret-free).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SignOutcome {
    /// Signature completed and delivered to the caller within deadline.
    Succeeded,
    /// Rejected immediately because all 16 waiting slots were occupied.
    QueueFull,
    /// Waiting inbound borrower evicted to reclaim a reserved local slot.
    EvictedForLocal,
    /// Cancelled by caller, disconnect, or future drop before delivery.
    Cancelled,
    /// Effective deadline expired (5s cap or earlier enclosing deadline).
    TimedOut,
    /// Signer was shut down before completion.
    Shutdown,
    /// Transient hardware or backend error (e.g. busy retries exhausted, locked).
    TransientFailure,
    /// Permanent hardware or backend failure that invalidated the loaded identity.
    PermanentFailure,
    /// Rejected because the loaded identity was already permanently invalidated.
    Invalidated,
}

/// Secret-free measurement emitted for every completed or rejected signing request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignMeasurement {
    pub origin: SignOrigin,
    pub strategy: IdentityStrategy,
    pub algorithm: IdentityAlgorithm,
    pub outcome: SignOutcome,
    /// Elapsed time waiting in the queue before starting (or before terminal
    /// rejection while queued).
    pub queue_delay: Duration,
    /// Elapsed time executing on a worker (including retries and reopen), if started.
    pub execution_duration: Option<Duration>,
    /// Total elapsed time from submission to terminal caller outcome.
    pub total_duration: Duration,
    /// Number of transient busy retries attempted for this request.
    pub busy_retries: u32,
    /// Whether a handle reopen was attempted (at most once per request).
    pub reopened: bool,
    /// Whether a late worker result was discarded after caller departure/expiry.
    pub late_result_discarded: bool,
}

/// Per-origin counters and worst-case queue delay summary (secret-free).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClassMetricsSnapshot {
    pub submitted: u64,
    pub succeeded: u64,
    pub queue_full: u64,
    pub evicted_for_local: u64,
    pub cancelled: u64,
    pub timed_out: u64,
    pub shutdown: u64,
    pub transient_failures: u64,
    pub permanent_failures: u64,
    pub invalidated: u64,
    pub queue_delay_max: Duration,
    pub queue_delay_sum: Duration,
    pub queue_delay_samples: u64,
}

/// Secret-free snapshot of queue delays, outcomes, and worker occupancy for a
/// [`ScheduledSigner`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SignMetricsSnapshot {
    pub local: ClassMetricsSnapshot,
    pub inbound: ClassMetricsSnapshot,
    pub busy_retries: u64,
    pub reopens: u64,
    pub late_results_discarded: u64,
    pub active_jobs: usize,
    pub peak_active_jobs: usize,
    pub waiting_local: usize,
    pub waiting_inbound: usize,
    pub peak_waiting: usize,
    pub spawned_workers: usize,
    pub max_workers: usize,
    pub execution_duration_max: Duration,
    pub execution_duration_sum: Duration,
    pub execution_samples: u64,
}

impl SignMetricsSnapshot {
    /// Total currently waiting jobs across both classes (`<= 16`).
    pub const fn waiting_total(&self) -> usize {
        self.waiting_local + self.waiting_inbound
    }

    /// Total succeeded signatures across both classes.
    pub const fn total_succeeded(&self) -> u64 {
        self.local.succeeded + self.inbound.succeeded
    }

    /// Worst-case observed queue delay across both classes.
    pub fn queue_delay_max(&self) -> Duration {
        self.local.queue_delay_max.max(self.inbound.queue_delay_max)
    }
}

/// Observer callback invoked outside scheduler locks for every secret-free
/// [`SignMeasurement`].
pub type SignObserver = Arc<dyn Fn(SignMeasurement) + Send + Sync>;

/// Callback invoked outside scheduler locks when a permanent failure
/// invalidates the loaded identity.
pub type InvalidationListener = Arc<dyn Fn(&str) + Send + Sync>;

/// Why a low-level [`HardwareSigningJob`] or [`SoftwareSigningJob`] attempt failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobFailure {
    /// Hardware is temporarily busy and may succeed after short backoff.
    Busy(String),
    /// Platform handle was lost (e.g. post-suspend TPM reset / CNG handle drop)
    /// and may recover after a single [`HardwareSigningJob::reopen`].
    HandleLost(String),
    /// Non-retryable transient failure (device locked, transient OS error).
    Transient(String),
    /// Confirmed permanent key loss, refusal, or corruption; immediately
    /// invalidates the entire loaded identity.
    Permanent(String),
}

impl From<SignError> for JobFailure {
    fn from(err: SignError) -> Self {
        match err {
            SignError::Transient(msg) => Self::Transient(msg),
            SignError::Permanent(msg) => Self::Permanent(msg),
        }
    }
}

/// Lock-free cooperative cancellation/deadline check passed into
/// [`HardwareSigningJob::sign_attempt`] and [`SoftwareSigningJob::sign_attempt`].
///
/// Composite/hybrid jobs check [`AttemptGuard::check`] between the hardware
/// P-256 signature and the software ML-DSA-65 signature so cancelled or expired
/// requests stop before spending CPU on the second half.
#[derive(Clone)]
pub struct AttemptGuard {
    aborted: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    deadline: Instant,
    clock: Arc<dyn SigningClock>,
}

impl AttemptGuard {
    /// Returns `true` if this job has been cancelled, expired, shut down, or
    /// invalidated and should abort before further work.
    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire)
            || self.stopped.load(Ordering::Acquire)
            || self.clock.now() >= self.deadline
    }

    /// Returns `Err(SignError::Transient)` if [`Self::is_aborted`] is `true`.
    pub fn check(&self) -> Result<(), SignError> {
        if self.is_aborted() {
            Err(SignError::transient("signing cancelled or expired"))
        } else {
            Ok(())
        }
    }
}

/// Platform hardware or hybrid key handle owned exclusively by the dedicated
/// signing thread of a hardware [`ScheduledSigner`].
///
/// Dropped on that same thread upon shutdown or permanent invalidation.
pub trait HardwareSigningJob: Send + 'static {
    /// Produces a complete signature for `message`. Hybrid/composite
    /// implementations execute both halves here as one job.
    fn sign_attempt(&mut self, message: &[u8], guard: &AttemptGuard)
    -> Result<Vec<u8>, JobFailure>;

    /// Reopens a lost platform handle. Called at most once per signing request.
    fn reopen(&mut self) -> Result<(), JobFailure>;
}

/// Thread-safe software signing job executed across the bounded CPU worker pool
/// of a software-only [`ScheduledSigner`].
pub trait SoftwareSigningJob: Send + Sync + 'static {
    /// Produces a complete signature for `message`.
    fn sign_attempt(&self, message: &[u8], guard: &AttemptGuard) -> Result<Vec<u8>, JobFailure>;
}

impl SoftwareSigningJob for SoftwareMlDsa87Signer {
    fn sign_attempt(&self, message: &[u8], guard: &AttemptGuard) -> Result<Vec<u8>, JobFailure> {
        guard.check()?;
        self.sign(message).map_err(JobFailure::from)
    }
}

/// Internal tuning and injectable dependencies for [`ScheduledSigner`].
///
/// Policy invariants (16 waiting slots, 4 borrowable local reservations,
/// 2:1 local-to-inbound fairness, 1 dedicated thread per hardware identity)
/// are fixed by the specification and are not weakened here.
#[derive(Clone)]
pub struct SigningSchedulerConfig {
    pub sign_timeout: Duration,
    pub busy_backoff: Duration,
    pub max_busy_attempts: usize,
    pub software_workers: usize,
    pub shutdown_timeout: Duration,
    pub clock: Arc<dyn SigningClock>,
    pub observer: Option<SignObserver>,
    pub on_permanent_invalidation: Option<InvalidationListener>,
}

impl Default for SigningSchedulerConfig {
    fn default() -> Self {
        Self {
            sign_timeout: DEFAULT_SIGN_TIMEOUT,
            busy_backoff: DEFAULT_BUSY_BACKOFF,
            max_busy_attempts: DEFAULT_BUSY_ATTEMPTS,
            software_workers: default_software_workers(),
            shutdown_timeout: DEFAULT_SIGN_TIMEOUT,
            clock: Arc::new(SystemSigningClock),
            observer: None,
            on_permanent_invalidation: None,
        }
    }
}

impl fmt::Debug for SigningSchedulerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningSchedulerConfig")
            .field("sign_timeout", &self.sign_timeout)
            .field("busy_backoff", &self.busy_backoff)
            .field("max_busy_attempts", &self.max_busy_attempts)
            .field("software_workers", &self.software_workers)
            .field("shutdown_timeout", &self.shutdown_timeout)
            .finish_non_exhaustive()
    }
}

impl SigningSchedulerConfig {
    pub fn with_sign_timeout(mut self, timeout: Duration) -> Self {
        self.sign_timeout = timeout;
        self.shutdown_timeout = timeout;
        self
    }

    pub fn with_busy_backoff(mut self, backoff: Duration) -> Self {
        self.busy_backoff = backoff;
        self
    }

    pub fn with_max_busy_attempts(mut self, attempts: usize) -> Self {
        self.max_busy_attempts = attempts.max(1);
        self
    }

    pub fn with_software_workers(mut self, workers: usize) -> Self {
        self.software_workers = workers.max(1);
        self
    }

    pub fn with_shutdown_timeout(mut self, timeout: Duration) -> Self {
        self.shutdown_timeout = timeout;
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn SigningClock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_observer(mut self, observer: SignObserver) -> Self {
        self.observer = Some(observer);
        self
    }

    pub fn with_invalidation_listener(mut self, listener: InvalidationListener) -> Self {
        self.on_permanent_invalidation = Some(listener);
        self
    }
}

// ---------------------------------------------------------------------------
// Scheduler internals
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobPhase {
    Queued,
    Running,
    Finished,
}

struct SlotState {
    phase: JobPhase,
    result: Option<Result<Vec<u8>, SignError>>,
    caller_gone: bool,
    waker: Option<Waker>,
    measured: bool,
    started_at: Option<Instant>,
    busy_retries: u32,
    reopened: bool,
}

struct JobSlot {
    id: u64,
    origin: SignOrigin,
    message: Vec<u8>,
    submitted_at: Instant,
    deadline: Instant,
    aborted: Arc<AtomicBool>,
    slot_state: Mutex<SlotState>,
}

impl JobSlot {
    fn new(
        id: u64,
        origin: SignOrigin,
        message: Vec<u8>,
        submitted_at: Instant,
        deadline: Instant,
        phase: JobPhase,
    ) -> Arc<Self> {
        Arc::new(Self {
            id,
            origin,
            message,
            submitted_at,
            deadline,
            aborted: Arc::new(AtomicBool::new(false)),
            slot_state: Mutex::new(SlotState {
                phase,
                result: None,
                caller_gone: false,
                waker: None,
                measured: false,
                started_at: None,
                busy_retries: 0,
                reopened: false,
            }),
        })
    }

    fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire)
    }
}

struct SchedulerState {
    dispatched: VecDeque<Arc<JobSlot>>,
    local_queue: VecDeque<Arc<JobSlot>>,
    inbound_queue: VecDeque<Arc<JobSlot>>,
    active_jobs: usize,
    spawned_workers: usize,
    live_workers: usize,
    local_streak: u8,
    shutdown: bool,
    invalidated: Option<String>,
    software_job: Option<Arc<dyn SoftwareSigningJob>>,
    invalidation_listeners: Vec<InvalidationListener>,
    metrics: SignMetricsSnapshot,
}

impl SchedulerState {
    fn new(
        max_workers: usize,
        software_job: Option<Arc<dyn SoftwareSigningJob>>,
        initial_listener: Option<InvalidationListener>,
    ) -> Self {
        let mut listeners = Vec::new();
        if let Some(listener) = initial_listener {
            listeners.push(listener);
        }
        let metrics = SignMetricsSnapshot {
            max_workers,
            ..SignMetricsSnapshot::default()
        };
        Self {
            dispatched: VecDeque::new(),
            local_queue: VecDeque::new(),
            inbound_queue: VecDeque::new(),
            active_jobs: 0,
            spawned_workers: 0,
            live_workers: 0,
            local_streak: 0,
            shutdown: false,
            invalidated: None,
            software_job,
            invalidation_listeners: listeners,
            metrics,
        }
    }

    fn waiting_total(&self) -> usize {
        self.local_queue.len() + self.inbound_queue.len()
    }

    fn update_gauges(&mut self) {
        self.metrics.active_jobs = self.active_jobs;
        self.metrics.peak_active_jobs = self.metrics.peak_active_jobs.max(self.active_jobs);
        self.metrics.waiting_local = self.local_queue.len();
        self.metrics.waiting_inbound = self.inbound_queue.len();
        self.metrics.peak_waiting = self.metrics.peak_waiting.max(self.waiting_total());
        self.metrics.spawned_workers = self.spawned_workers;
    }

    fn class_metrics_mut(&mut self, origin: SignOrigin) -> &mut ClassMetricsSnapshot {
        match origin {
            SignOrigin::Local => &mut self.metrics.local,
            SignOrigin::Inbound => &mut self.metrics.inbound,
        }
    }

    fn record_measurement(&mut self, measurement: SignMeasurement) {
        let class = self.class_metrics_mut(measurement.origin);
        match measurement.outcome {
            SignOutcome::Succeeded => class.succeeded += 1,
            SignOutcome::QueueFull => class.queue_full += 1,
            SignOutcome::EvictedForLocal => class.evicted_for_local += 1,
            SignOutcome::Cancelled => class.cancelled += 1,
            SignOutcome::TimedOut => class.timed_out += 1,
            SignOutcome::Shutdown => class.shutdown += 1,
            SignOutcome::TransientFailure => class.transient_failures += 1,
            SignOutcome::PermanentFailure => class.permanent_failures += 1,
            SignOutcome::Invalidated => class.invalidated += 1,
        }
        class.queue_delay_max = class.queue_delay_max.max(measurement.queue_delay);
        class.queue_delay_sum = class
            .queue_delay_sum
            .saturating_add(measurement.queue_delay);
        class.queue_delay_samples += 1;

        if let Some(exec) = measurement.execution_duration {
            self.metrics.execution_duration_max = self.metrics.execution_duration_max.max(exec);
            self.metrics.execution_duration_sum =
                self.metrics.execution_duration_sum.saturating_add(exec);
            self.metrics.execution_samples += 1;
        }
        self.metrics.busy_retries += u64::from(measurement.busy_retries);
        if measurement.reopened {
            self.metrics.reopens += 1;
        }
        if measurement.late_result_discarded {
            self.metrics.late_results_discarded += 1;
        }
        self.update_gauges();
    }
}

struct SchedulerInner {
    identity: CanonicalIdentity,
    max_workers: usize,
    is_software_pool: bool,
    sign_timeout: Duration,
    busy_backoff: Duration,
    max_busy_attempts: usize,
    shutdown_timeout: Duration,
    clock: Arc<dyn SigningClock>,
    observer: Option<SignObserver>,
    stopped: Arc<AtomicBool>,
    next_job_id: AtomicU64,
    state: Mutex<SchedulerState>,
    state_cv: Arc<Condvar>,
    ended_cv: Condvar,
}

impl SchedulerInner {
    fn lock_state(&self) -> MutexGuard<'_, SchedulerState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn emit_measurements(&self, measurements: Vec<SignMeasurement>) {
        if let Some(observer) = &self.observer {
            for m in measurements {
                observer(m);
            }
        }
    }

    fn emit_one(&self, measurement: Option<SignMeasurement>) {
        if let (Some(observer), Some(m)) = (&self.observer, measurement) {
            observer(m);
        }
    }

    fn immediate_measurement(&self, origin: SignOrigin, outcome: SignOutcome) -> SignMeasurement {
        SignMeasurement {
            origin,
            strategy: self.identity.strategy(),
            algorithm: self.identity.algorithm(),
            outcome,
            queue_delay: Duration::ZERO,
            execution_duration: None,
            total_duration: Duration::ZERO,
            busy_retries: 0,
            reopened: false,
            late_result_discarded: false,
        }
    }

    fn job_measurement(
        &self,
        job: &JobSlot,
        slot: &SlotState,
        outcome: SignOutcome,
        now: Instant,
        late_result_discarded: bool,
    ) -> SignMeasurement {
        let total_duration = now.saturating_duration_since(job.submitted_at);
        let (queue_delay, execution_duration) = match slot.started_at {
            Some(started) => (
                started.saturating_duration_since(job.submitted_at),
                Some(now.saturating_duration_since(started)),
            ),
            None => (total_duration, None),
        };
        SignMeasurement {
            origin: job.origin,
            strategy: self.identity.strategy(),
            algorithm: self.identity.algorithm(),
            outcome,
            queue_delay,
            execution_duration,
            total_duration,
            busy_retries: slot.busy_retries,
            reopened: slot.reopened,
            late_result_discarded,
        }
    }

    /// Terminates a queued job immediately under `state` lock, returning any
    /// waker and measurement to dispatch outside the lock.
    fn fail_queued_job_locked(
        &self,
        state: &mut SchedulerState,
        job: &Arc<JobSlot>,
        outcome: SignOutcome,
        error: SignError,
        now: Instant,
    ) -> (Option<Waker>, Option<SignMeasurement>) {
        job.aborted.store(true, Ordering::Release);
        let mut slot = job
            .slot_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.caller_gone = true;
        slot.phase = JobPhase::Finished;
        if slot.result.is_none() {
            slot.result = Some(Err(error));
        }
        let waker = slot.waker.take();
        let measurement = if !slot.measured {
            slot.measured = true;
            let m = self.job_measurement(job, &slot, outcome, now, false);
            state.record_measurement(m);
            Some(m)
        } else {
            None
        };
        (waker, measurement)
    }

    /// Purges all cancelled or expired jobs from both waiting queues so dead
    /// waiters never hold capacity or distort 2:1 fairness decisions.
    fn purge_dead_waiting_locked(
        &self,
        state: &mut SchedulerState,
        now: Instant,
        wakers: &mut Vec<Waker>,
        measurements: &mut Vec<SignMeasurement>,
    ) {
        let mut dead = Vec::new();
        for queue in [&mut state.local_queue, &mut state.inbound_queue] {
            let mut idx = 0;
            while idx < queue.len() {
                let is_cancelled = queue[idx].is_aborted();
                let is_expired = now >= queue[idx].deadline;
                if is_cancelled || is_expired {
                    let job = queue.remove(idx).expect("index in bounds");
                    dead.push((job, is_cancelled));
                } else {
                    idx += 1;
                }
            }
        }
        for (job, is_cancelled) in dead {
            let (outcome, err) = if is_cancelled {
                (
                    SignOutcome::Cancelled,
                    SignError::transient("signing cancelled"),
                )
            } else {
                (
                    SignOutcome::TimedOut,
                    SignError::transient("signing deadline expired while queued"),
                )
            };
            let (w, m) = self.fail_queued_job_locked(state, &job, outcome, err, now);
            if let Some(w) = w {
                wakers.push(w);
            }
            if let Some(m) = m {
                measurements.push(m);
            }
        }
        state.update_gauges();
    }

    /// Removes a cancelled/expired job from `dispatched` (decrementing
    /// `active_jobs`) or from `local_queue` / `inbound_queue`.
    fn remove_pending_job_locked(&self, state: &mut SchedulerState, job: &Arc<JobSlot>) {
        if let Some(pos) = state.dispatched.iter().position(|entry| entry.id == job.id) {
            state.dispatched.remove(pos);
            state.active_jobs = state.active_jobs.saturating_sub(1);
            return;
        }
        let queue = match job.origin {
            SignOrigin::Local => &mut state.local_queue,
            SignOrigin::Inbound => &mut state.inbound_queue,
        };
        if let Some(pos) = queue.iter().position(|entry| entry.id == job.id) {
            queue.remove(pos);
        }
    }

    /// Pops the next live job according to 2:1 local-to-inbound FIFO fairness.
    ///
    /// Returns `(job, from_dispatched)` so callers maintain the exact invariant
    /// `active_jobs == dispatched.len() + running_workers`.
    fn pop_next_job_locked(
        &self,
        state: &mut SchedulerState,
        now: Instant,
        wakers: &mut Vec<Waker>,
        measurements: &mut Vec<SignMeasurement>,
    ) -> Option<(Arc<JobSlot>, bool)> {
        while let Some(job) = state.dispatched.pop_front() {
            let cancelled = job.is_aborted();
            let expired = now >= job.deadline;
            if cancelled || expired {
                state.active_jobs = state.active_jobs.saturating_sub(1);
                let (outcome, err) = if cancelled {
                    (
                        SignOutcome::Cancelled,
                        SignError::transient("signing cancelled"),
                    )
                } else {
                    (
                        SignOutcome::TimedOut,
                        SignError::transient("signing deadline expired before execution"),
                    )
                };
                let (w, m) = self.fail_queued_job_locked(state, &job, outcome, err, now);
                if let Some(w) = w {
                    wakers.push(w);
                }
                if let Some(m) = m {
                    measurements.push(m);
                }
                continue;
            }
            return Some((job, true));
        }

        self.purge_dead_waiting_locked(state, now, wakers, measurements);

        let local_waiting = !state.local_queue.is_empty();
        let inbound_waiting = !state.inbound_queue.is_empty();

        let next = match (local_waiting, inbound_waiting) {
            (true, true) => {
                if state.local_streak < LOCAL_TO_INBOUND_SERVICE_RATIO {
                    state.local_streak += 1;
                    state.local_queue.pop_front()
                } else {
                    state.local_streak = 0;
                    state.inbound_queue.pop_front()
                }
            }
            (true, false) => {
                // Only local is waiting; do not penalize future 2:1 rounds once
                // inbound begins competing.
                state.local_streak = 0;
                state.local_queue.pop_front()
            }
            (false, true) => {
                state.local_streak = 0;
                state.inbound_queue.pop_front()
            }
            (false, false) => None,
        };
        state.update_gauges();
        next.map(|job| (job, false))
    }

    /// Cancels or times out a specific job when its caller cancels, drops its
    /// future, or reaches its effective deadline.
    fn caller_depart_job(&self, job: &Arc<JobSlot>, outcome: SignOutcome, error_message: &str) {
        let now = self.clock.now();
        job.aborted.store(true, Ordering::Release);

        let (waker, measurement) = {
            let mut state = self.lock_state();
            // If still waiting in any queue, remove immediately to free capacity.
            self.remove_pending_job_locked(&mut state, job);
            state.update_gauges();

            let mut slot = job
                .slot_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot.phase == JobPhase::Finished {
                // Worker already committed a terminal result & measurement; do not
                // overwrite `slot.result` or double-record metrics.
                return;
            }
            slot.caller_gone = true;
            let waker = slot.waker.take();
            if slot.result.is_none() {
                slot.result = Some(Err(SignError::transient(error_message)));
            }
            if slot.phase == JobPhase::Queued {
                slot.phase = JobPhase::Finished;
            }
            let measurement = if !slot.measured {
                slot.measured = true;
                let m = self.job_measurement(job, &slot, outcome, now, false);
                state.record_measurement(m);
                Some(m)
            } else {
                None
            };
            (waker, measurement)
        };

        // Emit measurement before waking the caller and any worker sleeping in backoff.
        self.emit_one(measurement);
        if let Some(waker) = waker {
            waker.wake();
        }
        self.state_cv.notify_all();
    }

    /// Triggers immediate permanent invalidation of the entire loaded identity,
    /// failing all waiting jobs, clearing software keys, and notifying listeners.
    ///
    /// Order guarantees:
    /// 1. The hardware handle (dropped by caller) and software key are dropped,
    ///    `state.invalidated` is latched, and all queued/dispatched jobs are
    ///    claimed under the lock BEFORE listeners run — so a listener dropping
    ///    the last `Arc<ScheduledSigner>` (calling `initiate_shutdown`) cannot
    ///    corrupt queued jobs into `SignOutcome::Shutdown` / `Transient`.
    /// 2. All `InvalidationListener` callbacks run outside locks BEFORE callers
    ///    are woken with `Err(Permanent)`, and `wait_workers_exit` never
    ///    self-deadlocks when dropped on this worker thread.
    fn trigger_permanent_invalidation(
        &self,
        failing_job: &Arc<JobSlot>,
        reason: String,
        busy_retries: u32,
        reopened: bool,
        now: Instant,
    ) {
        self.stopped.store(true, Ordering::Release);

        // Phase 1: atomically latch invalidation, take software keys, snapshot
        // listeners, and claim all queued/dispatched jobs before invoking
        // listeners (so any re-entrant `initiate_shutdown` cannot drain them as
        // `Shutdown` / `Transient`).
        let (listeners, dropped_software_job, pending) = {
            let mut state = self.lock_state();
            if state.invalidated.is_none() {
                state.invalidated = Some(reason.clone());
            }
            let dropped_software_job = state.software_job.take();
            let listeners = state.invalidation_listeners.clone();
            let drained_dispatched = state.dispatched.len();
            state.active_jobs = state.active_jobs.saturating_sub(drained_dispatched);
            let mut pending = Vec::new();
            pending.extend(state.dispatched.drain(..));
            pending.extend(state.local_queue.drain(..));
            pending.extend(state.inbound_queue.drain(..));
            state.update_gauges();
            (listeners, dropped_software_job, pending)
        };

        // Drop software keys and invoke invalidation listeners strictly outside locks
        // BEFORE publishing terminal results and releasing waiting callers.
        drop(dropped_software_job);
        for listener in listeners {
            listener(&reason);
        }

        // Phase 2: record metrics & fail the active job and every claimed queued/dispatched job.
        let (wakers, measurements) = {
            let mut state = self.lock_state();
            let mut wakers = Vec::new();
            let mut measurements = Vec::new();

            // Complete the job that observed the permanent failure.
            {
                let mut slot = failing_job
                    .slot_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                slot.phase = JobPhase::Finished;
                if slot.result.is_none() {
                    slot.result = Some(Err(SignError::permanent(reason.clone())));
                }
                if let Some(w) = slot.waker.take() {
                    wakers.push(w);
                }
                slot.busy_retries = busy_retries;
                slot.reopened = reopened;
                if !slot.measured {
                    slot.measured = true;
                    let m = self.job_measurement(
                        failing_job,
                        &slot,
                        SignOutcome::PermanentFailure,
                        now,
                        false,
                    );
                    state.record_measurement(m);
                    measurements.push(m);
                }
            }

            for job in pending {
                let (w, m) = self.fail_queued_job_locked(
                    &mut state,
                    &job,
                    SignOutcome::Invalidated,
                    SignError::permanent(reason.clone()),
                    now,
                );
                if let Some(w) = w {
                    wakers.push(w);
                }
                if let Some(m) = m {
                    measurements.push(m);
                }
            }

            state.update_gauges();
            (wakers, measurements)
        };

        self.emit_measurements(measurements);
        for waker in wakers {
            waker.wake();
        }
        self.state_cv.notify_all();
    }

    /// Marks the signer shut down and drains all waiting jobs immediately.
    fn initiate_shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        let now = self.clock.now();
        let (wakers, measurements, dropped_software_job) = {
            let mut state = self.lock_state();
            if state.shutdown {
                return;
            }
            state.shutdown = true;
            let dropped_software_job = state.software_job.take();
            let invalidated_reason = state.invalidated.clone();
            let mut wakers = Vec::new();
            let mut measurements = Vec::new();
            let drained_dispatched = state.dispatched.len();
            state.active_jobs = state.active_jobs.saturating_sub(drained_dispatched);
            let mut pending = Vec::new();
            pending.extend(state.dispatched.drain(..));
            pending.extend(state.local_queue.drain(..));
            pending.extend(state.inbound_queue.drain(..));
            for job in pending {
                let (outcome, err) = match &invalidated_reason {
                    Some(reason) => (
                        SignOutcome::Invalidated,
                        SignError::permanent(reason.clone()),
                    ),
                    None => (
                        SignOutcome::Shutdown,
                        SignError::transient("identity signer shut down"),
                    ),
                };
                let (w, m) = self.fail_queued_job_locked(&mut state, &job, outcome, err, now);
                if let Some(w) = w {
                    wakers.push(w);
                }
                if let Some(m) = m {
                    measurements.push(m);
                }
            }
            state.update_gauges();
            (wakers, measurements, dropped_software_job)
        };
        drop(dropped_software_job);
        self.emit_measurements(measurements);
        for waker in wakers {
            waker.wake();
        }
        self.state_cv.notify_all();
    }

    /// Waits up to `self.shutdown_timeout` (wall clock) for all spawned workers
    /// to close handles and exit cleanly without hanging on a stuck native call
    /// or self-deadlocking if dropped on one of this scheduler's own workers.
    fn wait_workers_exit(&self) {
        let self_ptr = std::ptr::from_ref(self) as usize;
        let on_own_worker = ACTIVE_WORKER_SCHEDULER.with(|cell| cell.get() == self_ptr);
        let target_live = usize::from(on_own_worker);

        let deadline = Instant::now() + self.shutdown_timeout;
        let mut state = self.lock_state();
        while state.live_workers > target_live {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            let (guard, timeout) = self
                .ended_cv
                .wait_timeout(state, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }

    /// Submits a signing job under the exact Capacity admission policy.
    fn submit(
        self: &Arc<Self>,
        message: Vec<u8>,
        context: &SignContext,
    ) -> Result<PendingSignature, SignError> {
        let now = self.clock.now();
        let default_deadline = now.checked_add(self.sign_timeout).unwrap_or(now);
        let deadline = match context.enclosing_deadline {
            Some(enclosing) => enclosing.min(default_deadline),
            None => default_deadline,
        };

        // Fast-path rejections before touching the waiting queue.
        if context.cancel.is_cancelled() {
            let m = {
                let mut state = self.lock_state();
                state.class_metrics_mut(context.origin).submitted += 1;
                let m = self.immediate_measurement(context.origin, SignOutcome::Cancelled);
                state.record_measurement(m);
                m
            };
            self.emit_one(Some(m));
            return Err(SignError::transient("signing cancelled"));
        }

        if now >= deadline {
            let m = {
                let mut state = self.lock_state();
                state.class_metrics_mut(context.origin).submitted += 1;
                let m = self.immediate_measurement(context.origin, SignOutcome::TimedOut);
                state.record_measurement(m);
                m
            };
            self.emit_one(Some(m));
            return Err(SignError::transient("signing deadline already expired"));
        }

        let mut wakers_to_wake = Vec::new();
        let mut measurements_to_emit = Vec::new();
        let mut spawn_software_worker = false;

        let job = {
            let mut state = self.lock_state();
            state.class_metrics_mut(context.origin).submitted += 1;

            if let Some(reason) = state.invalidated.clone() {
                let m = self.immediate_measurement(context.origin, SignOutcome::Invalidated);
                state.record_measurement(m);
                drop(state);
                self.emit_one(Some(m));
                return Err(SignError::permanent(reason));
            }
            if state.shutdown {
                let m = self.immediate_measurement(context.origin, SignOutcome::Shutdown);
                state.record_measurement(m);
                drop(state);
                self.emit_one(Some(m));
                return Err(SignError::transient("identity signer shut down"));
            }

            // Free any already-cancelled or expired waiting slots before admission.
            self.purge_dead_waiting_locked(
                &mut state,
                now,
                &mut wakers_to_wake,
                &mut measurements_to_emit,
            );

            let job_id = self.next_job_id.fetch_add(1, Ordering::Relaxed);

            if state.active_jobs < self.max_workers && state.waiting_total() == 0 {
                // Dispatch immediately to an idle worker (or spawn a bounded software worker).
                let job = JobSlot::new(
                    job_id,
                    context.origin,
                    message,
                    now,
                    deadline,
                    JobPhase::Running,
                );
                state.active_jobs += 1;
                state.dispatched.push_back(Arc::clone(&job));
                if self.is_software_pool && state.spawned_workers < self.max_workers {
                    state.spawned_workers += 1;
                    state.live_workers += 1;
                    spawn_software_worker = true;
                }
                state.update_gauges();
                job
            } else {
                // All workers busy: apply bounded 16-slot waiting policy with 4 borrowable
                // local reservations and newest-inbound-borrower reclamation.
                let waiting = state.waiting_total();
                if waiting >= MAX_WAITING_SIGNATURES {
                    if context.origin == SignOrigin::Local
                        && state.local_queue.len() < LOCAL_RESERVED_SLOTS
                    {
                        if let Some(evicted) = state.inbound_queue.pop_back() {
                            let (w, m) = self.fail_queued_job_locked(
                                &mut state,
                                &evicted,
                                SignOutcome::EvictedForLocal,
                                SignError::transient(
                                    "inbound signing request evicted to preserve local capacity",
                                ),
                                now,
                            );
                            if let Some(w) = w {
                                wakers_to_wake.push(w);
                            }
                            if let Some(m) = m {
                                measurements_to_emit.push(m);
                            }
                        } else {
                            let m =
                                self.immediate_measurement(context.origin, SignOutcome::QueueFull);
                            state.record_measurement(m);
                            measurements_to_emit.push(m);
                            drop(state);
                            for w in wakers_to_wake {
                                w.wake();
                            }
                            self.emit_measurements(measurements_to_emit);
                            return Err(SignError::transient(format!(
                                "{MAX_WAITING_SIGNATURES} signing requests are already waiting"
                            )));
                        }
                    } else {
                        let m = self.immediate_measurement(context.origin, SignOutcome::QueueFull);
                        state.record_measurement(m);
                        measurements_to_emit.push(m);
                        drop(state);
                        for w in wakers_to_wake {
                            w.wake();
                        }
                        self.emit_measurements(measurements_to_emit);
                        return Err(SignError::transient(format!(
                            "{MAX_WAITING_SIGNATURES} signing requests are already waiting"
                        )));
                    }
                }

                let job = JobSlot::new(
                    job_id,
                    context.origin,
                    message,
                    now,
                    deadline,
                    JobPhase::Queued,
                );
                match context.origin {
                    SignOrigin::Local => state.local_queue.push_back(Arc::clone(&job)),
                    SignOrigin::Inbound => state.inbound_queue.push_back(Arc::clone(&job)),
                }
                if self.is_software_pool && state.spawned_workers < self.max_workers {
                    state.spawned_workers += 1;
                    state.live_workers += 1;
                    spawn_software_worker = true;
                }
                state.update_gauges();
                job
            }
        };

        if spawn_software_worker && let Err(err) = self.spawn_software_worker() {
            // Roll back worker count. If the job was placed in `dispatched`
            // (and no other worker is running), fail it cleanly; if queued and
            // other workers exist, they will still service it.
            let mut fail_submit = false;
            {
                let mut state = self.lock_state();
                state.spawned_workers = state.spawned_workers.saturating_sub(1);
                state.live_workers = state.live_workers.saturating_sub(1);
                if state.live_workers == 0 {
                    fail_submit = true;
                    self.remove_pending_job_locked(&mut state, &job);
                    let (w, m) = self.fail_queued_job_locked(
                        &mut state,
                        &job,
                        SignOutcome::TransientFailure,
                        SignError::transient(format!(
                            "could not start software signing worker: {err}"
                        )),
                        self.clock.now(),
                    );
                    if let Some(w) = w {
                        wakers_to_wake.push(w);
                    }
                    if let Some(m) = m {
                        measurements_to_emit.push(m);
                    }
                }
                state.update_gauges();
            }
            if fail_submit {
                for w in wakers_to_wake {
                    w.wake();
                }
                self.emit_measurements(measurements_to_emit);
                return Err(SignError::transient(format!(
                    "could not start software signing worker: {err}"
                )));
            }
        }

        for w in wakers_to_wake {
            w.wake();
        }
        self.state_cv.notify_all();
        self.emit_measurements(measurements_to_emit);

        // Link cooperative cancellation token so cancelling immediately removes
        // queued jobs, wakes retry sleeps, and unblocks synchronous waiters.
        let inner_weak = Arc::downgrade(self);
        let job_weak = Arc::downgrade(&job);
        let cancel_registration = context.cancel.register(move || {
            if let (Some(inner), Some(job)) = (inner_weak.upgrade(), job_weak.upgrade()) {
                inner.caller_depart_job(&job, SignOutcome::Cancelled, "signing cancelled");
            }
        });

        Ok(PendingSignature {
            state: PendingState::Scheduled {
                inner: Arc::clone(self),
                job,
                _cancel_registration: cancel_registration,
                timer_registration: None,
            },
            deadline,
        })
    }

    fn spawn_software_worker(self: &Arc<Self>) -> std::io::Result<()> {
        let inner = Arc::clone(self);
        thread::Builder::new()
            .name("shaman-sw-signer".to_owned())
            .spawn(move || {
                inner.run_software_worker();
            })?;
        Ok(())
    }

    fn run_hardware_worker<J: HardwareSigningJob>(self: &Arc<Self>, handle: J) {
        let _worker_guard = ActiveWorkerGuard::enter(self);
        let mut handle = Some(handle);
        let mut holding_active = false;
        loop {
            let (job, wakers, measurements) = {
                let mut state = self.lock_state();
                let mut wakers: Vec<Waker> = Vec::new();
                let mut measurements: Vec<SignMeasurement> = Vec::new();
                loop {
                    let now = self.clock.now();
                    if state.shutdown || state.invalidated.is_some() {
                        // Closed before this worker is counted as gone:
                        // whoever drops the signer waits for that count alone.
                        drop(state);
                        drop(handle.take());
                        let mut state = self.lock_state();
                        if holding_active {
                            state.active_jobs = state.active_jobs.saturating_sub(1);
                        }
                        state.live_workers = state.live_workers.saturating_sub(1);
                        state.update_gauges();
                        drop(state);
                        for w in wakers {
                            w.wake();
                        }
                        self.emit_measurements(measurements);
                        self.ended_cv.notify_all();
                        return;
                    }

                    if let Some((next, from_dispatched)) =
                        self.pop_next_job_locked(&mut state, now, &mut wakers, &mut measurements)
                    {
                        match (holding_active, from_dispatched) {
                            (true, true) => {
                                // Both our previous running slot and `dispatched` were
                                // counted in `active_jobs`; release the previous slot.
                                state.active_jobs = state.active_jobs.saturating_sub(1);
                            }
                            (false, false) => {
                                // Transitioning from idle to running a queued job.
                                state.active_jobs += 1;
                                holding_active = true;
                            }
                            (false, true) => {
                                // `dispatched` already counted `active_jobs`.
                                holding_active = true;
                            }
                            (true, false) => {
                                // Reusing our active slot for a queued job.
                            }
                        }
                        {
                            let mut slot = next
                                .slot_state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            slot.phase = JobPhase::Running;
                            slot.started_at = Some(now);
                        }
                        state.update_gauges();
                        break (next, wakers, measurements);
                    }

                    if holding_active {
                        state.active_jobs = state.active_jobs.saturating_sub(1);
                        holding_active = false;
                        state.update_gauges();
                    }

                    if !wakers.is_empty() || !measurements.is_empty() {
                        let w_out = std::mem::take(&mut wakers);
                        let m_out = std::mem::take(&mut measurements);
                        drop(state);
                        for w in w_out {
                            w.wake();
                        }
                        self.emit_measurements(m_out);
                        state = self.lock_state();
                        continue;
                    }

                    state = self
                        .state_cv
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            };

            for w in wakers {
                w.wake();
            }
            self.emit_measurements(measurements);

            let invalidated = self.execute_hardware_job(&mut handle, &job);
            if invalidated {
                // Handle was already dropped on this thread before waking callers;
                // ensure it is gone and mark worker exited.
                drop(handle.take());
                let mut state = self.lock_state();
                if holding_active {
                    state.active_jobs = state.active_jobs.saturating_sub(1);
                }
                state.live_workers = state.live_workers.saturating_sub(1);
                state.update_gauges();
                drop(state);
                self.ended_cv.notify_all();
                return;
            }
        }
    }

    /// Executes one hardware (or hybrid) signing job with bounded busy retries,
    /// at most one handle reopen, pre-step deadline/cancellation checks, late
    /// result discard, and immediate permanent invalidation.
    ///
    /// Returns `true` if a permanent failure invalidated the identity.
    fn execute_hardware_job<J: HardwareSigningJob>(
        self: &Arc<Self>,
        handle_slot: &mut Option<J>,
        job: &Arc<JobSlot>,
    ) -> bool {
        let guard = AttemptGuard {
            aborted: Arc::clone(&job.aborted),
            stopped: Arc::clone(&self.stopped),
            deadline: job.deadline,
            clock: Arc::clone(&self.clock),
        };

        let mut busy_attempts: usize = 0;
        let mut busy_retries: u32 = 0;
        let mut reopened = false;

        loop {
            // Checkpoint before starting or retrying work.
            if self.job_aborted_before_step(job, busy_retries, reopened) {
                return false;
            }

            let attempt = {
                let Some(handle) = handle_slot.as_mut() else {
                    return true;
                };
                handle.sign_attempt(&job.message, &guard)
            };

            match attempt {
                Ok(signature) => {
                    self.complete_running_job(job, Ok(signature), busy_retries, reopened);
                    return false;
                }
                Err(JobFailure::Busy(why)) => {
                    busy_attempts += 1;
                    if busy_attempts >= self.max_busy_attempts {
                        self.complete_running_job(
                            job,
                            Err(SignError::transient(format!(
                                "hardware signer stayed busy over {} attempts: {why}",
                                self.max_busy_attempts
                            ))),
                            busy_retries,
                            reopened,
                        );
                        return false;
                    }
                    busy_retries += 1;
                    {
                        let mut slot = job
                            .slot_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        slot.busy_retries = busy_retries;
                    }
                    // Checkpoint before waiting out busy backoff.
                    if self.job_aborted_before_step(job, busy_retries, reopened) {
                        return false;
                    }
                    let backoff = self
                        .busy_backoff
                        .saturating_mul(u32::try_from(busy_attempts).unwrap_or(u32::MAX));
                    let wake_at = self
                        .clock
                        .now()
                        .checked_add(backoff)
                        .map_or(job.deadline, |target| target.min(job.deadline));
                    if !self.wait_retry_backoff(job, wake_at) {
                        self.job_aborted_before_step(job, busy_retries, reopened);
                        return false;
                    }
                }
                Err(JobFailure::HandleLost(why)) => {
                    if reopened {
                        self.complete_running_job(
                            job,
                            Err(SignError::transient(format!(
                                "hardware handle lost again after reopen: {why}"
                            ))),
                            busy_retries,
                            reopened,
                        );
                        return false;
                    }
                    // Checkpoint before attempting the single reopen.
                    if self.job_aborted_before_step(job, busy_retries, reopened) {
                        return false;
                    }
                    reopened = true;
                    {
                        let mut slot = job
                            .slot_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        slot.reopened = true;
                    }
                    let reopen_res = {
                        let Some(handle) = handle_slot.as_mut() else {
                            return true;
                        };
                        handle.reopen()
                    };
                    match reopen_res {
                        Ok(()) => {
                            // Loop to re-check deadline/cancellation and attempt signing again.
                        }
                        Err(JobFailure::Permanent(reason)) => {
                            // Drop hardware handle on its dedicated thread BEFORE
                            // waking callers or firing invalidation listeners.
                            drop(handle_slot.take());
                            self.trigger_permanent_invalidation(
                                job,
                                reason,
                                busy_retries,
                                reopened,
                                self.clock.now(),
                            );
                            return true;
                        }
                        Err(
                            JobFailure::Busy(reason)
                            | JobFailure::HandleLost(reason)
                            | JobFailure::Transient(reason),
                        ) => {
                            self.complete_running_job(
                                job,
                                Err(SignError::transient(format!(
                                    "hardware handle reopen failed: {reason}"
                                ))),
                                busy_retries,
                                reopened,
                            );
                            return false;
                        }
                    }
                }
                Err(JobFailure::Transient(reason)) => {
                    self.complete_running_job(
                        job,
                        Err(SignError::transient(reason)),
                        busy_retries,
                        reopened,
                    );
                    return false;
                }
                Err(JobFailure::Permanent(reason)) => {
                    // Drop hardware handle on its dedicated thread BEFORE
                    // waking callers or firing invalidation listeners, even if
                    // this caller already timed out or cancelled.
                    drop(handle_slot.take());
                    self.trigger_permanent_invalidation(
                        job,
                        reason,
                        busy_retries,
                        reopened,
                        self.clock.now(),
                    );
                    return true;
                }
            }
        }
    }

    fn run_software_worker(self: &Arc<Self>) {
        let _worker_guard = ActiveWorkerGuard::enter(self);
        let mut holding_active = false;
        loop {
            let (job, sw_job, wakers, measurements) = {
                let mut state = self.lock_state();
                let mut wakers: Vec<Waker> = Vec::new();
                let mut measurements: Vec<SignMeasurement> = Vec::new();
                loop {
                    let now = self.clock.now();
                    if state.shutdown || state.invalidated.is_some() {
                        if holding_active {
                            state.active_jobs = state.active_jobs.saturating_sub(1);
                        }
                        state.live_workers = state.live_workers.saturating_sub(1);
                        state.update_gauges();
                        drop(state);
                        for w in wakers {
                            w.wake();
                        }
                        self.emit_measurements(measurements);
                        self.ended_cv.notify_all();
                        return;
                    }

                    if let Some((next, from_dispatched)) =
                        self.pop_next_job_locked(&mut state, now, &mut wakers, &mut measurements)
                    {
                        let Some(sw_job) = state.software_job.clone() else {
                            if from_dispatched {
                                state.active_jobs = state.active_jobs.saturating_sub(1);
                            }
                            if holding_active {
                                state.active_jobs = state.active_jobs.saturating_sub(1);
                            }
                            state.live_workers = state.live_workers.saturating_sub(1);
                            state.update_gauges();
                            drop(state);
                            for w in wakers {
                                w.wake();
                            }
                            self.emit_measurements(measurements);
                            self.ended_cv.notify_all();
                            return;
                        };
                        match (holding_active, from_dispatched) {
                            (true, true) => {
                                state.active_jobs = state.active_jobs.saturating_sub(1);
                            }
                            (false, false) => {
                                state.active_jobs += 1;
                                holding_active = true;
                            }
                            (false, true) => {
                                holding_active = true;
                            }
                            (true, false) => {}
                        }
                        {
                            let mut slot = next
                                .slot_state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            slot.phase = JobPhase::Running;
                            slot.started_at = Some(now);
                        }
                        state.update_gauges();
                        break (next, sw_job, wakers, measurements);
                    }

                    if holding_active {
                        state.active_jobs = state.active_jobs.saturating_sub(1);
                        holding_active = false;
                        state.update_gauges();
                    }

                    if !wakers.is_empty() || !measurements.is_empty() {
                        let w_out = std::mem::take(&mut wakers);
                        let m_out = std::mem::take(&mut measurements);
                        drop(state);
                        for w in w_out {
                            w.wake();
                        }
                        self.emit_measurements(m_out);
                        state = self.lock_state();
                        continue;
                    }

                    state = self
                        .state_cv
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            };

            for w in wakers {
                w.wake();
            }
            self.emit_measurements(measurements);

            let guard = AttemptGuard {
                aborted: Arc::clone(&job.aborted),
                stopped: Arc::clone(&self.stopped),
                deadline: job.deadline,
                clock: Arc::clone(&self.clock),
            };

            if self.job_aborted_before_step(&job, 0, false) {
                drop(sw_job);
                continue;
            }

            let attempt = sw_job.sign_attempt(&job.message, &guard);
            drop(sw_job);

            match attempt {
                Ok(signature) => {
                    self.complete_running_job(&job, Ok(signature), 0, false);
                }
                Err(JobFailure::Permanent(reason)) => {
                    self.trigger_permanent_invalidation(&job, reason, 0, false, self.clock.now());
                    let mut state = self.lock_state();
                    if holding_active {
                        state.active_jobs = state.active_jobs.saturating_sub(1);
                    }
                    state.live_workers = state.live_workers.saturating_sub(1);
                    state.update_gauges();
                    drop(state);
                    self.ended_cv.notify_all();
                    return;
                }
                Err(
                    JobFailure::Busy(reason)
                    | JobFailure::HandleLost(reason)
                    | JobFailure::Transient(reason),
                ) => {
                    self.complete_running_job(&job, Err(SignError::transient(reason)), 0, false);
                }
            }
        }
    }

    /// Waits out busy retry backoff until `wake_at`, waking immediately on
    /// cancellation, shutdown, invalidation, or deadline expiry.
    ///
    /// Returns `true` if backoff completed with the job still live.
    fn wait_retry_backoff(&self, job: &Arc<JobSlot>, wake_at: Instant) -> bool {
        let mut state = self.lock_state();
        loop {
            if state.shutdown
                || state.invalidated.is_some()
                || job.is_aborted()
                || self.clock.now() >= job.deadline
            {
                return false;
            }
            if self.clock.now() >= wake_at {
                return true;
            }
            state = wait_clock_step(self.clock.as_ref(), &self.state_cv, state, wake_at);
        }
    }

    /// Checks whether a running job has been cancelled, expired, shut down, or
    /// invalidated before starting a signing attempt, retry, or reopen.
    fn job_aborted_before_step(
        &self,
        job: &Arc<JobSlot>,
        busy_retries: u32,
        reopened: bool,
    ) -> bool {
        let now = self.clock.now();
        let cancelled = job.is_aborted();
        let expired = now >= job.deadline;
        let stopped = self.stopped.load(Ordering::Acquire);
        if !cancelled && !expired && !stopped {
            return false;
        }

        let (waker, measurement) = {
            let mut state = self.lock_state();
            let (outcome, err) = if let Some(reason) = &state.invalidated {
                (
                    SignOutcome::Invalidated,
                    SignError::permanent(reason.clone()),
                )
            } else if state.shutdown {
                (
                    SignOutcome::Shutdown,
                    SignError::transient("identity signer shut down"),
                )
            } else if cancelled {
                (
                    SignOutcome::Cancelled,
                    SignError::transient("signing cancelled"),
                )
            } else {
                (
                    SignOutcome::TimedOut,
                    SignError::transient("signing deadline expired"),
                )
            };

            let mut slot = job
                .slot_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.busy_retries = busy_retries;
            slot.reopened = reopened;
            slot.phase = JobPhase::Finished;
            let waker = slot.waker.take();
            if slot.result.is_none() {
                slot.result = Some(Err(err));
            }
            let measurement = if !slot.measured {
                slot.measured = true;
                let m = self.job_measurement(job, &slot, outcome, now, false);
                state.record_measurement(m);
                Some(m)
            } else {
                None
            };
            (waker, measurement)
        };

        if let Some(w) = waker {
            w.wake();
        }
        self.state_cv.notify_all();
        self.emit_one(measurement);
        true
    }

    /// Completes a running job with `outcome_result`, atomically committing
    /// `slot.result`, `slot.phase`, and metrics under the lock so
    /// [`Self::caller_depart_job`] cannot race into `slot.result` after
    /// `SignOutcome::Succeeded` is recorded.
    fn complete_running_job(
        &self,
        job: &Arc<JobSlot>,
        outcome_result: Result<Vec<u8>, SignError>,
        busy_retries: u32,
        reopened: bool,
    ) {
        let now = self.clock.now();
        let (waker, measurement) = {
            let mut state = self.lock_state();
            let mut slot = job
                .slot_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.busy_retries = busy_retries;
            slot.reopened = reopened;
            slot.phase = JobPhase::Finished;

            let expired = now >= job.deadline;
            let late_or_aborted = slot.caller_gone
                || job.is_aborted()
                || expired
                || state.shutdown
                || state.invalidated.is_some();

            if late_or_aborted {
                let discarded_signature = outcome_result.is_ok();
                // Explicitly discard any late signature bytes.
                drop(outcome_result);
                let (outcome, err) = if let Some(reason) = &state.invalidated {
                    (
                        SignOutcome::Invalidated,
                        SignError::permanent(reason.clone()),
                    )
                } else if state.shutdown {
                    (
                        SignOutcome::Shutdown,
                        SignError::transient("identity signer shut down"),
                    )
                } else if slot.caller_gone || job.is_aborted() {
                    (
                        SignOutcome::Cancelled,
                        SignError::transient("signing cancelled"),
                    )
                } else {
                    (
                        SignOutcome::TimedOut,
                        SignError::transient("signing deadline expired"),
                    )
                };
                if slot.result.is_none() {
                    slot.result = Some(Err(err));
                }
                let waker = slot.waker.take();
                let measurement = if !slot.measured {
                    slot.measured = true;
                    let m = self.job_measurement(job, &slot, outcome, now, discarded_signature);
                    state.record_measurement(m);
                    Some(m)
                } else {
                    // Caller already timed out or cancelled earlier; record
                    // late signature discard without double-counting execution_samples.
                    if discarded_signature {
                        state.metrics.late_results_discarded += 1;
                    }
                    state.update_gauges();
                    None
                };
                (waker, measurement)
            } else {
                let outcome = match &outcome_result {
                    Ok(_) => SignOutcome::Succeeded,
                    Err(SignError::Transient(_)) => SignOutcome::TransientFailure,
                    Err(SignError::Permanent(_)) => SignOutcome::PermanentFailure,
                };
                // Commit `slot.result` atomically under the same lock as
                // `record_measurement` so no racing cancel/timeout can flip
                // a recorded `Succeeded` into `Cancelled` or `TimedOut`.
                slot.result = Some(outcome_result);
                let waker = slot.waker.take();
                let measurement = if !slot.measured {
                    slot.measured = true;
                    let m = self.job_measurement(job, &slot, outcome, now, false);
                    state.record_measurement(m);
                    Some(m)
                } else {
                    None
                };
                (waker, measurement)
            }
        };

        self.emit_one(measurement);
        if let Some(w) = waker {
            w.wake();
        }
        self.state_cv.notify_all();
    }
}

/// Handle to an admitted signing request.
///
/// - Implements [`Future`] using pure `std` (`Waker`, zero Tokio dependency).
/// - Provides [`Self::wait`] for synchronous callers (`rustls::sign::Signer`),
///   independently bounded by [`Self::effective_deadline`] and cancellation even
///   if the worker's native call is stuck.
/// - Dropping before completion cancels the request immediately, freeing any
///   queued slot and discarding late results.
pub struct PendingSignature {
    state: PendingState,
    deadline: Instant,
}

enum PendingState {
    Ready(Option<Result<Vec<u8>, SignError>>),
    Scheduled {
        inner: Arc<SchedulerInner>,
        job: Arc<JobSlot>,
        _cancel_registration: Option<CancelRegistration>,
        timer_registration: Option<DeadlineRegistration>,
    },
}

impl PendingSignature {
    /// Creates an immediately resolved [`PendingSignature`] (used by default
    /// trait implementations for unscheduled test signers).
    pub fn ready(result: Result<Vec<u8>, SignError>, deadline: Instant) -> Self {
        Self {
            state: PendingState::Ready(Some(result)),
            deadline,
        }
    }

    /// The effective deadline for this submission (`min(submitted + 5s, enclosing)`).
    pub const fn effective_deadline(&self) -> Instant {
        self.deadline
    }

    /// Cancels this signing request immediately, freeing waiting capacity if
    /// queued and flagging late-result discard if already executing.
    pub fn cancel(&self) {
        if let PendingState::Scheduled { inner, job, .. } = &self.state {
            inner.caller_depart_job(job, SignOutcome::Cancelled, "signing cancelled");
        }
    }

    /// Blocks the calling thread until this signature completes, is cancelled,
    /// is invalidated, shuts down, or reaches [`Self::effective_deadline`].
    ///
    /// Bounded independently of any stuck native call on the signing worker.
    pub fn wait(mut self) -> Result<Vec<u8>, SignError> {
        match &mut self.state {
            PendingState::Ready(res) => res
                .take()
                .unwrap_or_else(|| Err(SignError::transient("signature already consumed"))),
            PendingState::Scheduled { inner, job, .. } => {
                let inner = Arc::clone(inner);
                let job = Arc::clone(job);
                let mut state = inner.lock_state();
                loop {
                    {
                        let mut slot = job
                            .slot_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some(result) = slot.result.take() {
                            slot.phase = JobPhase::Finished;
                            return result;
                        }
                    }

                    if inner.clock.now() >= job.deadline {
                        drop(state);
                        inner.caller_depart_job(&job, SignOutcome::TimedOut, "signing timed out");
                        let mut slot = job
                            .slot_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        return slot
                            .result
                            .take()
                            .unwrap_or_else(|| Err(SignError::transient("signing timed out")));
                    }

                    state =
                        wait_clock_step(inner.clock.as_ref(), &inner.state_cv, state, job.deadline);
                }
            }
        }
    }
}

impl Future for PendingSignature {
    type Output = Result<Vec<u8>, SignError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match &mut self.state {
            PendingState::Ready(res) => Poll::Ready(
                res.take()
                    .unwrap_or_else(|| Err(SignError::transient("signature already consumed"))),
            ),
            PendingState::Scheduled {
                inner,
                job,
                timer_registration,
                ..
            } => {
                let inner = Arc::clone(inner);
                let job = Arc::clone(job);
                {
                    let mut slot = job
                        .slot_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(result) = slot.result.take() {
                        slot.phase = JobPhase::Finished;
                        drop(slot);
                        *timer_registration = None;
                        return Poll::Ready(result);
                    }
                    if inner.clock.now() < job.deadline {
                        slot.waker = Some(cx.waker().clone());
                        drop(slot);
                        inner.clock.register_deadline_waker(
                            timer_registration,
                            job.deadline,
                            cx.waker(),
                        );
                        return Poll::Pending;
                    }
                }
                *timer_registration = None;
                inner.caller_depart_job(&job, SignOutcome::TimedOut, "signing timed out");
                let mut slot = job
                    .slot_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Poll::Ready(
                    slot.result
                        .take()
                        .unwrap_or_else(|| Err(SignError::transient("signing timed out"))),
                )
            }
        }
    }
}

impl Drop for PendingSignature {
    fn drop(&mut self) {
        if let PendingState::Scheduled { inner, job, .. } = &self.state {
            let already_finished = {
                let slot = job
                    .slot_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                slot.phase == JobPhase::Finished || slot.caller_gone
            };
            if !already_finished {
                inner.caller_depart_job(job, SignOutcome::Cancelled, "signing cancelled");
            }
        }
    }
}

/// Bounded signing scheduler implementing [`Signer`] for hardware, hybrid, and
/// software-only canonical identities.
pub struct ScheduledSigner {
    inner: Arc<SchedulerInner>,
}

impl ScheduledSigner {
    /// Spawns one dedicated OS signing thread for a loaded hardware or hybrid
    /// identity. `open` runs on that thread and returns `(CanonicalIdentity, J)`.
    ///
    /// Never spawns a second worker even if a native call stalls.
    pub fn spawn_hardware<J>(
        open: impl FnOnce() -> Result<(CanonicalIdentity, J), SignError> + Send + 'static,
        config: SigningSchedulerConfig,
    ) -> Result<Self, SignError>
    where
        J: HardwareSigningJob,
    {
        Self::try_spawn_hardware(open, config, |err| {
            SignError::transient(format!("failed to start hardware signing thread: {err}"))
        })
    }

    /// Spawns one dedicated OS signing thread for a hardware or hybrid identity,
    /// mapping OS thread spawn failure via `map_spawn_err`.
    pub fn try_spawn_hardware<J, E>(
        open: impl FnOnce() -> Result<(CanonicalIdentity, J), E> + Send + 'static,
        config: SigningSchedulerConfig,
        mut map_spawn_err: impl FnMut(std::io::Error) -> E,
    ) -> Result<Self, E>
    where
        J: HardwareSigningJob,
        E: Send + 'static,
    {
        let (opened_tx, opened_rx) = mpsc::sync_channel::<Result<CanonicalIdentity, E>>(1);
        let (inner_tx, inner_rx) = mpsc::sync_channel::<Arc<SchedulerInner>>(1);

        thread::Builder::new()
            .name("shaman-pq-hw-signer".to_owned())
            .spawn(move || {
                let handle = match open() {
                    Ok((identity, handle)) => {
                        if opened_tx.send(Ok(identity)).is_err() {
                            drop(handle);
                            return;
                        }
                        handle
                    }
                    Err(err) => {
                        let _ = opened_tx.send(Err(err));
                        return;
                    }
                };
                let Ok(inner) = inner_rx.recv() else {
                    drop(handle);
                    return;
                };
                inner.run_hardware_worker(handle);
            })
            .map_err(&mut map_spawn_err)?;

        let identity = match opened_rx.recv() {
            Ok(res) => res?,
            Err(_) => {
                return Err(map_spawn_err(std::io::Error::other(
                    "hardware signing thread ended before opening key",
                )));
            }
        };

        let state_cv = Arc::new(Condvar::new());
        config.clock.register_condvar(&state_cv);

        let mut initial_state =
            SchedulerState::new(1, None, config.on_permanent_invalidation.clone());
        initial_state.spawned_workers = 1;
        initial_state.live_workers = 1;
        initial_state.update_gauges();

        let inner = Arc::new(SchedulerInner {
            identity,
            max_workers: 1,
            is_software_pool: false,
            sign_timeout: config.sign_timeout,
            busy_backoff: config.busy_backoff,
            max_busy_attempts: config.max_busy_attempts.max(1),
            shutdown_timeout: config.shutdown_timeout,
            clock: config.clock,
            observer: config.observer,
            stopped: Arc::new(AtomicBool::new(false)),
            next_job_id: AtomicU64::new(1),
            state: Mutex::new(initial_state),
            state_cv,
            ended_cv: Condvar::new(),
        });

        let _ = inner_tx.send(Arc::clone(&inner));
        Ok(Self { inner })
    }

    /// Creates a bounded CPU worker pool scheduler for a software-only ML-DSA-87
    /// identity, sharing the exact same 16-slot admission, reservation, 2:1
    /// fairness, deadline, cancellation, late-discard, invalidation, and metrics
    /// rules.
    pub fn new_software(signer: SoftwareMlDsa87Signer, config: SigningSchedulerConfig) -> Self {
        let identity = signer.identity().clone();
        Self::new_software_job(identity, Arc::new(signer), config)
    }

    /// Creates a bounded CPU worker pool scheduler around any thread-safe
    /// [`SoftwareSigningJob`].
    pub fn new_software_job(
        identity: CanonicalIdentity,
        job: Arc<dyn SoftwareSigningJob>,
        config: SigningSchedulerConfig,
    ) -> Self {
        let max_workers = config.software_workers.max(1);
        let state_cv = Arc::new(Condvar::new());
        config.clock.register_condvar(&state_cv);

        let initial_state = SchedulerState::new(
            max_workers,
            Some(job),
            config.on_permanent_invalidation.clone(),
        );

        let inner = Arc::new(SchedulerInner {
            identity,
            max_workers,
            is_software_pool: true,
            sign_timeout: config.sign_timeout,
            busy_backoff: config.busy_backoff,
            max_busy_attempts: config.max_busy_attempts.max(1),
            shutdown_timeout: config.shutdown_timeout,
            clock: config.clock,
            observer: config.observer,
            stopped: Arc::new(AtomicBool::new(false)),
            next_job_id: AtomicU64::new(1),
            state: Mutex::new(initial_state),
            state_cv,
            ended_cv: Condvar::new(),
        });
        Self { inner }
    }

    /// Returns a secret-free snapshot of queue delays, outcomes, and worker occupancy.
    pub fn metrics_snapshot(&self) -> SignMetricsSnapshot {
        self.inner.lock_state().metrics
    }

    /// Returns `true` once a permanent failure has invalidated this identity.
    pub fn is_invalidated(&self) -> bool {
        self.inner.lock_state().invalidated.is_some()
    }

    /// Returns the persistent permanent invalidation reason, if invalidated.
    pub fn invalidation_reason(&self) -> Option<String> {
        self.inner.lock_state().invalidated.clone()
    }

    /// Initiates immediate shutdown, freeing all queued capacity and waking
    /// waiting callers and workers.
    pub fn shutdown(&self) {
        self.inner.initiate_shutdown();
    }
}

impl Drop for ScheduledSigner {
    fn drop(&mut self) {
        self.inner.initiate_shutdown();
        self.inner.wait_workers_exit();
    }
}

impl Signer for ScheduledSigner {
    fn identity(&self) -> &CanonicalIdentity {
        &self.inner.identity
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, SignError> {
        let ctx = current_sign_context().unwrap_or_else(SignContext::local);
        self.sign_with_context(message, &ctx)
    }

    fn sign_with_context(
        &self,
        message: &[u8],
        context: &SignContext,
    ) -> Result<Vec<u8>, SignError> {
        self.inner.submit(message.to_vec(), context)?.wait()
    }

    fn submit_with_context(
        &self,
        message: Vec<u8>,
        context: &SignContext,
    ) -> Result<PendingSignature, SignError> {
        self.inner.submit(message, context)
    }

    fn signing_metrics(&self) -> Option<SignMetricsSnapshot> {
        Some(self.metrics_snapshot())
    }

    fn register_invalidation_listener(&self, listener: InvalidationListener) {
        let already = {
            let mut state = self.inner.lock_state();
            if let Some(reason) = state.invalidated.clone() {
                Some(reason)
            } else {
                state.invalidation_listeners.push(listener.clone());
                None
            }
        };
        if let Some(reason) = already {
            listener(&reason);
        }
    }
}

impl fmt::Debug for ScheduledSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let metrics = self.metrics_snapshot();
        f.debug_struct("ScheduledSigner")
            .field("strategy", &self.inner.identity.strategy())
            .field("algorithm", &self.inner.identity.algorithm())
            .field("fingerprint", &self.inner.identity.fingerprint())
            .field("active_jobs", &metrics.active_jobs)
            .field("waiting_local", &metrics.waiting_local)
            .field("waiting_inbound", &metrics.waiting_inbound)
            .field("max_workers", &metrics.max_workers)
            .finish()
    }
}
