//! Shared serving handshake admission across direct, WSL, carried (relay), and
//! future QUIC arrivals (Spec #1130 "Capacity", Decision #1124, Issue #1145).
//!
//! # Invariants
//!
//! - **Shared 64-slot handshake budget**: Direct, WSL, carried (relay), and
//!   future QUIC openings share one [`SERVING_HANDSHAKES_AT_ONCE`] (64)
//!   concurrency limit.
//! - **Bounded arrival buffers**: Dialled (direct/WSL) arrivals use a bounded
//!   queue ([`DIALLED_ARRIVALS_QUEUED`] = 1) and carried/QUIC arrivals use a
//!   bounded queue ([`CARRIED_ARRIVALS_QUEUED`] = 16). Excess arrivals are shed
//!   transiently without modifying peer, revocation, invite, or identity state.
//! - **Enclosing 10-second deadline including carried opening**: Each handshake
//!   enforces [`SERVING_HANDSHAKE_TIMEOUT`] (10 s default), or an earlier
//!   carried-opening deadline started when answering a relay join. The deadline
//!   and cancellation token are threaded into `SignContext::inbound()`.
//! - **Immediate slot release on establishment**: The handshake slot is dropped
//!   as soon as mutual PQ TLS 1.3 and post-handshake invariant checks succeed;
//!   established connections hold zero handshake slots.
//! - **Secret-free instrumentation**: Tracks per-way admission, establishment,
//!   auth refusal, timeout, cancellation, capacity/queue shedding, peak active
//!   handshakes, handshake & carried-opening latency, and TLS flight byte sizes
//!   without ever logging keys, tokens, nonces, or signatures.

use std::{
    fmt,
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};

use shaman_identity::{
    DeadlineRegistration, SignCancelToken, SignContext, SignOrigin, SigningClock,
    SystemSigningClock,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpListener,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc},
    task::{AbortHandle, JoinHandle},
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};

use super::tls::{AuthenticatedPeerConnection, ConnectionAuthError, pq_tls_accept_with_context};
use crate::{ByteStream, WslListener};

/// Default maximum concurrent serving TLS handshakes shared across direct,
/// WSL, carried (relay), and future QUIC arrivals (Spec #1130 "Capacity").
pub const SERVING_HANDSHAKES_AT_ONCE: usize = 64;

/// Default enclosing deadline for a serving TLS handshake including carried
/// opening (Spec #1130 "Capacity").
pub const SERVING_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Default bounded queue depth for dialled (direct TCP / WSL) arrivals waiting
/// for the serving acceptor.
pub const DIALLED_ARRIVALS_QUEUED: usize = 1;

/// Default bounded queue depth for carried (relay) and future QUIC arrivals
/// waiting for the serving acceptor; excess arrivals are shed immediately.
pub const CARRIED_ARRIVALS_QUEUED: usize = 16;

/// Default maximum concurrent relay join take-ups per waiting relay connection.
pub const RELAY_TAKE_UPS_AT_ONCE: usize = 16;

/// Transport arrival class sharing the serving handshake admission budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArrivalKind {
    Direct,
    Wsl,
    Relay,
    /// Reserved for future QUIC and concurrent race arrivals (#1070), sharing
    /// the exact same 64-slot serving handshake and signing budgets.
    Quic,
}

impl fmt::Display for ArrivalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Direct => f.write_str("direct"),
            Self::Wsl => f.write_str("wsl"),
            Self::Relay => f.write_str("relay"),
            Self::Quic => f.write_str("quic"),
        }
    }
}

/// Why an incoming serving arrival was shed transiently before or during
/// admission (never causes trust loss).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AdmissionShed {
    /// All [`SERVING_HANDSHAKES_AT_ONCE`] shared handshake slots are occupied.
    CapacityFull,
    /// The bounded arrival buffer for this transport is full.
    QueueFull,
    /// The serving endpoint is shutting down or has stopped serving.
    ShuttingDown,
    /// The carried opening already exhausted the enclosing handshake deadline.
    DeadlineExpired,
}

impl fmt::Display for AdmissionShed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CapacityFull => f.write_str("serving handshake capacity reached"),
            Self::QueueFull => f.write_str("serving arrival queue full"),
            Self::ShuttingDown => f.write_str("serving endpoint is shutting down"),
            Self::DeadlineExpired => f.write_str("enclosing handshake deadline already expired"),
        }
    }
}

impl std::error::Error for AdmissionShed {}

/// Configuration for [`ServingHandshakeAdmission`].
#[derive(Clone)]
pub struct ServingAdmissionConfig {
    pub max_handshakes: usize,
    pub handshake_timeout: Duration,
    pub dialled_queue_capacity: usize,
    pub carried_queue_capacity: usize,
    pub clock: Arc<dyn SigningClock>,
}

impl Default for ServingAdmissionConfig {
    fn default() -> Self {
        Self {
            max_handshakes: SERVING_HANDSHAKES_AT_ONCE,
            handshake_timeout: SERVING_HANDSHAKE_TIMEOUT,
            dialled_queue_capacity: DIALLED_ARRIVALS_QUEUED,
            carried_queue_capacity: CARRIED_ARRIVALS_QUEUED,
            clock: Arc::new(SystemSigningClock),
        }
    }
}

impl fmt::Debug for ServingAdmissionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServingAdmissionConfig")
            .field("max_handshakes", &self.max_handshakes)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("dialled_queue_capacity", &self.dialled_queue_capacity)
            .field("carried_queue_capacity", &self.carried_queue_capacity)
            .finish()
    }
}

impl ServingAdmissionConfig {
    pub fn with_max_handshakes(mut self, max_handshakes: usize) -> Self {
        self.max_handshakes = max_handshakes.max(1);
        self
    }

    pub fn with_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.handshake_timeout = timeout;
        self
    }

    pub fn with_dialled_queue_capacity(mut self, capacity: usize) -> Self {
        self.dialled_queue_capacity = capacity.max(1);
        self
    }

    pub fn with_carried_queue_capacity(mut self, capacity: usize) -> Self {
        self.carried_queue_capacity = capacity.max(1);
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn SigningClock>) -> Self {
        self.clock = clock;
        self
    }
}

/// Secret-free per-way counters for serving handshake admission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdmissionWayMetrics {
    pub admitted: u64,
    pub established: u64,
    pub refused_auth: u64,
    pub failed_transport: u64,
    pub timed_out: u64,
    pub cancelled: u64,
    pub shed_capacity: u64,
    pub shed_queue_full: u64,
}

impl AdmissionWayMetrics {
    pub const fn shed_total(&self) -> u64 {
        self.shed_capacity + self.shed_queue_full
    }
}

/// Secret-free snapshot of shared serving handshake admission and flight sizes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServingAdmissionMetricsSnapshot {
    pub max_handshakes: usize,
    pub active_handshakes: usize,
    pub peak_active_handshakes: usize,
    pub active_established: usize,
    pub peak_active_established: usize,
    pub direct: AdmissionWayMetrics,
    pub wsl: AdmissionWayMetrics,
    pub relay: AdmissionWayMetrics,
    pub quic: AdmissionWayMetrics,
    pub handshake_duration_max: Duration,
    pub handshake_duration_sum: Duration,
    pub handshake_samples: u64,
    pub carried_opening_duration_max: Duration,
    pub carried_opening_duration_sum: Duration,
    pub carried_opening_samples: u64,
    pub server_flight_bytes_max: u64,
    pub client_flight_bytes_max: u64,
}

impl ServingAdmissionMetricsSnapshot {
    pub const fn total_admitted(&self) -> u64 {
        self.direct.admitted + self.wsl.admitted + self.relay.admitted + self.quic.admitted
    }

    pub const fn total_established(&self) -> u64 {
        self.direct.established
            + self.wsl.established
            + self.relay.established
            + self.quic.established
    }

    pub const fn total_shed(&self) -> u64 {
        self.direct.shed_total()
            + self.wsl.shed_total()
            + self.relay.shed_total()
            + self.quic.shed_total()
    }

    pub const fn total_timed_out(&self) -> u64 {
        self.direct.timed_out + self.wsl.timed_out + self.relay.timed_out + self.quic.timed_out
    }

    pub const fn total_cancelled(&self) -> u64 {
        self.direct.cancelled + self.wsl.cancelled + self.relay.cancelled + self.quic.cancelled
    }

    pub const fn total_refused_auth(&self) -> u64 {
        self.direct.refused_auth
            + self.wsl.refused_auth
            + self.relay.refused_auth
            + self.quic.refused_auth
    }
}

#[derive(Default)]
struct AtomicWayMetrics {
    admitted: AtomicU64,
    established: AtomicU64,
    refused_auth: AtomicU64,
    failed_transport: AtomicU64,
    timed_out: AtomicU64,
    cancelled: AtomicU64,
    shed_capacity: AtomicU64,
    shed_queue_full: AtomicU64,
}

impl AtomicWayMetrics {
    fn snapshot(&self) -> AdmissionWayMetrics {
        AdmissionWayMetrics {
            admitted: self.admitted.load(Ordering::Acquire),
            established: self.established.load(Ordering::Acquire),
            refused_auth: self.refused_auth.load(Ordering::Acquire),
            failed_transport: self.failed_transport.load(Ordering::Acquire),
            timed_out: self.timed_out.load(Ordering::Acquire),
            cancelled: self.cancelled.load(Ordering::Acquire),
            shed_capacity: self.shed_capacity.load(Ordering::Acquire),
            shed_queue_full: self.shed_queue_full.load(Ordering::Acquire),
        }
    }
}

struct AtomicAdmissionMetrics {
    max_handshakes: usize,
    active_handshakes: AtomicUsize,
    peak_active_handshakes: AtomicUsize,
    active_established: AtomicUsize,
    peak_active_established: AtomicUsize,
    direct: AtomicWayMetrics,
    wsl: AtomicWayMetrics,
    relay: AtomicWayMetrics,
    quic: AtomicWayMetrics,
    handshake_duration_max_nanos: AtomicU64,
    handshake_duration_sum_nanos: AtomicU64,
    handshake_samples: AtomicU64,
    carried_opening_duration_max_nanos: AtomicU64,
    carried_opening_duration_sum_nanos: AtomicU64,
    carried_opening_samples: AtomicU64,
    server_flight_bytes_max: AtomicU64,
    client_flight_bytes_max: AtomicU64,
}

impl AtomicAdmissionMetrics {
    fn new(max_handshakes: usize) -> Self {
        Self {
            max_handshakes,
            active_handshakes: AtomicUsize::new(0),
            peak_active_handshakes: AtomicUsize::new(0),
            active_established: AtomicUsize::new(0),
            peak_active_established: AtomicUsize::new(0),
            direct: AtomicWayMetrics::default(),
            wsl: AtomicWayMetrics::default(),
            relay: AtomicWayMetrics::default(),
            quic: AtomicWayMetrics::default(),
            handshake_duration_max_nanos: AtomicU64::new(0),
            handshake_duration_sum_nanos: AtomicU64::new(0),
            handshake_samples: AtomicU64::new(0),
            carried_opening_duration_max_nanos: AtomicU64::new(0),
            carried_opening_duration_sum_nanos: AtomicU64::new(0),
            carried_opening_samples: AtomicU64::new(0),
            server_flight_bytes_max: AtomicU64::new(0),
            client_flight_bytes_max: AtomicU64::new(0),
        }
    }

    fn way(&self, kind: ArrivalKind) -> &AtomicWayMetrics {
        match kind {
            ArrivalKind::Direct => &self.direct,
            ArrivalKind::Wsl => &self.wsl,
            ArrivalKind::Relay => &self.relay,
            ArrivalKind::Quic => &self.quic,
        }
    }

    fn record_handshake_duration(&self, duration: Duration) {
        let nanos = duration.as_nanos().min(u128::from(u64::MAX)) as u64;
        self.handshake_duration_max_nanos
            .fetch_max(nanos, Ordering::AcqRel);
        self.handshake_duration_sum_nanos
            .fetch_add(nanos, Ordering::AcqRel);
        self.handshake_samples.fetch_add(1, Ordering::AcqRel);
    }

    fn record_carried_opening(&self, duration: Duration) {
        let nanos = duration.as_nanos().min(u128::from(u64::MAX)) as u64;
        self.carried_opening_duration_max_nanos
            .fetch_max(nanos, Ordering::AcqRel);
        self.carried_opening_duration_sum_nanos
            .fetch_add(nanos, Ordering::AcqRel);
        self.carried_opening_samples.fetch_add(1, Ordering::AcqRel);
    }

    fn record_flight_bytes(&self, server_bytes: u64, client_bytes: u64) {
        if server_bytes > 0 {
            self.server_flight_bytes_max
                .fetch_max(server_bytes, Ordering::AcqRel);
        }
        if client_bytes > 0 {
            self.client_flight_bytes_max
                .fetch_max(client_bytes, Ordering::AcqRel);
        }
    }

    fn snapshot(&self) -> ServingAdmissionMetricsSnapshot {
        ServingAdmissionMetricsSnapshot {
            max_handshakes: self.max_handshakes,
            active_handshakes: self.active_handshakes.load(Ordering::Acquire),
            peak_active_handshakes: self.peak_active_handshakes.load(Ordering::Acquire),
            active_established: self.active_established.load(Ordering::Acquire),
            peak_active_established: self.peak_active_established.load(Ordering::Acquire),
            direct: self.direct.snapshot(),
            wsl: self.wsl.snapshot(),
            relay: self.relay.snapshot(),
            quic: self.quic.snapshot(),
            handshake_duration_max: Duration::from_nanos(
                self.handshake_duration_max_nanos.load(Ordering::Acquire),
            ),
            handshake_duration_sum: Duration::from_nanos(
                self.handshake_duration_sum_nanos.load(Ordering::Acquire),
            ),
            handshake_samples: self.handshake_samples.load(Ordering::Acquire),
            carried_opening_duration_max: Duration::from_nanos(
                self.carried_opening_duration_max_nanos
                    .load(Ordering::Acquire),
            ),
            carried_opening_duration_sum: Duration::from_nanos(
                self.carried_opening_duration_sum_nanos
                    .load(Ordering::Acquire),
            ),
            carried_opening_samples: self.carried_opening_samples.load(Ordering::Acquire),
            server_flight_bytes_max: self.server_flight_bytes_max.load(Ordering::Acquire),
            client_flight_bytes_max: self.client_flight_bytes_max.load(Ordering::Acquire),
        }
    }
}

/// Terminal non-established outcome recorded on a [`HandshakeSlot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandshakeFailureKind {
    AuthRefused,
    TransportFailed,
    TimedOut,
    Cancelled,
}

/// Error returned when a serving PQ mTLS handshake does not establish.
#[derive(Debug)]
pub enum ServingHandshakeError {
    Shed(AdmissionShed),
    TimedOut,
    Cancelled,
    AuthInvariant(ConnectionAuthError),
    Io(io::Error),
}

impl fmt::Display for ServingHandshakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shed(shed) => write!(f, "handshake shed transiently: {shed}"),
            Self::TimedOut => f.write_str("serving TLS handshake exceeded enclosing deadline"),
            Self::Cancelled => f.write_str("serving TLS handshake cancelled"),
            Self::AuthInvariant(err) => {
                write!(f, "serving TLS post-handshake check failed: {err}")
            }
            Self::Io(err) => write!(f, "serving TLS handshake failed: {err}"),
        }
    }
}

impl std::error::Error for ServingHandshakeError {}

/// RAII guard for one established serving connection. Holds ZERO handshake
/// admission slots while tracking active established connection count.
pub struct EstablishedGuard {
    metrics: Arc<AtomicAdmissionMetrics>,
}

impl Drop for EstablishedGuard {
    fn drop(&mut self) {
        self.metrics
            .active_established
            .fetch_sub(1, Ordering::AcqRel);
    }
}

/// Zero-buffering byte-counting stream wrapper that records TLS handshake
/// flight byte totals and stops counting once [`Self::stop_counting`] is
/// called upon establishment.
pub struct CountingStream<IO> {
    inner: IO,
    counting: Arc<AtomicBool>,
    read_bytes: Arc<AtomicU64>,
    written_bytes: Arc<AtomicU64>,
}

impl<IO> CountingStream<IO> {
    fn new(inner: IO) -> (Self, Arc<AtomicBool>, Arc<AtomicU64>, Arc<AtomicU64>) {
        let counting = Arc::new(AtomicBool::new(true));
        let read_bytes = Arc::new(AtomicU64::new(0));
        let written_bytes = Arc::new(AtomicU64::new(0));
        (
            Self {
                inner,
                counting: Arc::clone(&counting),
                read_bytes: Arc::clone(&read_bytes),
                written_bytes: Arc::clone(&written_bytes),
            },
            counting,
            read_bytes,
            written_bytes,
        )
    }

    /// Accesses the wrapped underlying stream.
    pub fn get_ref(&self) -> &IO {
        &self.inner
    }
}

impl<IO: AsyncRead + Unpin> AsyncRead for CountingStream<IO> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.inner).poll_read(cx, buf);
        if self.counting.load(Ordering::Relaxed)
            && let Poll::Ready(Ok(())) = &poll
        {
            let delta = buf.filled().len().saturating_sub(before) as u64;
            if delta > 0 {
                self.read_bytes.fetch_add(delta, Ordering::Relaxed);
            }
        }
        poll
    }
}

impl<IO: AsyncWrite + Unpin> AsyncWrite for CountingStream<IO> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let poll = Pin::new(&mut self.inner).poll_write(cx, buf);
        if self.counting.load(Ordering::Relaxed)
            && let Poll::Ready(Ok(n)) = &poll
            && *n > 0
        {
            self.written_bytes.fetch_add(*n as u64, Ordering::Relaxed);
        }
        poll
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// An established post-quantum mutual TLS 1.3 serving connection whose
/// handshake admission slot has already been released.
pub struct EstablishedPqConnection<IO> {
    pub stream: TlsStream<CountingStream<IO>>,
    pub authenticated: AuthenticatedPeerConnection,
    pub kind: ArrivalKind,
    pub server_flight_bytes: u64,
    pub client_flight_bytes: u64,
    pub _established: EstablishedGuard,
}

/// RAII handle for one active handshake slot out of the shared 64-slot serving
/// admission budget.
///
/// Dropping this handle releases the slot immediately (even on task abort or
/// cancellation) and cancels the associated [`SignCancelToken`].
pub struct HandshakeSlot {
    _permit: OwnedSemaphorePermit,
    kind: ArrivalKind,
    enclosing_deadline: Instant,
    started_at: Instant,
    cancel: SignCancelToken,
    _shutdown_link: Option<shaman_identity::CancelRegistration>,
    clock: Arc<dyn SigningClock>,
    metrics: Arc<AtomicAdmissionMetrics>,
    settled: bool,
}

impl HandshakeSlot {
    /// Transport arrival class occupying this slot.
    pub const fn kind(&self) -> ArrivalKind {
        self.kind
    }

    /// Enclosing deadline covering both any carried opening and the TLS
    /// handshake.
    pub const fn enclosing_deadline(&self) -> Instant {
        self.enclosing_deadline
    }

    /// Cooperative cancellation token linked to the serving endpoint's
    /// shutdown token and cancelled automatically if this slot drops early.
    pub fn cancel_token(&self) -> SignCancelToken {
        self.cancel.clone()
    }

    /// Remaining wall-clock budget before [`Self::enclosing_deadline`].
    pub fn remaining(&self) -> Duration {
        self.enclosing_deadline
            .saturating_duration_since(self.clock.now())
    }

    /// Builds the inbound [`SignContext`] for this handshake, always classified
    /// as [`SignOrigin::Inbound`] and carrying the enclosing deadline and
    /// cancellation token.
    pub fn sign_context(&self) -> SignContext {
        SignContext::new(SignOrigin::Inbound)
            .with_enclosing_deadline(self.enclosing_deadline)
            .with_cancel(self.cancel.clone())
    }

    /// Marks the handshake established, **immediately releasing the handshake
    /// admission slot** and returning an [`EstablishedGuard`] that holds zero
    /// handshake slots.
    pub fn into_established(mut self) -> EstablishedGuard {
        self.settled = true;
        let elapsed = self.clock.now().saturating_duration_since(self.started_at);
        self.metrics.record_handshake_duration(elapsed);
        self.metrics
            .way(self.kind)
            .established
            .fetch_add(1, Ordering::AcqRel);
        let active_est = self
            .metrics
            .active_established
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        self.metrics
            .peak_active_established
            .fetch_max(active_est, Ordering::AcqRel);
        let metrics = Arc::clone(&self.metrics);
        // Dropping `self` here releases `_permit` and decrements `active_handshakes`.
        drop(self);
        EstablishedGuard { metrics }
    }

    /// Marks the handshake as ended with `failure` and releases the slot.
    pub fn finish_failed(mut self, failure: HandshakeFailureKind) {
        self.settled = true;
        let way = self.metrics.way(self.kind);
        match failure {
            HandshakeFailureKind::AuthRefused => {
                way.refused_auth.fetch_add(1, Ordering::AcqRel);
            }
            HandshakeFailureKind::TransportFailed => {
                way.failed_transport.fetch_add(1, Ordering::AcqRel);
            }
            HandshakeFailureKind::TimedOut => {
                way.timed_out.fetch_add(1, Ordering::AcqRel);
            }
            HandshakeFailureKind::Cancelled => {
                way.cancelled.fetch_add(1, Ordering::AcqRel);
            }
        }
        self.cancel.cancel();
    }
}

impl Drop for HandshakeSlot {
    fn drop(&mut self) {
        self.metrics
            .active_handshakes
            .fetch_sub(1, Ordering::AcqRel);
        if !self.settled {
            self.cancel.cancel();
            self.metrics
                .way(self.kind)
                .cancelled
                .fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// Shared serving handshake admission controller enforcing one 64-slot budget,
/// bounded arrival queues, enclosing 10-second deadlines (including carried
/// opening), immediate slot release on establishment, and secret-free metrics
/// across Direct, WSL, Carried (Relay), and future QUIC arrivals.
#[derive(Clone)]
pub struct ServingHandshakeAdmission {
    config: ServingAdmissionConfig,
    slots: Arc<Semaphore>,
    metrics: Arc<AtomicAdmissionMetrics>,
    shutdown: SignCancelToken,
}

impl Default for ServingHandshakeAdmission {
    fn default() -> Self {
        Self::new(ServingAdmissionConfig::default())
    }
}

impl ServingHandshakeAdmission {
    pub fn new(config: ServingAdmissionConfig) -> Self {
        let max = config.max_handshakes.max(1);
        Self {
            slots: Arc::new(Semaphore::new(max)),
            metrics: Arc::new(AtomicAdmissionMetrics::new(max)),
            shutdown: SignCancelToken::new(),
            config,
        }
    }

    /// Returns the configured admission limits.
    pub fn config(&self) -> &ServingAdmissionConfig {
        &self.config
    }

    /// Returns the number of currently available handshake slots.
    pub fn available_slots(&self) -> usize {
        self.slots.available_permits()
    }

    /// Returns a secret-free snapshot of admission occupancy, per-way
    /// outcomes, latencies, and TLS flight byte sizes.
    pub fn metrics_snapshot(&self) -> ServingAdmissionMetricsSnapshot {
        self.metrics.snapshot()
    }

    /// Records that a bounded arrival queue shed an incoming arrival
    /// transiently without losing trust.
    pub fn record_queue_shed(&self, kind: ArrivalKind) {
        self.metrics
            .way(kind)
            .shed_queue_full
            .fetch_add(1, Ordering::AcqRel);
    }

    /// Records the elapsed time spent in carried opening prior to TLS
    /// handshake admission.
    pub fn record_carried_opening(&self, duration: Duration) {
        self.metrics.record_carried_opening(duration);
    }

    /// Cancels all in-flight serving handshakes immediately and rejects future
    /// handshake admission.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
        self.slots.close();
    }

    /// Non-blocking check for one free shared serving handshake slot without
    /// recording a capacity shed. Callers pass the returned permit into
    /// [`Self::admit_reserved_slot`] immediately when an arrival is ready, or
    /// fall back to [`Self::reserve_slot`] when all slots are currently busy.
    pub fn try_reserve_slot(&self) -> Option<OwnedSemaphorePermit> {
        if self.shutdown.is_cancelled() {
            return None;
        }
        let permit = self.slots.clone().try_acquire_owned().ok()?;
        if self.shutdown.is_cancelled() {
            return None;
        }
        Some(permit)
    }

    /// Waits until one shared serving handshake slot is available without
    /// pulling an arrival from its queue, returning `None` once shutdown is
    /// signalled. Callers pass the returned permit into
    /// [`Self::admit_reserved_slot`] as soon as an arrival is dequeued.
    pub async fn reserve_slot(&self) -> Option<OwnedSemaphorePermit> {
        if self.shutdown.is_cancelled() {
            return None;
        }
        let permit = self.slots.clone().acquire_owned().await.ok()?;
        if self.shutdown.is_cancelled() {
            return None;
        }
        Some(permit)
    }

    /// Converts a permit obtained from [`Self::reserve_slot`] into an active
    /// [`HandshakeSlot`], recording admission metrics and enclosing deadline
    /// checks.
    pub fn admit_reserved_slot(
        &self,
        permit: OwnedSemaphorePermit,
        kind: ArrivalKind,
        enclosing_deadline: Option<Instant>,
    ) -> Result<HandshakeSlot, AdmissionShed> {
        if self.shutdown.is_cancelled() {
            return Err(AdmissionShed::ShuttingDown);
        }
        let now = self.config.clock.now();
        let default_deadline = now
            .checked_add(self.config.handshake_timeout)
            .unwrap_or(now);
        let effective_deadline = match enclosing_deadline {
            Some(existing) => existing.min(default_deadline),
            None => default_deadline,
        };
        if now >= effective_deadline {
            self.metrics
                .way(kind)
                .timed_out
                .fetch_add(1, Ordering::AcqRel);
            return Err(AdmissionShed::DeadlineExpired);
        }
        let active = self
            .metrics
            .active_handshakes
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        self.metrics
            .peak_active_handshakes
            .fetch_max(active, Ordering::AcqRel);
        self.metrics
            .way(kind)
            .admitted
            .fetch_add(1, Ordering::AcqRel);
        let (cancel, shutdown_link) = self.shutdown.linked_child();
        Ok(HandshakeSlot {
            _permit: permit,
            kind,
            enclosing_deadline: effective_deadline,
            started_at: now,
            cancel,
            _shutdown_link: shutdown_link,
            clock: Arc::clone(&self.config.clock),
            metrics: Arc::clone(&self.metrics),
            settled: false,
        })
    }

    /// Attempts to acquire one shared handshake slot immediately without
    /// waiting. Sheds transiently with [`AdmissionShed::CapacityFull`] when
    /// all 64 slots are occupied.
    pub fn try_acquire_slot(
        &self,
        kind: ArrivalKind,
        enclosing_deadline: Option<Instant>,
    ) -> Result<HandshakeSlot, AdmissionShed> {
        if self.shutdown.is_cancelled() {
            return Err(AdmissionShed::ShuttingDown);
        }
        let now = self.config.clock.now();
        let default_deadline = now
            .checked_add(self.config.handshake_timeout)
            .unwrap_or(now);
        let effective_deadline = match enclosing_deadline {
            Some(existing) => existing.min(default_deadline),
            None => default_deadline,
        };
        if now >= effective_deadline {
            self.metrics
                .way(kind)
                .timed_out
                .fetch_add(1, Ordering::AcqRel);
            return Err(AdmissionShed::DeadlineExpired);
        }
        let permit = match self.slots.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                self.metrics
                    .way(kind)
                    .shed_capacity
                    .fetch_add(1, Ordering::AcqRel);
                return Err(AdmissionShed::CapacityFull);
            }
        };
        let active = self
            .metrics
            .active_handshakes
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        self.metrics
            .peak_active_handshakes
            .fetch_max(active, Ordering::AcqRel);
        self.metrics
            .way(kind)
            .admitted
            .fetch_add(1, Ordering::AcqRel);
        let (cancel, shutdown_link) = self.shutdown.linked_child();
        Ok(HandshakeSlot {
            _permit: permit,
            kind,
            enclosing_deadline: effective_deadline,
            started_at: now,
            cancel,
            _shutdown_link: shutdown_link,
            clock: Arc::clone(&self.config.clock),
            metrics: Arc::clone(&self.metrics),
            settled: false,
        })
    }

    /// Runs a full post-quantum mutual TLS 1.3 serving handshake under the
    /// shared 64-slot admission budget, enforcing the enclosing deadline
    /// (including any prior carried opening), classifying signing as
    /// [`SignOrigin::Inbound`], releasing the handshake slot immediately upon
    /// establishment, and shedding excess arrivals transiently with zero trust
    /// loss.
    pub async fn accept_pq<IO>(
        &self,
        kind: ArrivalKind,
        acceptor: &TlsAcceptor,
        io: IO,
        enclosing_deadline: Option<Instant>,
        external_cancel: Option<&SignCancelToken>,
        carried_opening_duration: Option<Duration>,
    ) -> Result<EstablishedPqConnection<IO>, ServingHandshakeError>
    where
        IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        if let Some(opening) = carried_opening_duration {
            self.record_carried_opening(opening);
        }
        let slot = self
            .try_acquire_slot(kind, enclosing_deadline)
            .map_err(ServingHandshakeError::Shed)?;
        self.accept_pq_with_slot(slot, acceptor, io, external_cancel)
            .await
    }

    /// Runs a post-quantum mutual TLS 1.3 serving handshake using a
    /// pre-acquired [`HandshakeSlot`], enabling callers such as
    /// [`PqServingMultiplexer`] to shed excess arrivals synchronously before
    /// spawning any task.
    ///
    /// Enforces the enclosing deadline against the configured [`SigningClock`]
    /// (both [`shaman_identity::SystemSigningClock`] in production and
    /// deterministic [`shaman_identity::FakeSigningClock`] in CI).
    pub async fn accept_pq_with_slot<IO>(
        &self,
        slot: HandshakeSlot,
        acceptor: &TlsAcceptor,
        io: IO,
        external_cancel: Option<&SignCancelToken>,
    ) -> Result<EstablishedPqConnection<IO>, ServingHandshakeError>
    where
        IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let kind = slot.kind();
        let cancel_link = external_cancel.and_then(|ext| {
            let slot_cancel = slot.cancel_token();
            ext.register(move || slot_cancel.cancel())
        });
        let deadline = slot.enclosing_deadline();
        let sign_ctx = slot.sign_context();
        let (counting_io, counting_flag, client_bytes, server_bytes) = CountingStream::new(io);

        let handshake_fut = pq_tls_accept_with_context(acceptor, counting_io, sign_ctx);
        let clock_deadline = ClockDeadlineFuture {
            clock: Arc::clone(&self.config.clock),
            deadline,
            registration: None,
        };
        let result = tokio::select! {
            biased;
            () = clock_deadline => Err(()),
            io_res = handshake_fut => Ok(io_res),
        };
        drop(cancel_link);

        let stream = match result {
            Ok(Ok(stream)) => stream,
            Ok(Err(err)) if err.kind() == io::ErrorKind::TimedOut => {
                slot.finish_failed(HandshakeFailureKind::TimedOut);
                return Err(ServingHandshakeError::TimedOut);
            }
            Ok(Err(err)) if err.kind() == io::ErrorKind::Interrupted => {
                slot.finish_failed(HandshakeFailureKind::Cancelled);
                return Err(ServingHandshakeError::Cancelled);
            }
            Ok(Err(err)) => {
                let kind_fail = if is_tls_auth_error(&err) {
                    HandshakeFailureKind::AuthRefused
                } else {
                    HandshakeFailureKind::TransportFailed
                };
                slot.finish_failed(kind_fail);
                return Err(ServingHandshakeError::Io(err));
            }
            Err(()) => {
                slot.finish_failed(HandshakeFailureKind::TimedOut);
                return Err(ServingHandshakeError::TimedOut);
            }
        };

        let arrived_via_wsl = matches!(kind, ArrivalKind::Wsl);
        let authenticated = match AuthenticatedPeerConnection::from_server_connection(
            stream.get_ref().1,
            arrived_via_wsl,
        ) {
            Ok(auth) => auth,
            Err(err) => {
                slot.finish_failed(HandshakeFailureKind::AuthRefused);
                return Err(ServingHandshakeError::AuthInvariant(err));
            }
        };

        counting_flag.store(false, Ordering::Release);
        let server_flight_bytes = server_bytes.load(Ordering::Relaxed);
        let client_flight_bytes = client_bytes.load(Ordering::Relaxed);
        self.metrics
            .record_flight_bytes(server_flight_bytes, client_flight_bytes);

        // Immediately release the handshake slot on establishment; established
        // traffic holds zero handshake slots.
        let established = slot.into_established();
        Ok(EstablishedPqConnection {
            stream,
            authenticated,
            kind,
            server_flight_bytes,
            client_flight_bytes,
            _established: established,
        })
    }
}

/// Future that completes as soon as `clock.now() >= deadline`, driven by
/// [`SigningClock::register_deadline_waker`] so injected deterministic clocks
/// expire handshakes immediately without wall-clock sleeps.
struct ClockDeadlineFuture {
    clock: Arc<dyn SigningClock>,
    deadline: Instant,
    registration: Option<DeadlineRegistration>,
}

impl Future for ClockDeadlineFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if this.clock.now() >= this.deadline {
            this.registration = None;
            return Poll::Ready(());
        }
        this.clock
            .register_deadline_waker(&mut this.registration, this.deadline, cx.waker());
        if this.clock.now() >= this.deadline {
            this.registration = None;
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

fn is_tls_auth_error(err: &io::Error) -> bool {
    err.get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        .is_some_and(|tls_err| {
            matches!(
                tls_err,
                rustls::Error::InvalidCertificate(_)
                    | rustls::Error::NoCertificatesPresented
                    | rustls::Error::AlertReceived(_)
                    | rustls::Error::DecryptError
            )
        })
}

/// An incoming serving connection ready for bounded handshake admission.
pub struct ServingArrival {
    pub stream: Box<dyn ByteStream>,
    pub kind: ArrivalKind,
    /// Optional enclosing deadline already started during carried opening.
    pub enclosing_deadline: Option<Instant>,
    /// Optional elapsed time already spent in carried opening.
    pub carried_opening_duration: Option<Duration>,
    /// Optional per-listener cancellation token (e.g. listener stopped).
    pub cancel: Option<SignCancelToken>,
}

/// Bounded submission handle for carried (relay) or future QUIC arrivals
/// sharing a [`ServingHandshakeAdmission`].
///
/// Excess arrivals beyond [`ServingAdmissionConfig::carried_queue_capacity`]
/// are dropped immediately (`Err(AdmissionShed::QueueFull)`) without blocking
/// the relay reader or losing trust.
#[derive(Clone)]
pub struct BoundedArrivalInbox {
    kind: ArrivalKind,
    tx: mpsc::Sender<ServingArrival>,
    admission: ServingHandshakeAdmission,
}

impl BoundedArrivalInbox {
    /// Submits a stream non-blockingly into the bounded arrival buffer.
    pub fn try_submit(
        &self,
        stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
        enclosing_deadline: Option<Instant>,
        carried_opening_duration: Option<Duration>,
    ) -> Result<(), AdmissionShed> {
        let arrival = ServingArrival {
            stream: Box::new(stream),
            kind: self.kind,
            enclosing_deadline,
            carried_opening_duration,
            cancel: None,
        };
        match self.tx.try_send(arrival) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.admission.record_queue_shed(self.kind);
                Err(AdmissionShed::QueueFull)
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(AdmissionShed::ShuttingDown),
        }
    }

    /// Returns the shared admission controller backing this inbox.
    pub fn admission(&self) -> &ServingHandshakeAdmission {
        &self.admission
    }
}

/// Handle allowing a parent owner (such as `PqDirectServer`) to stop a
/// [`PqServingMultiplexer`]'s dispatcher and all attached TCP/WSL listeners
/// synchronously even when the multiplexer has been moved into an async task.
#[derive(Clone)]
pub struct MultiplexerShutdownHandle {
    admission: ServingHandshakeAdmission,
    tasks: Arc<std::sync::Mutex<Vec<AbortHandle>>>,
}

impl MultiplexerShutdownHandle {
    /// Cancels all in-flight handshakes and aborts the dispatcher and all
    /// attached listener tasks immediately.
    pub fn shutdown(&self) {
        self.admission.shutdown();
        let handles = std::mem::take(
            &mut *self
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for handle in handles {
            handle.abort();
        }
    }
}

/// Multi-way serving acceptor that multiplexes Direct TCP, WSL, Carried
/// (Relay), and future QUIC arrivals over ONE shared 64-slot
/// [`ServingHandshakeAdmission`] budget with bounded arrival queues.
///
/// Acquires the admission slot synchronously BEFORE spawning any handshake
/// task so excess arrivals under flood are shed immediately without spawning
/// unbounded tasks. Dropping the multiplexer aborts its dispatcher and all
/// attached listeners cleanly.
pub struct PqServingMultiplexer {
    admission: ServingHandshakeAdmission,
    dialled_tx: mpsc::Sender<ServingArrival>,
    carried_tx: mpsc::Sender<ServingArrival>,
    quic_tx: mpsc::Sender<ServingArrival>,
    established_rx: mpsc::Receiver<EstablishedPqConnection<Box<dyn ByteStream>>>,
    dispatcher: JoinHandle<()>,
    listener_tasks: Vec<JoinHandle<()>>,
    shared_aborts: Arc<std::sync::Mutex<Vec<AbortHandle>>>,
}

impl PqServingMultiplexer {
    /// Starts a multiplexer backed by `admission` and `acceptor` (and an
    /// optional separate `carried_acceptor` enforcing multiplexed `h2` ALPN).
    pub fn start(
        admission: ServingHandshakeAdmission,
        direct_acceptor: TlsAcceptor,
        carried_acceptor: TlsAcceptor,
        established_buffer: usize,
    ) -> Self {
        let dialled_cap = admission.config().dialled_queue_capacity;
        let carried_cap = admission.config().carried_queue_capacity;
        let (dialled_tx, mut dialled_rx) = mpsc::channel::<ServingArrival>(dialled_cap);
        let (carried_tx, mut carried_rx) = mpsc::channel::<ServingArrival>(carried_cap);
        let (quic_tx, mut quic_rx) = mpsc::channel::<ServingArrival>(carried_cap);
        let (established_tx, established_rx) = mpsc::channel::<
            EstablishedPqConnection<Box<dyn ByteStream>>,
        >(established_buffer.max(1));

        let adm = admission.clone();
        let dispatcher = tokio::spawn(async move {
            let dispatch_arrival = |arrival: ServingArrival| {
                if let Some(opening) = arrival.carried_opening_duration {
                    adm.record_carried_opening(opening);
                }
                // Acquire the shared 64-slot admission permit SYNCHRONOUSLY
                // before spawning any task so excess arrivals under flood are
                // shed immediately without unbounded task spawning.
                let Ok(slot) = adm.try_acquire_slot(arrival.kind, arrival.enclosing_deadline)
                else {
                    drop(arrival.stream);
                    return;
                };
                let adm = adm.clone();
                let acceptor = match arrival.kind {
                    ArrivalKind::Relay => carried_acceptor.clone(),
                    ArrivalKind::Direct | ArrivalKind::Wsl | ArrivalKind::Quic => {
                        direct_acceptor.clone()
                    }
                };
                let tx = established_tx.clone();
                tokio::spawn(async move {
                    let established = adm
                        .accept_pq_with_slot(
                            slot,
                            &acceptor,
                            arrival.stream,
                            arrival.cancel.as_ref(),
                        )
                        .await;
                    if let Ok(conn) = established {
                        let _ = tx.send(conn).await;
                    }
                });
            };
            loop {
                tokio::select! {
                    Some(arrival) = dialled_rx.recv() => dispatch_arrival(arrival),
                    Some(arrival) = carried_rx.recv() => dispatch_arrival(arrival),
                    Some(arrival) = quic_rx.recv() => dispatch_arrival(arrival),
                    else => break,
                }
            }
        });
        let shared_aborts = Arc::new(std::sync::Mutex::new(vec![dispatcher.abort_handle()]));

        Self {
            admission,
            dialled_tx,
            carried_tx,
            quic_tx,
            established_rx,
            dispatcher,
            listener_tasks: Vec::new(),
            shared_aborts,
        }
    }

    /// Returns a handle that shuts down the multiplexer's admission controller,
    /// dispatcher, and all attached listener tasks synchronously.
    pub fn shutdown_handle(&self) -> MultiplexerShutdownHandle {
        MultiplexerShutdownHandle {
            admission: self.admission.clone(),
            tasks: Arc::clone(&self.shared_aborts),
        }
    }

    /// Attaches a Direct TCP listener to the shared dialled arrival buffer.
    pub fn attach_tcp_listener(&mut self, listener: TcpListener, cancel: Option<SignCancelToken>) {
        let tx = self.dialled_tx.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _peer)) = listener.accept().await else {
                    break;
                };
                let arrival = ServingArrival {
                    stream: Box::new(stream),
                    kind: ArrivalKind::Direct,
                    enclosing_deadline: None,
                    carried_opening_duration: None,
                    cancel: cancel.clone(),
                };
                if tx.send(arrival).await.is_err() {
                    break;
                }
            }
        });
        self.shared_aborts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(task.abort_handle());
        self.listener_tasks.push(task);
    }

    /// Attaches a WSL (`WslListener`) to the shared dialled arrival buffer.
    pub fn attach_wsl_listener(
        &mut self,
        listener: Box<dyn WslListener>,
        cancel: Option<SignCancelToken>,
    ) {
        let tx = self.dialled_tx.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok(stream) = listener.accept().await else {
                    break;
                };
                let arrival = ServingArrival {
                    stream,
                    kind: ArrivalKind::Wsl,
                    enclosing_deadline: None,
                    carried_opening_duration: None,
                    cancel: cancel.clone(),
                };
                if tx.send(arrival).await.is_err() {
                    break;
                }
            }
        });
        self.shared_aborts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(task.abort_handle());
        self.listener_tasks.push(task);
    }

    /// Returns a bounded inbox for carried (relay) openings sharing this
    /// multiplexer's 64-slot handshake budget.
    pub fn carried_inbox(&self) -> BoundedArrivalInbox {
        BoundedArrivalInbox {
            kind: ArrivalKind::Relay,
            tx: self.carried_tx.clone(),
            admission: self.admission.clone(),
        }
    }

    /// Returns a bounded inbox for future QUIC and concurrent race arrivals
    /// (#1070) sharing this multiplexer's 64-slot handshake budget.
    pub fn quic_inbox(&self) -> BoundedArrivalInbox {
        BoundedArrivalInbox {
            kind: ArrivalKind::Quic,
            tx: self.quic_tx.clone(),
            admission: self.admission.clone(),
        }
    }

    /// Returns the shared admission controller.
    pub fn admission(&self) -> &ServingHandshakeAdmission {
        &self.admission
    }

    /// Receives the next established PQ connection (whose handshake slot has
    /// already been released).
    pub async fn next_established(
        &mut self,
    ) -> Option<EstablishedPqConnection<Box<dyn ByteStream>>> {
        self.established_rx.recv().await
    }

    /// Shuts down listeners and cancels all in-flight handshakes.
    pub fn shutdown(self) {
        drop(self);
    }
}

impl Drop for PqServingMultiplexer {
    fn drop(&mut self) {
        self.admission.shutdown();
        for task in &self.listener_tasks {
            task.abort();
        }
        self.dispatcher.abort();
        let handles = std::mem::take(
            &mut *self
                .shared_aborts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for handle in handles {
            handle.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use shaman_identity::FakeSigningClock;

    use super::*;

    #[test]
    fn default_serving_admission_constants_match_spec_1130() {
        let cfg = ServingAdmissionConfig::default();
        assert_eq!(cfg.max_handshakes, 64);
        assert_eq!(cfg.handshake_timeout, Duration::from_secs(10));
        assert_eq!(cfg.dialled_queue_capacity, 1);
        assert_eq!(cfg.carried_queue_capacity, 16);
        assert_eq!(RELAY_TAKE_UPS_AT_ONCE, 16);
    }

    #[test]
    fn shared_64_slots_cover_direct_wsl_relay_and_quic_and_release_on_establishment() {
        let clock = FakeSigningClock::new();
        let admission = ServingHandshakeAdmission::new(
            ServingAdmissionConfig::default().with_clock(clock.clone()),
        );
        let mut slots = Vec::new();
        let kinds = [
            ArrivalKind::Direct,
            ArrivalKind::Wsl,
            ArrivalKind::Relay,
            ArrivalKind::Quic,
        ];
        // Fill all 64 slots across all 4 arrival kinds (16 each).
        for i in 0..SERVING_HANDSHAKES_AT_ONCE {
            let slot = admission
                .try_acquire_slot(kinds[i % kinds.len()], None)
                .expect("slot available");
            assert_eq!(slot.sign_context().origin, SignOrigin::Inbound);
            assert_eq!(slot.remaining(), Duration::from_secs(10));
            slots.push(slot);
        }
        assert_eq!(admission.available_slots(), 0);
        // 65th arrival on every way is shed transiently without losing trust.
        for kind in kinds {
            assert_eq!(
                admission.try_acquire_slot(kind, None).err(),
                Some(AdmissionShed::CapacityFull)
            );
        }
        let snap = admission.metrics_snapshot();
        assert_eq!(snap.active_handshakes, 64);
        assert_eq!(snap.peak_active_handshakes, 64);
        assert_eq!(snap.total_shed(), 4);

        // Establishing 10 connections releases 10 handshake slots immediately while
        // keeping 10 active established connections tracked separately.
        let mut established = Vec::new();
        for slot in slots.drain(..10) {
            established.push(slot.into_established());
        }
        let snap = admission.metrics_snapshot();
        assert_eq!(snap.active_handshakes, 54);
        assert_eq!(snap.active_established, 10);
        assert_eq!(admission.available_slots(), 10);

        // Carrying an earlier deadline from carried opening is strictly respected.
        let earlier = clock.now() + Duration::from_secs(3);
        let carried_slot = admission
            .try_acquire_slot(ArrivalKind::Relay, Some(earlier))
            .expect("slot freed on establishment");
        assert_eq!(carried_slot.remaining(), Duration::from_secs(3));
        drop(carried_slot);

        // Already-expired carried opening deadline is rejected immediately.
        clock.advance(Duration::from_secs(4));
        assert_eq!(
            admission
                .try_acquire_slot(ArrivalKind::Relay, Some(earlier))
                .err(),
            Some(AdmissionShed::DeadlineExpired)
        );

        drop(slots);
        assert_eq!(admission.available_slots(), 64);
        assert_eq!(admission.metrics_snapshot().active_handshakes, 0);
        assert_eq!(admission.metrics_snapshot().active_established, 10);
        drop(established);
        assert_eq!(admission.metrics_snapshot().active_established, 0);
    }

    #[tokio::test]
    async fn multiplexer_sheds_synchronously_expires_on_fake_clock_and_cleans_up_on_drop() {
        use std::sync::Arc;

        use shaman_identity::{
            CanonicalIdentity, IdentitySigner, ScheduledSigner, SigningSchedulerConfig,
            SoftwareMlDsa87Signer,
        };

        use crate::{
            VmId, WslAccept,
            invite_v2::InviteToken,
            pq::{ClientEligibility, pq_server_config},
        };

        #[derive(Debug)]
        struct DenyAllEligibility;

        impl ClientEligibility for DenyAllEligibility {
            fn is_eligible(
                &self,
                _identity: &CanonicalIdentity,
                _enrollment_token: Option<&InviteToken>,
            ) -> bool {
                false
            }
        }

        struct ChannelWslListener {
            port: u32,
            rx: tokio::sync::Mutex<mpsc::Receiver<Box<dyn ByteStream>>>,
        }

        impl WslListener for ChannelWslListener {
            fn accept(&self) -> WslAccept<'_> {
                Box::pin(async move {
                    let mut rx = self.rx.lock().await;
                    rx.recv()
                        .await
                        .ok_or_else(|| io::Error::new(io::ErrorKind::ConnectionAborted, "closed"))
                })
            }

            fn port(&self) -> u32 {
                self.port
            }

            fn vm_id(&self) -> Option<VmId> {
                None
            }
        }

        let clock = FakeSigningClock::new();
        let raw_signer = SoftwareMlDsa87Signer::from_seed(&[0x77; 32]);
        let scheduler = Arc::new(ScheduledSigner::new_software(
            raw_signer,
            SigningSchedulerConfig::default().with_clock(clock.clone()),
        ));
        let scheduled = IdentitySigner::from_arc(scheduler);
        let elig: Arc<dyn ClientEligibility> = Arc::new(DenyAllEligibility);
        let direct_tls =
            pq_server_config(&scheduled, elig.clone(), vec![b"h2".to_vec()], false).unwrap();
        let carried_tls = pq_server_config(&scheduled, elig, vec![b"h2".to_vec()], true).unwrap();

        let admission = ServingHandshakeAdmission::new(
            ServingAdmissionConfig::default()
                .with_max_handshakes(2)
                .with_clock(clock.clone())
                .with_carried_queue_capacity(8),
        );
        let mut mux = PqServingMultiplexer::start(
            admission.clone(),
            TlsAcceptor::from(direct_tls.config),
            TlsAcceptor::from(carried_tls.config),
            8,
        );
        let (wsl_tx, wsl_rx) = mpsc::channel(4);
        mux.attach_wsl_listener(
            Box::new(ChannelWslListener {
                port: 0x5348_0099,
                rx: tokio::sync::Mutex::new(wsl_rx),
            }),
            None,
        );
        let carried_inbox = mux.carried_inbox();

        // Fill all 2 slots with silent streams; then send 4 more carried streams
        // which the dispatcher sheds synchronously via `try_acquire_slot` before
        // spawning any handshake task.
        let mut holders = Vec::new();
        for _ in 0..2 {
            let (c, s) = tokio::io::duplex(1024);
            carried_inbox.try_submit(s, None, None).unwrap();
            holders.push(c);
        }
        tokio::time::timeout(Duration::from_millis(500), async {
            while admission.metrics_snapshot().active_handshakes < 2 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("2 silent handshakes occupy both slots");

        for _ in 0..4 {
            let (_c, s) = tokio::io::duplex(1024);
            let _ = carried_inbox.try_submit(s, None, None);
        }
        tokio::time::timeout(Duration::from_millis(500), async {
            while admission.metrics_snapshot().relay.shed_capacity < 4 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("4 excess arrivals shed synchronously by dispatcher");
        assert_eq!(admission.metrics_snapshot().peak_active_handshakes, 2);

        // Advance the injected clock by the full 10s default timeout -> both
        // silent handshakes expire deterministically with zero wall-clock sleep!
        clock.advance(SERVING_HANDSHAKE_TIMEOUT);
        tokio::time::timeout(Duration::from_millis(500), async {
            while admission.available_slots() < 2 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("10s deadline expires immediately on FakeSigningClock::advance");
        assert_eq!(admission.metrics_snapshot().relay.timed_out, 2);
        drop(holders);

        // Dropping `mux` without calling `shutdown()` aborts dispatcher + WSL
        // listener tasks cleanly (so `wsl_tx` sees the listener closed).
        drop(mux);
        tokio::time::timeout(Duration::from_millis(500), async {
            while !wsl_tx.is_closed() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("Drop aborts attached listener tasks cleanly");
    }
}
