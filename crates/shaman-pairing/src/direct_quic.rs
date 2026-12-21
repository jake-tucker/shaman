//! Transport-agnostic direct HTTP/3 seam, failure classification, and
//! per-network / per-destination UDP suppression table (Spec #1168, ADR-0121,
//! #1189, #1190).
//!
//! Allows `crates/shaman-quic` and synthetic unit-test harnesses to attach
//! HTTP/3 carriers directly into [`crate::direct_resolver`] and
//! [`crate::Redeemer`].

use std::{
    collections::HashMap,
    fmt,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures_util::future::BoxFuture;
use http::{Request, Response};
use shaman_identity::Fingerprint;
use tokio::time::Instant;

use crate::{
    AttemptFailure, BoxError, IdentityMaterial, RequestBody, Wanted,
    pq::AuthenticatedServerConnection,
};

/// Default delay before launching direct TCP while an advertised direct QUIC
/// attempt is already in flight (Spec #1168, ADR-0121: `100 ms`, injectable).
pub const DEFAULT_QUIC_TCP_HEAD_START: Duration = Duration::from_millis(100);

/// Default per-network, per-destination UDP suppression window after two
/// consecutive UDP reachability failures with working TCP (Spec #1168: `5 min`,
/// injectable).
pub const DEFAULT_UDP_SUPPRESSION_WINDOW: Duration = Duration::from_secs(5 * 60);

/// Consecutive UDP reachability failures with working TCP required before
/// preferring TCP immediately for [`DEFAULT_UDP_SUPPRESSION_WINDOW`] (Spec #1168).
pub const DEFAULT_UDP_SUPPRESSION_THRESHOLD: u32 = 2;

/// Default upper bound on the single permitted late direct QUIC upgrade after
/// TCP answers first (Spec #1168, injectable).
pub const DEFAULT_LATE_UPGRADE_TIMEOUT: Duration = Duration::from_secs(3);

/// Default exponential backoff schedule for background direct QUIC upgrade
/// attempts while a standing direct TCP connection carries work (matches
/// traversal `punch_retry`: `10 s -> 30 s -> 60 s -> 300 s`, injectable).
pub const DEFAULT_QUIC_UPGRADE_BACKOFF: [Duration; 4] = [
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(300),
];

/// Hard in-memory entry cap for [`UdpSuppressionTable`] so transient
/// suppression state stays strictly bounded.
pub const MAX_UDP_SUPPRESSION_ENTRIES: usize = 256;

/// Type-erased HTTP response body yielded by a [`CustomCarrier`] (such as an
/// HTTP/3 pairing stream).
pub type BoxAnswerBody =
    Pin<Box<dyn http_body::Body<Data = Bytes, Error = BoxError> + Send + 'static>>;

/// Transport carrier protocol backing an established [`crate::Carrier`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CarrierKind {
    Http2Tcp,
    Http2Wsl,
    Http2Relay,
    Http3DirectQuic,
    Http3Relay,
}

impl CarrierKind {
    /// Projects this transport carrier into the shared sentence-case
    /// [`shaman_protocol::ServingPathKind`].
    pub const fn to_serving_path_kind(self) -> shaman_protocol::ServingPathKind {
        match self {
            Self::Http3Relay => shaman_protocol::ServingPathKind::RelayQuic,
            Self::Http3DirectQuic => shaman_protocol::ServingPathKind::DirectQuic,
            Self::Http2Tcp => shaman_protocol::ServingPathKind::DirectTcp,
            Self::Http2Wsl => shaman_protocol::ServingPathKind::DirectWsl,
            Self::Http2Relay => shaman_protocol::ServingPathKind::RelayHttp2WebSocket,
        }
    }
}

/// Failure sending a request over a [`CustomCarrier`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CustomUnanswered {
    /// Whether the request headers may have reached the Serving Server.
    pub delivered: bool,
    /// Whether the carrier was already closed before sending.
    pub stale: bool,
}

/// What to do with a relay leg while direct QUIC carries the work.
/// A promoted primary remains usable under every standby policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayStandby {
    Disabled,
    RetainExisting,
    Proactive,
}

/// Device facts for one authenticated connection. Only a packet
/// endpoint can act on these. A foreground listing never requests a backup.
#[derive(Clone)]
pub struct PacketDemand {
    pub relay: Option<String>,
    pub ways: Arc<dyn crate::RelayWays>,
    pub server: Fingerprint,
    /// App interest in improving a live connection, independent of standby.
    pub upgrades: bool,
    pub standby: RelayStandby,
    pub foreground: bool,
    pub network: u64,
    pub observations: crate::network_report::NetworkObservations,
    pub changes: Arc<tokio::sync::watch::Sender<u64>>,
}

impl PacketDemand {
    pub fn recorder(&self) -> crate::network_report::NetworkRecorder {
        self.observations.recorder(self.network)
    }
}

/// One validated, permitted, ready standby backup path reported atomically
/// alongside the primary path of a [`CustomCarrier`] (`#1279`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedBackupPath {
    pub route_id: u64,
    pub kind: CarrierKind,
    /// Known local relay leg carrier (`Some(true)` = UDP, `Some(false)` = WebSocket),
    /// or `None` for direct paths or when unknown. Never infers the remote leg.
    pub local_relay_udp: Option<bool>,
}

/// Atomic per-connection observation of a [`CustomCarrier`]'s current primary
/// path and validated ready standby backups (`#1279`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomCarrierPaths {
    /// Monotonically increasing observation sequence for this connection.
    /// Delayed updates with a lower sequence are rejected.
    pub observation_seq: u64,
    pub primary_route_id: Option<u64>,
    pub primary_kind: CarrierKind,
    pub primary_local_relay_udp: Option<bool>,
    pub validated_backups: Vec<ObservedBackupPath>,
    /// `true` when `validated_backups` reflects complete backup visibility for
    /// this connection (so an empty list warrants `"No backup"`).
    pub backup_evidence_complete: bool,
}

/// Passive per-path performance readings from a [`CustomCarrier`] (`#1252`,
/// `#1282`). Never initiates probes, wakeups, or connection demand.
#[derive(Clone, Copy, Debug, Default)]
pub struct CustomPathPerformance {
    /// Actual measured smoothed RTT and its monotonic timestamp, if any.
    pub smoothed_rtt: Option<(Duration, std::time::Instant)>,
    /// Rolling 30-second sending-path `(eligible_sent, attributed_lost)`
    /// counts excluding identifiable probes.
    pub loss_window: Option<(u64, u64)>,
    /// Raw cumulative local transport byte counters.
    pub traffic_counters: Option<shaman_protocol::TransportByteCounters>,
}

/// One known non-primary backup/standby path observed on a [`CustomCarrier`]
/// (`#1248`, `#1280`).
#[derive(Clone, Debug)]
pub struct CustomBackupObservation {
    /// Process-local route/path instance ID from the transport scheduler.
    pub route_id: u64,
    /// Transport kind of this backup path.
    pub kind: CarrierKind,
    /// Known local relay leg carrier (`Some(true)` = UDP, `Some(false)` = WebSocket).
    pub local_relay_udp: Option<bool>,
    /// Readiness state of this backup path.
    pub state: shaman_protocol::BackupPathState,
    /// Monotonic timestamp of this backup's own last successful validation or
    /// on-path response, independent of the primary path and never refreshed
    /// by sending a probe.
    pub last_validation_at: Option<std::time::Instant>,
    /// Actual measured smoothed RTT and its monotonic timestamp on this backup
    /// path, independent of the primary path (`#1252`, `#1282`).
    pub smoothed_rtt: Option<(Duration, std::time::Instant)>,
}

/// Transport-agnostic multiplexed HTTP carrier (e.g. HTTP/3 over `noq` + `h3`
/// in `crates/shaman-quic`) plugged into [`crate::Carrier`].
pub trait CustomCarrier: Send + Sync + 'static {
    /// Sends one HTTP request over this authenticated connection.
    fn send(
        &self,
        request: Request<RequestBody>,
    ) -> BoxFuture<'static, std::result::Result<Response<BoxAnswerBody>, CustomUnanswered>>;

    /// Whether the underlying connection has ended or been closed.
    fn is_closed(&self) -> bool;

    /// Cuts or gracefully closes the underlying connection immediately (used on
    /// route cuts, peer revocation, listener closure, and network changes).
    fn give_up(&self);

    /// A known local packet leg. Never infer the remote carrier.
    fn local_relay_udp(&self) -> Option<bool> {
        None
    }

    /// Separate opaque connection correlation identifier agreed by both
    /// endpoints over the authenticated TLS 1.3 session (`#1297`), preserved
    /// across path handoffs and replaced on reconnect.
    fn correlation_id(&self) -> Option<String> {
        None
    }

    /// Process-local identifier for the scheduler's current primary path
    /// instance, when the transport tracks distinct path instances.
    fn primary_path_instance_id(&self) -> Option<u64> {
        None
    }

    /// Atomic primary and validated standby backup path observation for this
    /// connection, when the transport tracks per-connection backups (`#1279`).
    fn observed_paths(&self) -> Option<CustomCarrierPaths> {
        None
    }
    /// Monotonic timestamp of the last actual transport response (ACK, HTTP
    /// response, or on-path response) on the primary path. Never refreshed by
    /// sending a probe (`#1280`).
    fn primary_last_response_at(&self) -> Option<std::time::Instant> {
        None
    }

    /// Known non-primary backup/standby paths belonging to this connection,
    /// each with its own independent validation/on-path response timestamp
    /// (`#1280`).
    fn backup_observations(&self) -> Vec<CustomBackupObservation> {
        Vec::new()
    }

    /// Registers a passive callback invoked whenever [`Self::observed_paths`]
    /// or closure state changes, even when no map or SSE viewer is open
    /// (`#1281`). Must never prolong the connection or trigger probes.
    fn set_observation_hook(&self, _hook: Arc<dyn Fn() + Send + Sync>) {}

    /// Passive performance metrics for the current primary path (`#1252`,
    /// `#1282`). Never initiates probes or wakeups.
    fn primary_performance(&self) -> Option<CustomPathPerformance> {
        None
    }

    /// Actual live remote `SocketAddr` of the current primary path's outer
    /// socket, or `None` when unknown, synthetic, or unavailable (`#1288`).
    /// Never returns a saved way, hostname, or wildcard binding.
    fn primary_remote_addr(&self) -> Option<std::net::SocketAddr> {
        None
    }

    /// Actual live local `IpAddr` of the current primary path's outer socket,
    /// or `None` when unknown, unspecified/wildcard, synthetic, or unavailable
    /// (`#1289`).
    fn primary_local_ip(&self) -> Option<std::net::IpAddr> {
        None
    }

    /// Resets displayable RTT sample state and rolling 30 s sending loss
    /// windows across all paths on wake or roam (`#1252`, `#1282`).
    fn reset_measurements(&self) {}

    /// Resets displayable RTT sample state and rolling 30 s sending loss
    /// window for the current primary path only (e.g. on a `UDP <-> WebSocket`
    /// relay carrier change without disturbing other paths; `#1252`, `#1282`).
    fn reset_primary_measurements(&self) {
        self.reset_measurements();
    }
    fn set_packet_demand(&self, _demand: PacketDemand) {}
    fn has_validated_backup(&self) -> bool {
        false
    }

    /// Did a still-permitted backup prove two-way progress during this
    /// health check, including if it has just taken over as primary?
    fn backup_answered_since(&self, _start: std::time::Instant) -> bool {
        false
    }

    /// Retire a withdrawn direct way. A validated survivor may keep this
    /// exact connection under the relay way that now carries it.
    fn retire_direct(&self) -> Option<String> {
        None
    }

    /// Identifies the transport carried by this connection.
    fn kind(&self) -> CarrierKind;
}

/// Only a packet-enabled dialer polls the join. A failed packet attempt
/// leaves the byte join free to make a separate authenticated connection.
pub struct PacketQuicDialRequest {
    pub join: crate::PacketJoin,
    pub server_pin: Fingerprint,
    pub identity: IdentityMaterial,
    pub enrollment_token: Option<crate::invite_v2::InviteToken>,
    pub timeout: Duration,
    pub wanted: Wanted,
}

/// Parameters for one direct QUIC / HTTP/3 dial attempt.
#[derive(Clone)]
pub struct DirectQuicDialRequest {
    /// Normalized direct UDP target socket address (`ip:udp_port`).
    pub address: SocketAddr,
    /// Full 32-byte canonical identity pin of the Serving Server.
    pub server_pin: Fingerprint,
    /// Local client identity material used for fresh PQ mTLS 1.3 client auth.
    pub identity: IdentityMaterial,
    /// Optional single-use enrolment token carried only in the client's
    /// unsigned leaf CN during enrolment Prepare/Commit (ADR-0115).
    pub enrollment_token: Option<crate::invite_v2::InviteToken>,
    /// Per-attempt handshake timeout.
    pub timeout: Duration,
    /// Optional OS interface confinement `(interface_index, interface_name)` for
    /// matched on-link LAN discovery candidates. Implementations MUST confine
    /// the UDP socket to this interface or fail closed with
    /// [`QuicDialFailureKind::Policy`].
    pub lan_interface: Option<(u32, String)>,
    /// Cooperative cancellation token dropped when the dial ends or loses a race.
    pub wanted: Wanted,
}

/// Established authenticated direct QUIC / HTTP/3 carrier returned by
/// [`DirectQuicDialer::dial`].
pub struct DirectQuicDialSuccess {
    pub carrier: Arc<dyn CustomCarrier>,
    pub server: AuthenticatedServerConnection,
}

/// Exact classification of why a direct QUIC dial attempt failed.
///
/// ONLY [`QuicDialFailureKind::UdpReachability`] may count toward per-network
/// and per-destination UDP suppression (and ONLY when TCP proves working for
/// that destination; Spec #1168, ADR-0121).
#[derive(Clone, Debug)]
pub enum QuicDialFailureKind {
    /// Genuine UDP reachability failure: no UDP reply before timeout ("UDP
    /// didn't answer"), ICMP unreachable, or blocked UDP socket I/O error.
    UdpReachability,
    /// Server identity or authentication failure (wrong pin, unsupported
    /// strategy, failed proof). NEVER counts as a UDP reachability failure.
    Authentication(AttemptFailure),
    /// Local policy restriction (HTTP proxy required, interface confinement
    /// unavailable/denied, ineligible address, Low Data Mode). NEVER counts as
    /// a UDP reachability failure.
    Policy,
    /// Server overload / admission shed / Retry exhaustion. NEVER counts as a
    /// UDP reachability failure.
    Overload,
    /// Slow local or peer signing / signing queue expiry. NEVER counts as a
    /// UDP reachability failure.
    SlowSigning,
    /// Cancelled by caller, dial winner (lost race), or network change. NEVER
    /// counts as a UDP reachability failure.
    Cancelled,
}

impl QuicDialFailureKind {
    /// Returns `true` ONLY for genuine UDP reachability failures.
    ///
    /// Authentication, policy, overload, slow signing, cancellation, and lost
    /// races ALWAYS return `false`.
    pub const fn counts_as_udp_reachability_failure(&self) -> bool {
        matches!(self, Self::UdpReachability)
    }

    /// Projects this failure into the attempt-scoped [`AttemptFailure`] model
    /// used when every way to a Remote fails.
    pub fn into_attempt_failure(self) -> AttemptFailure {
        match self {
            Self::Authentication(failure) => failure,
            Self::UdpReachability
            | Self::Policy
            | Self::Overload
            | Self::SlowSigning
            | Self::Cancelled => AttemptFailure::ConnectionFailed,
        }
    }
}

/// Error returned by [`DirectQuicDialer::dial`].
#[derive(Clone, Debug)]
pub struct QuicDialError {
    pub kind: QuicDialFailureKind,
    pub detail: String,
}

impl QuicDialError {
    pub fn udp_reachability(detail: impl Into<String>) -> Self {
        Self {
            kind: QuicDialFailureKind::UdpReachability,
            detail: detail.into(),
        }
    }

    pub fn authentication(kind: AttemptFailure, detail: impl Into<String>) -> Self {
        Self {
            kind: QuicDialFailureKind::Authentication(kind),
            detail: detail.into(),
        }
    }

    pub fn policy(detail: impl Into<String>) -> Self {
        Self {
            kind: QuicDialFailureKind::Policy,
            detail: detail.into(),
        }
    }

    pub fn overload(detail: impl Into<String>) -> Self {
        Self {
            kind: QuicDialFailureKind::Overload,
            detail: detail.into(),
        }
    }

    pub fn slow_signing(detail: impl Into<String>) -> Self {
        Self {
            kind: QuicDialFailureKind::SlowSigning,
            detail: detail.into(),
        }
    }

    pub fn cancelled(detail: impl Into<String>) -> Self {
        Self {
            kind: QuicDialFailureKind::Cancelled,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for QuicDialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "direct QUIC dial failed ({:?}): {}",
            self.kind, self.detail
        )
    }
}

impl std::error::Error for QuicDialError {}

/// Transport-agnostic seam for establishing one authenticated direct QUIC /
/// HTTP/3 connection (implemented by `crates/shaman-quic` for real QUIC and
/// synthetic harnesses in unit tests).
pub trait DirectQuicDialer: Send + Sync + 'static {
    fn dial_packet(
        &self,
        _request: PacketQuicDialRequest,
    ) -> BoxFuture<'static, Option<DirectQuicDialSuccess>> {
        Box::pin(async { None })
    }

    fn dial(
        &self,
        request: DirectQuicDialRequest,
    ) -> BoxFuture<'static, std::result::Result<DirectQuicDialSuccess, QuicDialError>>;
}

/// Key scoping in-memory UDP suppression strictly to one network generation
/// and one destination (`server_pin` + normalized UDP `SocketAddr`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct UdpSuppressionKey {
    pub network_generation: u64,
    pub server_pin: Fingerprint,
    pub udp_address: SocketAddr,
}

/// Scheduler decision for a direct candidate with an advertised UDP port.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UdpSuppressionDecision {
    /// Not suppressed: start QUIC immediately (`t = 0`), then TCP after
    /// `quic_tcp_head_start` (default `100 ms`) or immediately on QUIC failure.
    TryQuicFirst,
    /// Suppressed for the active 5-minute window, and the single allowed
    /// active-use QUIC retry for this interval is being used now: start TCP
    /// immediately (`t = 0`) and run one parallel QUIC retry without delaying TCP.
    PreferTcpWithOneActiveRetry,
    /// Suppressed for the active 5-minute window (active retry already spent or
    /// disallowed): start TCP immediately (`t = 0`) and skip QUIC.
    PreferTcpOnly,
}

#[derive(Clone, Copy, Debug)]
struct SuppressionEntry {
    consecutive_failures: u32,
    suppressed_until: Option<Instant>,
    active_retry_used: bool,
    last_updated: Instant,
}

/// Bounded in-memory per-network, per-destination UDP suppression table
/// (Spec #1168, ADR-0121, #1189).
///
/// Policy:
/// - Tracks consecutive genuine UDP reachability failures ONLY when TCP proves
///   working for that destination on the same network generation.
/// - After `threshold` (default 2) consecutive failures, prefers TCP
///   immediately for `window` (default 5 min, injectable).
/// - Permits at most ONE active-use QUIC retry per suppression interval without
///   delaying TCP.
/// - Clears immediately on QUIC success or network change.
/// - Never persisted to disk and strictly bounded to
///   [`MAX_UDP_SUPPRESSION_ENTRIES`].
pub struct UdpSuppressionTable {
    window: Duration,
    threshold: u32,
    entries: StdMutex<HashMap<UdpSuppressionKey, SuppressionEntry>>,
}

impl Default for UdpSuppressionTable {
    fn default() -> Self {
        Self::new(
            DEFAULT_UDP_SUPPRESSION_WINDOW,
            DEFAULT_UDP_SUPPRESSION_THRESHOLD,
        )
    }
}

impl fmt::Debug for UdpSuppressionTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let len = self.entries.lock().map(|guard| guard.len()).unwrap_or(0);
        f.debug_struct("UdpSuppressionTable")
            .field("window", &self.window)
            .field("threshold", &self.threshold)
            .field("entries", &len)
            .finish()
    }
}

impl UdpSuppressionTable {
    /// Creates an in-memory UDP suppression table with injectable `window`
    /// (default 5 min) and failure `threshold` (default 2).
    pub fn new(window: Duration, threshold: u32) -> Self {
        Self {
            window: window.max(Duration::from_millis(1)),
            threshold: threshold.max(1),
            entries: StdMutex::new(HashMap::new()),
        }
    }

    /// Configured suppression window duration.
    pub const fn window(&self) -> Duration {
        self.window
    }

    /// Configured consecutive-failure threshold.
    pub const fn threshold(&self) -> u32 {
        self.threshold
    }

    /// Read-only check whether `key` is currently within an active suppression
    /// window.
    pub fn is_suppressed(&self, key: UdpSuppressionKey) -> bool {
        let now = Instant::now();
        let guard = self
            .entries
            .lock()
            .expect("UDP suppression lock is not poisoned");
        guard
            .get(&key)
            .and_then(|entry| entry.suppressed_until)
            .is_some_and(|until| now < until)
    }

    /// Read-only consecutive failure count currently recorded for `key`
    /// (returns `0` if absent or expired).
    pub fn consecutive_failures(&self, key: UdpSuppressionKey) -> u32 {
        let now = Instant::now();
        let guard = self
            .entries
            .lock()
            .expect("UDP suppression lock is not poisoned");
        match guard.get(&key) {
            Some(entry) if entry.suppressed_until.is_some_and(|until| now >= until) => 0,
            Some(entry) => entry.consecutive_failures,
            None => 0,
        }
    }

    /// Decides how the scheduler should race QUIC and TCP for `key` on this
    /// dial, consuming the single active-use retry slot for the active
    /// suppression interval when returning
    /// [`UdpSuppressionDecision::PreferTcpWithOneActiveRetry`].
    pub fn take_dial_plan(
        &self,
        key: UdpSuppressionKey,
        allow_active_retry: bool,
    ) -> UdpSuppressionDecision {
        let now = Instant::now();
        let mut guard = self
            .entries
            .lock()
            .expect("UDP suppression lock is not poisoned");
        let Some(entry) = guard.get_mut(&key) else {
            return UdpSuppressionDecision::TryQuicFirst;
        };
        match entry.suppressed_until {
            Some(until) if now < until => {
                if allow_active_retry && !entry.active_retry_used {
                    entry.active_retry_used = true;
                    entry.last_updated = now;
                    UdpSuppressionDecision::PreferTcpWithOneActiveRetry
                } else {
                    UdpSuppressionDecision::PreferTcpOnly
                }
            }
            Some(_) => {
                // Suppression window elapsed: clear stale entry so normal
                // QUIC-first probing resumes.
                guard.remove(&key);
                UdpSuppressionDecision::TryQuicFirst
            }
            None => UdpSuppressionDecision::TryQuicFirst,
        }
    }

    /// Records one confirmed UDP reachability failure when TCP proved working
    /// for the same destination on the same network generation.
    ///
    /// Returns `true` when UDP suppression is now active for `key`.
    pub fn record_udp_reachability_failure_with_working_tcp(&self, key: UdpSuppressionKey) -> bool {
        let now = Instant::now();
        let mut guard = self
            .entries
            .lock()
            .expect("UDP suppression lock is not poisoned");
        // Prune expired entries opportunistically before inserting.
        guard.retain(|_, entry| !entry.suppressed_until.is_some_and(|until| now >= until));
        if !guard.contains_key(&key)
            && guard.len() >= MAX_UDP_SUPPRESSION_ENTRIES
            && let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, entry)| entry.last_updated)
                .map(|(k, _)| *k)
        {
            guard.remove(&oldest_key);
        }
        let entry = guard.entry(key).or_insert(SuppressionEntry {
            consecutive_failures: 0,
            suppressed_until: None,
            active_retry_used: false,
            last_updated: now,
        });
        entry.last_updated = now;
        if let Some(until) = entry.suppressed_until
            && now < until
        {
            // Already inside the active suppression window (e.g. active retry
            // failed): keep suppression active without granting another retry.
            return true;
        }
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        if entry.consecutive_failures >= self.threshold {
            entry.suppressed_until = Some(now + self.window);
            entry.active_retry_used = false;
            return true;
        }
        false
    }

    /// Clears suppression and failure count immediately upon a successful QUIC
    /// connection to `key`.
    pub fn record_quic_success(&self, key: UdpSuppressionKey) {
        self.entries
            .lock()
            .expect("UDP suppression lock is not poisoned")
            .remove(&key);
    }

    /// Resets suppression entries from prior network generations immediately on
    /// network change or wake.
    pub fn on_network_change(&self, new_network_generation: u64) {
        self.entries
            .lock()
            .expect("UDP suppression lock is not poisoned")
            .retain(|key, _| key.network_generation == new_network_generation);
    }

    /// Clears all suppression state for `server_pin` (e.g. peer removed or
    /// re-paired).
    pub fn clear_for_server(&self, server_pin: Fingerprint) {
        self.entries
            .lock()
            .expect("UDP suppression lock is not poisoned")
            .retain(|key, _| key.server_pin != server_pin);
    }

    /// Returns `true` when any destination for `server_pin` on
    /// `network_generation` is currently inside an active UDP suppression
    /// window at `now` (passive read for connection details; never mutates
    /// active retry budgets).
    pub fn is_any_suppressed_for(
        &self,
        network_generation: u64,
        server_pin: Fingerprint,
        now: Instant,
    ) -> bool {
        self.entries
            .lock()
            .expect("UDP suppression lock is not poisoned")
            .iter()
            .any(|(key, entry)| {
                key.network_generation == network_generation
                    && key.server_pin == server_pin
                    && entry.suppressed_until.is_some_and(|until| now < until)
            })
    }
}

/// Bundled direct QUIC / HTTP/3 configuration carried on [`crate::WayDialer`].
#[derive(Clone)]
pub struct DirectQuicConfig {
    /// Optional direct QUIC dialer (`None` in shipping builds until #1190),
    /// stored behind a shared slot so release-candidate / test harnesses can
    /// attach or detach a QUIC dialer cleanly without replacing active clients.
    dialer: Arc<StdMutex<Option<Arc<dyn DirectQuicDialer>>>>,
    /// Shared per-network and per-destination in-memory UDP suppression table.
    pub suppression: Arc<UdpSuppressionTable>,
    /// Live monotonic network generation fence shared with [`crate::Redeemer`].
    pub network_generation: Arc<AtomicU64>,
}

impl Default for DirectQuicConfig {
    fn default() -> Self {
        Self {
            dialer: Arc::new(StdMutex::new(None)),
            suppression: Arc::new(UdpSuppressionTable::default()),
            network_generation: Arc::new(AtomicU64::new(0)),
        }
    }
}

impl DirectQuicConfig {
    /// Constructs a [`DirectQuicConfig`] backed by shared `Redeemer` state.
    pub fn shared(
        dialer: Arc<StdMutex<Option<Arc<dyn DirectQuicDialer>>>>,
        suppression: Arc<UdpSuppressionTable>,
        network_generation: Arc<AtomicU64>,
    ) -> Self {
        Self {
            dialer,
            suppression,
            network_generation,
        }
    }

    /// Returns the currently attached direct QUIC dialer, if any.
    pub fn dialer(&self) -> Option<Arc<dyn DirectQuicDialer>> {
        self.dialer
            .lock()
            .expect("direct QUIC dialer lock is not poisoned")
            .clone()
    }

    /// Installs or clears the attached direct QUIC dialer.
    pub fn set_dialer(&self, dialer: Option<Arc<dyn DirectQuicDialer>>) {
        *self
            .dialer
            .lock()
            .expect("direct QUIC dialer lock is not poisoned") = dialer;
    }

    /// Current network generation fence value.
    pub fn current_network_generation(&self) -> u64 {
        self.network_generation.load(Ordering::Acquire)
    }

    /// Builds a [`DirectQuicConfig`] with an active [`DirectQuicDialer`] and
    /// default suppression table.
    pub fn with_dialer(dialer: Arc<dyn DirectQuicDialer>) -> Self {
        Self {
            dialer: Arc::new(StdMutex::new(Some(dialer))),
            ..Self::default()
        }
    }
}
