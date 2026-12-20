//! Bounded per-dial OS hostname resolver and staged direct/hostname/relay
//! dialler (ADR-0119, #506).
//!
//! Guarantees:
//! - Resolves hostnames afresh via the OS (`tokio::net::lookup_host`) on every
//!   dial; retains zero DNS answers across dials and never resolves at Invite
//!   issuance.
//! - Preserves absolute DNS lookup semantics (trailing `.`) when calling the
//!   OS resolver.
//! - Filters every returned address through [`DirectAddressPolicy`] (normalizing
//!   mapped IPv4, rejecting scopes, link-local `169.254/16` and `fe80::/10`,
//!   loopback under `STANDARD`, unspecified, multicast, broadcast, and port 0),
//!   deduplicates, and interleaves IPv4 and IPv6 up to
//!   [`MAX_RESOLVED_ADDRESSES_PER_NAME`] (16) eligible addresses per name.
//! - Bounds each lookup to injectable [`DEFAULT_DNS_LOOKUP_TIMEOUT`] (2 s),
//!   bounds in-flight OS `getaddrinfo` threads via
//!   [`MAX_CONCURRENT_OS_DNS_LOOKUPS`], and cancels promptly when [`Wanted`]
//!   ends or another candidate wins.
//! - Queues literal IPs independently of DNS lookups so direct IPs never wait
//!   behind slow or hanging hostname resolution.
//! - Bounds direct concurrency to [`MAX_CONCURRENT_DIRECT_ATTEMPTS`] (4) with
//!   injectable [`DEFAULT_ADDRESS_ATTEMPT_STAGGER`] (250 ms) and injectable
//!   per-attempt [`DEFAULT_DIRECT_ATTEMPT_TIMEOUT`] (3 s) separate from the
//!   overall dial deadline, keeps WSL preference, enforces [`DirectProxies`]
//!   for both hostname and resolved IP, keeps wrong-identity failures
//!   attempt-local, and starts the independent relay timer at dial start
//!   without waiting on DNS.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::{IpAddr, SocketAddr, SocketAddrV4, SocketAddrV6},
    num::NonZeroU16,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex, OnceLock},
    time::Duration,
};

use futures_util::future::BoxFuture;
use hyper_util::client::proxy::matcher::Intercept;
use tokio::{
    sync::{Semaphore, mpsc, oneshot, watch},
    task::{JoinHandle, JoinSet},
};

use crate::{
    DEFAULT_LATE_UPGRADE_TIMEOUT, DEFAULT_QUIC_TCP_HEAD_START, DEFAULT_QUIC_UPGRADE_BACKOFF,
    DirectAddressPolicy, DirectHostname, DirectHostnameEndpoint, DirectIpEndpoint, DirectProxies,
    DirectQuicDialRequest, DirectQuicDialSuccess, DiscoveryCandidateKey, IpProvenance,
    LanDiscoveryCandidate, QuicDialError, StagedDirectWay, StagedWay, StoredRemote,
    UdpSuppressionDecision, UdpSuppressionKey, Wanted, canonical_relay,
    client::{
        AttemptFailures, Carrier, ConnectFailure, PinnedTls, WayDialer, open_connection,
        open_direct_socket, open_direct_socket_on_interface, race, upgrade_stream_to_carrier,
    },
    deduplicate_for_dialling,
    protocol::Way,
};

/// Default per-hostname OS DNS lookup limit (Spec #1168, ADR-0119).
pub const DEFAULT_DNS_LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum eligible interleaved addresses retained per hostname for one dial
/// (Spec #1168, ADR-0119).
pub const MAX_RESOLVED_ADDRESSES_PER_NAME: usize = 16;

/// Maximum concurrent direct connection attempts per remote (Spec #1168).
pub const MAX_CONCURRENT_DIRECT_ATTEMPTS: usize = 4;

/// Default stagger between successive direct address attempts (Spec #1168).
pub const DEFAULT_ADDRESS_ATTEMPT_STAGGER: Duration = Duration::from_millis(250);

/// Default per-attempt direct connection timeout (covering TCP connect, pinned
/// PQ mTLS 1.3 handshake, and HTTP/2 startup for one address), kept strictly
/// shorter than the overall 10 s dial deadline so four stalled or blackholed
/// addresses free their slots and never starve remaining candidates.
pub const DEFAULT_DIRECT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(3);

/// Process-wide cap on concurrent in-flight OS `getaddrinfo` lookups inside
/// [`OsHostResolver`], bounding detached blocking threads if lookups hang
/// past caller timeout or cancellation.
pub const MAX_CONCURRENT_OS_DNS_LOOKUPS: usize = 32;

/// Injectable bounds for per-dial hostname resolution and direct racing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DirectDialLimits {
    /// Maximum time to wait for one hostname's OS DNS lookup (default `2 s`).
    pub lookup_timeout: Duration,
    /// Maximum eligible interleaved addresses kept per hostname (default `16`).
    pub max_addresses_per_name: usize,
    /// Maximum concurrent direct attempts per remote across QUIC and TCP
    /// (default `4`).
    pub max_concurrent_direct_attempts: usize,
    /// Delay before launching the next direct candidate while earlier attempts
    /// are still pending (default `250 ms`).
    pub address_attempt_stagger: Duration,
    /// Per-attempt timeout covering TCP/QUIC connect + TLS handshake + HTTP
    /// startup for one direct candidate (default `3 s`, separate from the
    /// overall 10 s dial budget).
    pub direct_attempt_timeout: Duration,
    /// Delay before launching direct TCP when an advertised direct QUIC attempt
    /// is running for the same target (default `100 ms`, injectable; skipped
    /// immediately if QUIC is absent, suppressed, blocked by proxy policy, or
    /// fails early).
    pub quic_tcp_head_start: Duration,
    /// Upper bound on the single permitted late direct QUIC upgrade after TCP
    /// answers first (default `3 s`, injectable).
    pub late_upgrade_timeout: Duration,
    /// Whether one bounded late direct QUIC upgrade is permitted when TCP wins
    /// first (`true` for ordinary dials; forced `false` for enrolment and
    /// Low Data Mode).
    pub allow_late_upgrade: bool,
    /// Whether the single active-use QUIC retry per 5-minute suppression
    /// interval is permitted on this dial (`true` by default; `false` under
    /// Low Data Mode).
    pub allow_suppressed_active_retry: bool,
    /// Exponential backoff schedule for background direct QUIC upgrade retries
    /// while a standing direct TCP connection carries work (default
    /// `10 s -> 30 s -> 60 s -> 300 s`, injectable).
    pub quic_upgrade_backoff: [Duration; 4],
}

impl Default for DirectDialLimits {
    fn default() -> Self {
        Self {
            lookup_timeout: DEFAULT_DNS_LOOKUP_TIMEOUT,
            max_addresses_per_name: MAX_RESOLVED_ADDRESSES_PER_NAME,
            max_concurrent_direct_attempts: MAX_CONCURRENT_DIRECT_ATTEMPTS,
            address_attempt_stagger: DEFAULT_ADDRESS_ATTEMPT_STAGGER,
            direct_attempt_timeout: DEFAULT_DIRECT_ATTEMPT_TIMEOUT,
            quic_tcp_head_start: DEFAULT_QUIC_TCP_HEAD_START,
            late_upgrade_timeout: DEFAULT_LATE_UPGRADE_TIMEOUT,
            allow_late_upgrade: true,
            allow_suppressed_active_retry: true,
            quic_upgrade_backoff: DEFAULT_QUIC_UPGRADE_BACKOFF,
        }
    }
}

/// Injectable OS hostname resolver seam used on each dial.
///
/// Production code uses [`OsHostResolver`], which calls
/// `tokio::net::lookup_host` without caching. Tests inject synthetic resolvers
/// to exercise changing answers, timeouts, failures, and cancellation without
/// touching real DNS.
pub trait HostResolver: Send + Sync + 'static {
    /// Resolves `ascii_host` (UTS #46 ASCII preserving any trailing `.` for
    /// absolute lookup semantics) and `port` via the OS resolver.
    fn lookup(
        &self,
        ascii_host: &str,
        port: u16,
    ) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>>;
}

fn shared_os_dns_permits() -> Arc<Semaphore> {
    static PERMITS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    Arc::clone(PERMITS.get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_OS_DNS_LOOKUPS))))
}

/// Production OS resolver backed by `tokio::net::lookup_host` (`getaddrinfo`).
///
/// Retains no DNS answers and bounds concurrent in-flight blocking `getaddrinfo`
/// calls with a semaphore (default [`MAX_CONCURRENT_OS_DNS_LOOKUPS`] = 32
/// shared process-wide) so timed-out or cancelled lookups cannot spawn
/// unbounded blocking threads.
#[derive(Clone, Debug)]
pub struct OsHostResolver {
    permits: Arc<Semaphore>,
}

impl Default for OsHostResolver {
    fn default() -> Self {
        Self {
            permits: shared_os_dns_permits(),
        }
    }
}

impl OsHostResolver {
    /// Creates an OS resolver bounded to at most `max_concurrent` simultaneous
    /// in-flight OS `getaddrinfo` calls (clamped to at least `1`).
    pub fn with_max_concurrent(max_concurrent: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(max_concurrent.max(1))),
        }
    }

    /// Currently available concurrency permits on this resolver.
    pub fn available_permits(&self) -> usize {
        self.permits.available_permits()
    }
}

impl HostResolver for OsHostResolver {
    fn lookup(
        &self,
        ascii_host: &str,
        port: u16,
    ) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
        let host = ascii_host.to_owned();
        let permits = Arc::clone(&self.permits);
        Box::pin(async move {
            let permit = permits.acquire_owned().await.map_err(|_| {
                std::io::Error::other("OS DNS resolver concurrency limiter was closed")
            })?;
            // Keep `permit` attached to the spawned lookup task so that even if
            // the caller cancels or times out and drops this future, the permit
            // is only released once the underlying OS `getaddrinfo` call exits.
            let task = tokio::spawn(async move {
                let _permit = permit;
                let addrs = tokio::net::lookup_host((host.as_str(), port)).await?;
                Ok::<_, std::io::Error>(addrs.collect())
            });
            task.await
                .map_err(|err| std::io::Error::other(format!("OS DNS lookup task failed: {err}")))?
        })
    }
}

/// Result of one bounded per-dial OS lookup for a single [`DirectHostname`].
#[derive(Debug)]
pub enum ResolveOutcome {
    /// One to `max_addresses_per_name` (default 16) eligible, deduplicated,
    /// family-interleaved socket addresses, valid for this dial only.
    Resolved(Vec<SocketAddr>),
    /// OS lookup succeeded but returned no eligible addresses (empty response
    /// or every returned address was filtered out as ineligible).
    Empty,
    /// OS lookup returned an I/O / DNS error.
    Failed(std::io::Error),
    /// Lookup exceeded [`DirectDialLimits::lookup_timeout`].
    TimedOut,
    /// Caller cancelled the dial before lookup completed.
    Cancelled,
}

/// Filters, normalizes, deduplicates, and interleaves IPv4 and IPv6 addresses
/// returned by the OS resolver for one hostname, bounding output to
/// `max_results`.
///
/// Interleaving happens BEFORE enforcing `max_results` so a long prefix of one
/// address family cannot starve the other family out of the bounded set.
pub fn filter_dedup_interleave_resolved(
    raw: &[SocketAddr],
    port: NonZeroU16,
    policy: DirectAddressPolicy,
    max_results: usize,
) -> Vec<SocketAddr> {
    if max_results == 0 || raw.is_empty() {
        return Vec::new();
    }

    let mut seen = HashSet::new();
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    let mut first_is_v6: Option<bool> = None;

    for &addr in raw {
        if let SocketAddr::V6(v6_addr) = addr
            && v6_addr.scope_id() != 0
        {
            continue;
        }
        let with_port = match addr.ip() {
            IpAddr::V4(ip) => SocketAddr::V4(SocketAddrV4::new(ip, port.get())),
            IpAddr::V6(ip) => SocketAddr::V6(SocketAddrV6::new(ip, port.get(), 0, 0)),
        };
        let Ok(normalized) = policy.normalize_socket_addr(with_port) else {
            continue;
        };
        if !seen.insert(normalized) {
            continue;
        }
        match normalized {
            SocketAddr::V4(_) => {
                if first_is_v6.is_none() {
                    first_is_v6 = Some(false);
                }
                if v4.len() < max_results {
                    v4.push(normalized);
                }
            }
            SocketAddr::V6(_) => {
                if first_is_v6.is_none() {
                    first_is_v6 = Some(true);
                }
                if v6.len() < max_results {
                    v6.push(normalized);
                }
            }
        }
        if v4.len() >= max_results && v6.len() >= max_results {
            break;
        }
    }

    let (first, second) = match first_is_v6 {
        Some(true) => (v6, v4),
        _ => (v4, v6),
    };

    let mut interleaved = Vec::with_capacity((first.len() + second.len()).min(max_results));
    let (mut first_iter, mut second_iter) = (first.into_iter(), second.into_iter());
    while interleaved.len() < max_results {
        let mut progressed = false;
        if let Some(addr) = first_iter.next() {
            interleaved.push(addr);
            progressed = true;
            if interleaved.len() >= max_results {
                break;
            }
        }
        if let Some(addr) = second_iter.next() {
            interleaved.push(addr);
            progressed = true;
        }
        if !progressed {
            break;
        }
    }
    interleaved
}

/// Resolves `hostname` via `resolver` for a single dial only, applying
/// `limits.lookup_timeout`, `wanted` cancellation, [`DirectAddressPolicy`],
/// deduplication, and IPv4/IPv6 interleaving up to
/// `limits.max_addresses_per_name`.
pub async fn resolve_hostname_for_dial(
    resolver: &dyn HostResolver,
    hostname: &DirectHostname,
    port: NonZeroU16,
    policy: DirectAddressPolicy,
    limits: DirectDialLimits,
    wanted: Wanted,
) -> ResolveOutcome {
    if !wanted.still() {
        return ResolveOutcome::Cancelled;
    }
    let mut interest = wanted.0;
    let lookup_fut = tokio::time::timeout(
        limits.lookup_timeout,
        resolver.lookup(hostname.lookup_name(), port.get()),
    );
    tokio::select! {
        biased;
        () = async { while interest.changed().await.is_ok() {} } => ResolveOutcome::Cancelled,
        result = lookup_fut => match result {
            Err(_) => ResolveOutcome::TimedOut,
            Ok(Err(error)) => ResolveOutcome::Failed(error),
            Ok(Ok(raw)) => {
                let eligible = filter_dedup_interleave_resolved(
                    &raw,
                    port,
                    policy,
                    limits.max_addresses_per_name,
                );
                if eligible.is_empty() {
                    ResolveOutcome::Empty
                } else {
                    ResolveOutcome::Resolved(eligible)
                }
            }
        }
    }
}

/// A winning staged dial: the winning [`StagedWay`], the ephemeral resolved
/// socket address (when direct), optional interface-confined LAN discovery key,
/// and the authenticated HTTP/2 [`Carrier`].
#[derive(Clone)]
pub struct StagedDialWinner {
    pub way: StagedWay,
    /// Ephemeral socket address that answered on this dial (`None` for WSL or
    /// Relay). Never persisted as a DNS cache.
    pub resolved_address: Option<SocketAddr>,
    /// Set when the winning connection was established from an ephemeral
    /// interface-confined [`LanDiscoveryCandidate`]. Callers MUST NOT persist
    /// this endpoint to `remotes.json` or `answered_direct`.
    pub lan_candidate: Option<DiscoveryCandidateKey>,
    pub carrier: Carrier,
}

/// Ordered candidate set fed into the shared candidate scheduler
/// ([`dial_staged_input`]).
///
/// Priority order (Spec #1168, ADR-0120):
/// 1. WSL ways (`wsl_ports`, when `dialer.wsl.can_dial()`).
/// 2. Recent successful saved direct ways (`recent_direct`) and fresh matched
///    interface-confined LAN candidates (`lan_candidates`), raced ahead of
///    unproven ways without waiting on DNS or discovery.
/// 3. Unproven saved direct ways (`unproven_direct`: IPs queued ahead of
///    hostname lookups, hostnames resolved afresh via the OS in parallel).
/// 4. Relays (`relays`), started independently after `dialer.direct_head_start`
///    (default `250 ms`) or immediately if all direct candidates fail.
#[derive(Clone, Debug, Default)]
pub struct StagedDialInput {
    pub wsl_ports: Vec<u32>,
    pub recent_direct: Vec<StagedDirectWay>,
    pub lan_candidates: Vec<LanDiscoveryCandidate>,
    pub unproven_direct: Vec<StagedDirectWay>,
    pub relays: Vec<String>,
    /// When `true` (enrolment only), allows dialling Relays that are not yet
    /// in `dialer.relays.chosen(..)` so the Relay layer can return an
    /// actionable `RelayLoginNeeded` refusal for an Invite's offered Relay.
    pub allow_unchosen_relays: bool,
}

impl StagedDialInput {
    /// Builds a prioritized dial plan from `ways` (preserving `ways` order)
    /// together with fresh matched `lan_candidates`.
    pub fn from_staged_ways_and_lan(
        ways: &[StagedWay],
        lan_candidates: Vec<LanDiscoveryCandidate>,
    ) -> Self {
        let plan = deduplicate_for_dialling(ways);
        let mut input = Self {
            lan_candidates,
            ..Self::default()
        };
        for way in plan {
            match way {
                StagedWay::Wsl { port } => input.wsl_ports.push(port),
                StagedWay::Direct(direct) => input.unproven_direct.push(direct),
                StagedWay::Relay(relay) => input.relays.push(relay),
            }
        }
        input
    }

    /// Builds a prioritized dial plan for `remote` together with fresh matched
    /// `lan_candidates` under `policy`.
    ///
    /// - When `remote.direct_ways_suspended()` (`StoredListenerState::Closed`),
    ///   ALL saved direct ways (automatic, manual, configured hostnames, and
    ///   invite-only hostnames) are omitted, leaving only `lan_candidates`
    ///   (plus WSL and Relays).
    /// - Otherwise, surviving recent direct successes (`answered_direct`) are
    ///   placed in `recent_direct` to race alongside `lan_candidates` ahead of
    ///   unproven saved ways.
    pub fn from_remote_and_lan(
        remote: &StoredRemote,
        lan_candidates: Vec<LanDiscoveryCandidate>,
        policy: DirectAddressPolicy,
    ) -> Self {
        let mut input = Self {
            lan_candidates,
            ..Self::default()
        };
        if !remote.direct_ways_suspended() {
            if remote.direct_ways.tracked {
                let recent_keys: HashSet<_> =
                    remote.direct_ways.answered_direct.iter().cloned().collect();
                for direct in remote.direct_ways.active_staged_direct_ways(policy) {
                    if recent_keys.contains(&direct.key()) {
                        input.recent_direct.push(direct);
                    } else {
                        input.unproven_direct.push(direct);
                    }
                }
            } else {
                let answered_addrs: HashSet<SocketAddr> = policy
                    .sanitize_ways(&remote.answered)
                    .into_iter()
                    .filter_map(|way| match way {
                        Way::Direct(addr) => Some(addr),
                        _ => None,
                    })
                    .collect();
                for way in remote.dialling_order(policy) {
                    match way {
                        Way::Direct(addr) => {
                            if let Ok(offer) = crate::DirectIpOffer::from_socket_addr(addr, policy)
                            {
                                let direct = StagedDirectWay::Ip(
                                    offer.into_endpoint(IpProvenance::Automatic),
                                );
                                if answered_addrs.contains(&addr) {
                                    input.recent_direct.push(direct);
                                } else {
                                    input.unproven_direct.push(direct);
                                }
                            }
                        }
                        Way::Hostname { host, port } => {
                            if let (Ok(parsed), Some(tcp)) =
                                (DirectHostname::parse_exact(&host), NonZeroU16::new(port))
                            {
                                let direct = StagedDirectWay::Hostname(DirectHostnameEndpoint {
                                    host: parsed,
                                    ports: crate::DirectPorts::tcp_only(tcp),
                                    provenance: crate::HostnameProvenance::InviteOnly,
                                    follows_listener: false,
                                });
                                input.unproven_direct.push(direct);
                            }
                        }
                        Way::Wsl { .. } | Way::Relay(_) | Way::Unknown => {}
                    }
                }
            }
        }
        for way in remote.dialling_order(policy) {
            match way {
                Way::Wsl { port } => input.wsl_ports.push(port),
                Way::Relay(relay) => input.relays.push(relay),
                Way::Direct(_) | Way::Hostname { .. } | Way::Unknown => {}
            }
        }
        input
    }

    /// Builds a LAN-only dial input for a bounded recovery check while a
    /// Remote's listener is suspended (`Closed`): zero saved direct ways, zero
    /// WSL, zero Relays.
    pub fn lan_only(lan_candidates: Vec<LanDiscoveryCandidate>) -> Self {
        Self {
            lan_candidates,
            ..Self::default()
        }
    }
}

/// Outcome when no staged way reached the pinned Serving Server.
#[derive(Clone, Debug)]
pub struct StagedDialFailed {
    /// Attempt-scoped failure facts across all direct, WSL, and Relay attempts.
    pub failures: AttemptFailures,
    /// Whether the dial was stopped because the caller dropped [`Wanted`].
    pub cancelled: bool,
    /// Whether the overall dial deadline (`dialer.handshake_timeout`) elapsed.
    pub timed_out: bool,
}

/// Dials a set of staged ways (WSL, direct IP, direct hostname, and Relay)
/// with fresh per-dial OS resolution, bounded concurrency and stagger,
/// attempt-scoped pinned PQ mTLS 1.3 verification, proxy policy enforcement,
/// and an independent relay head-start timer that does not wait on DNS.
///
/// DNS answers live strictly on the stack of this call and are never retained.
pub async fn dial_staged_ways(
    ways: &[StagedWay],
    tls: PinnedTls,
    dialer: WayDialer,
    resolver: Arc<dyn HostResolver>,
    limits: DirectDialLimits,
    wanted: Wanted,
) -> Result<StagedDialWinner, StagedDialFailed> {
    dial_staged_input(
        StagedDialInput::from_staged_ways_and_lan(ways, Vec::new()),
        tls,
        dialer,
        resolver,
        limits,
        wanted,
    )
    .await
}

/// Shared candidate scheduler dialling WSL, recent successful direct ways,
/// fresh interface-confined LAN discovery candidates, unproven direct ways
/// (literal IPs + fresh per-dial OS hostname resolution), and Relays within
/// the common direct concurrency cap (4), address stagger (250 ms), per-attempt
/// timeout (3 s), independent relay timer (250 ms), and total budget (10 s)
/// (Spec #1168, ADR-0119, ADR-0120, #1174).
pub async fn dial_staged_input(
    input: StagedDialInput,
    tls: PinnedTls,
    dialer: WayDialer,
    resolver: Arc<dyn HostResolver>,
    limits: DirectDialLimits,
    wanted: Wanted,
) -> Result<StagedDialWinner, StagedDialFailed> {
    dial_staged_input_with_permits(input, tls, dialer, resolver, limits, wanted, None).await
}

/// One surviving direct QUIC attempt detached after TCP wins first, bounded by
/// [`PendingLateUpgrade::timeout`] and cancelled immediately on drop.
pub struct PendingLateUpgrade {
    pub way: StagedDirectWay,
    pub resolved_address: SocketAddr,
    pub udp_address: SocketAddr,
    pub lan_candidate: Option<DiscoveryCandidateKey>,
    pub suppression_key: UdpSuppressionKey,
    /// `true` ONLY when the winning TCP connection proved working on the same
    /// destination IP as `udp_address`; cross-IP late QUIC upgrades MUST NOT
    /// record UDP suppression against an IP whose TCP leg was never proven.
    pub count_failure_against_working_tcp: bool,
    pub timeout: Duration,
    cancel_tx: Option<watch::Sender<()>>,
    result_rx: oneshot::Receiver<Result<DirectQuicDialSuccess, QuicDialError>>,
    task: JoinHandle<()>,
}

impl PendingLateUpgrade {
    /// Awaits the surviving direct QUIC attempt up to `self.timeout` or until
    /// `cancel` closes, returning `Ok(winner)` on QUIC establishment or
    /// `Err(QuicDialError)` on failure/timeout/cancellation.
    pub async fn finish(
        mut self,
        mut cancel: watch::Receiver<()>,
    ) -> Result<StagedDialWinner, QuicDialError> {
        let timeout = self.timeout;
        let result = tokio::select! {
            biased;
            () = async { while cancel.changed().await.is_ok() {} } => {
                Err(QuicDialError::cancelled("late direct QUIC upgrade cancelled"))
            }
            timed = tokio::time::timeout(timeout, &mut self.result_rx) => match timed {
                Ok(Ok(Ok(success))) => Ok(success),
                Ok(Ok(Err(err))) => Err(err),
                Ok(Err(_)) => Err(QuicDialError::cancelled("late direct QUIC upgrade task ended")),
                Err(_) => Err(QuicDialError::cancelled("late direct QUIC upgrade window elapsed")),
            }
        };
        if let Some(cancel_tx) = self.cancel_tx.take() {
            drop(cancel_tx);
        }
        self.task.abort();
        match result {
            Ok(success) => Ok(StagedDialWinner {
                way: StagedWay::Direct(self.way.clone()),
                resolved_address: Some(self.resolved_address),
                lan_candidate: self.lan_candidate,
                carrier: Carrier::from_custom(success.carrier, success.server),
            }),
            Err(err) => Err(err),
        }
    }
}

impl Drop for PendingLateUpgrade {
    fn drop(&mut self) {
        drop(self.cancel_tx.take());
        self.task.abort();
    }
}

/// Full outcome of one staged dial, including any confirmed UDP reachability
/// failures for the winning TCP destination (recorded once TCP proves healthy)
/// and at most one bounded late direct QUIC upgrade.
pub struct StagedDialResult {
    pub winner: StagedDialWinner,
    /// Destinations on the same IP as the winning TCP connection whose QUIC
    /// attempt failed with `QuicDialFailureKind::UdpReachability` earlier in
    /// this dial. Recorded in [`crate::UdpSuppressionTable`] ONLY once the TCP
    /// winner passes health verification (or immediately when no health check
    /// is required).
    pub failed_udp_keys_for_winner: Vec<UdpSuppressionKey>,
    /// At most one surviving direct QUIC attempt when TCP won first and
    /// `limits.allow_late_upgrade` is enabled.
    pub late_upgrade: Option<PendingLateUpgrade>,
}

/// Like [`dial_staged_input`], enforcing an optional shared per-remote
/// direct-attempt [`Semaphore`] so concurrent upgrades, probes, and dials for
/// the same Remote share one 4-attempt direct concurrency budget (Spec #1168,
/// #1174).
pub async fn dial_staged_input_with_permits(
    input: StagedDialInput,
    tls: PinnedTls,
    dialer: WayDialer,
    resolver: Arc<dyn HostResolver>,
    limits: DirectDialLimits,
    wanted: Wanted,
    shared_permits: Option<Arc<Semaphore>>,
) -> Result<StagedDialWinner, StagedDialFailed> {
    let mut no_upgrade_limits = limits;
    no_upgrade_limits.allow_late_upgrade = false;
    let result = dial_staged_input_with_upgrade(
        input,
        tls,
        dialer.clone(),
        resolver,
        no_upgrade_limits,
        wanted,
        shared_permits,
    )
    .await?;
    for key in result.failed_udp_keys_for_winner {
        dialer
            .direct_quic
            .suppression
            .record_udp_reachability_failure_with_working_tcp(key);
    }
    Ok(result.winner)
}

/// Like [`dial_staged_input_with_permits`], preserving up to one bounded
/// [`PendingLateUpgrade`] when direct TCP answers while a direct QUIC attempt
/// is still in flight, and deferring UDP-suppression recording until the caller
/// confirms TCP health (Spec #1168, ADR-0121, #1189).
pub async fn dial_staged_input_with_upgrade(
    input: StagedDialInput,
    tls: PinnedTls,
    dialer: WayDialer,
    resolver: Arc<dyn HostResolver>,
    limits: DirectDialLimits,
    wanted: Wanted,
    shared_permits: Option<Arc<Semaphore>>,
) -> Result<StagedDialResult, StagedDialFailed> {
    let (result, _) = dial_staged_input_inner(
        input,
        tls,
        dialer,
        resolver,
        limits,
        wanted,
        shared_permits,
        false,
    )
    .await;
    result
}

/// Dials only direct QUIC/HTTP/3 candidates (saved IPs, hostnames, and LAN)
/// without launching TCP, WSL, or relay attempts. Used for background upgrades
/// from a standing direct TCP connection.
pub(crate) async fn dial_direct_quic_only_with_permits(
    mut input: StagedDialInput,
    tls: PinnedTls,
    dialer: WayDialer,
    resolver: Arc<dyn HostResolver>,
    mut limits: DirectDialLimits,
    wanted: Wanted,
    shared_permits: Option<Arc<Semaphore>>,
) -> (
    Result<StagedDialWinner, StagedDialFailed>,
    Vec<UdpSuppressionKey>,
) {
    input.wsl_ports.clear();
    input.relays.clear();
    limits.allow_late_upgrade = false;
    let (result, failed_udp_keys) = dial_staged_input_inner(
        input,
        tls,
        dialer,
        resolver,
        limits,
        wanted,
        shared_permits,
        true,
    )
    .await;
    (result.map(|r| r.winner), failed_udp_keys)
}

#[allow(clippy::too_many_arguments)]
async fn dial_staged_input_inner(
    input: StagedDialInput,
    tls: PinnedTls,
    dialer: WayDialer,
    resolver: Arc<dyn HostResolver>,
    limits: DirectDialLimits,
    wanted: Wanted,
    shared_permits: Option<Arc<Semaphore>>,
    quic_only: bool,
) -> (
    Result<StagedDialResult, StagedDialFailed>,
    Vec<UdpSuppressionKey>,
) {
    Box::pin(async move {
        if !wanted.still() {
            return (
                Err(StagedDialFailed {
                    failures: AttemptFailures::default(),
                    cancelled: true,
                    timed_out: false,
                }),
                Vec::new(),
            );
        }

        let wsl_ports: Vec<u32> = if dialer.wsl.can_dial() {
            let mut seen = HashSet::new();
            input
                .wsl_ports
                .into_iter()
                .filter(|port| seen.insert(*port))
                .collect()
        } else {
            Vec::new()
        };

        let mut seen_saved_keys = HashSet::new();
        let mut recent_ips = Vec::new();
        let mut recent_hostnames = Vec::new();
        for way in input.recent_direct {
            if !seen_saved_keys.insert(way.key()) {
                continue;
            }
            match way {
                StagedDirectWay::Ip(ip) => {
                    if dialer
                        .direct_address_policy
                        .is_eligible_socket_addr(ip.tcp_socket_addr())
                    {
                        recent_ips.push(ip);
                    }
                }
                StagedDirectWay::Hostname(host) => recent_hostnames.push(host),
            }
        }

        let mut unproven_ips = Vec::new();
        let mut unproven_hostnames = Vec::new();
        for way in input.unproven_direct {
            if !seen_saved_keys.insert(way.key()) {
                continue;
            }
            match way {
                StagedDirectWay::Ip(ip) => {
                    if dialer
                        .direct_address_policy
                        .is_eligible_socket_addr(ip.tcp_socket_addr())
                    {
                        unproven_ips.push(ip);
                    }
                }
                StagedDirectWay::Hostname(host) => unproven_hostnames.push(host),
            }
        }

        // Filter LAN discovery candidates strictly: must have valid interface
        // confinement, eligible normalized address, and NO proxy interception.
        let mut seen_lan = HashSet::new();
        let mut lan_candidates = Vec::new();
        for candidate in input.lan_candidates {
            if candidate.interface_index == 0 || candidate.interface_name.is_empty() {
                continue;
            }
            let Ok(addr) = dialer
                .direct_address_policy
                .normalize_socket_addr(candidate.tcp_socket_addr())
            else {
                continue;
            };
            if dialer.proxies.for_address(addr).is_some() {
                continue;
            }
            if seen_lan.insert((candidate.interface_index, addr)) {
                lan_candidates.push(candidate);
            }
        }

        let mut seen_relays = HashSet::new();
        let mut relay_ways = Vec::new();
        for relay in input.relays {
            if canonical_relay(&relay)
                && (input.allow_unchosen_relays
                    || dialer
                        .relays
                        .get()
                        .is_some_and(|relays| relays.chosen(&relay)))
                && seen_relays.insert(relay.clone())
            {
                relay_ways.push(relay);
            }
        }

        let failures = Arc::new(StdMutex::new(AttemptFailures::default()));
        let failed_udp_keys = Arc::new(StdMutex::new(HashSet::new()));
        let (local_interest_tx, _) = watch::channel(());
        let local_interest = Arc::new(local_interest_tx);
        let ctx = DialContext {
            tls,
            dialer: dialer.clone(),
            failures: Arc::clone(&failures),
            failed_udp_keys: Arc::clone(&failed_udp_keys),
            dial_interest: Arc::clone(&local_interest),
            quic_only,
        };

        let direct_future = dial_direct_side(
            wsl_ports,
            recent_ips,
            lan_candidates,
            unproven_ips,
            recent_hostnames,
            unproven_hostnames,
            &ctx,
            resolver,
            limits,
            shared_permits,
        );
        let relay_future = dial_relay_side(relay_ways, &ctx);

        let mut caller_interest = wanted.0;
        let racing = race(direct_future, relay_future, dialer.direct_head_start);
        let result = tokio::select! {
            biased;
            () = async { while caller_interest.changed().await.is_ok() {} } => {
                Err(StagedDialFailed {
                    failures: failures.lock().expect("failures lock not poisoned").clone(),
                    cancelled: true,
                    timed_out: false,
                })
            }
            timed = tokio::time::timeout(dialer.handshake_timeout, racing) => match timed {
                Ok(Some(winner)) => Ok(winner),
                Ok(None) => Err(StagedDialFailed {
                    failures: failures.lock().expect("failures lock not poisoned").clone(),
                    cancelled: false,
                    timed_out: false,
                }),
                Err(_) => Err(StagedDialFailed {
                    failures: failures.lock().expect("failures lock not poisoned").clone(),
                    cancelled: false,
                    timed_out: true,
                }),
            }
        };

        // Dropping `local_interest` signals cancellation to any lingering spawned
        // lookup or socket attempt.
        drop(local_interest);
        let collected_udp_failures = failed_udp_keys
            .lock()
            .expect("failed udp keys lock not poisoned")
            .iter()
            .copied()
            .collect();
        (result, collected_udp_failures)
    })
    .await
}

struct DialContext {
    tls: PinnedTls,
    dialer: WayDialer,
    failures: Arc<StdMutex<AttemptFailures>>,
    failed_udp_keys: Arc<StdMutex<HashSet<UdpSuppressionKey>>>,
    dial_interest: Arc<watch::Sender<()>>,
    quic_only: bool,
}

#[derive(Clone)]
struct ReadyDirectTarget {
    way: StagedDirectWay,
    address: SocketAddr,
    /// Optional normalized UDP target address (`ip:udp_port`). Always `None`
    /// when an HTTP proxy intercepts this target (QUIC never bypasses proxy
    /// restrictions).
    udp_address: Option<SocketAddr>,
    proxy: Option<Intercept>,
    /// When `Some`, this target came from a matched LAN discovery candidate
    /// and MUST be dialled strictly confined to `(interface_index, name)` with
    /// NO HTTP proxy.
    lan_confinement: Option<(DiscoveryCandidateKey, String)>,
}

struct InFlightQuic {
    way: StagedDirectWay,
    tcp_address: SocketAddr,
    udp_address: SocketAddr,
    lan_candidate: Option<DiscoveryCandidateKey>,
    suppression_key: UdpSuppressionKey,
    cancel_tx: Option<watch::Sender<()>>,
    result_rx: Option<oneshot::Receiver<Result<DirectQuicDialSuccess, QuicDialError>>>,
    task: Option<JoinHandle<()>>,
}

impl InFlightQuic {
    fn into_pending_late_upgrade(
        mut self,
        timeout: Duration,
        count_failure_against_working_tcp: bool,
    ) -> PendingLateUpgrade {
        // Move ownership without triggering `Drop`'s cancel/abort.
        let way = self.way.clone();
        let resolved_address = self.tcp_address;
        let udp_address = self.udp_address;
        let lan_candidate = self.lan_candidate;
        let suppression_key = self.suppression_key;
        let cancel_tx = self.cancel_tx.take();
        let result_rx = self
            .result_rx
            .take()
            .expect("in-flight QUIC holds result receiver");
        let task = self.task.take().expect("in-flight QUIC holds task handle");
        PendingLateUpgrade {
            way,
            resolved_address,
            udp_address,
            lan_candidate,
            suppression_key,
            count_failure_against_working_tcp,
            timeout,
            cancel_tx,
            result_rx,
            task,
        }
    }
}

impl Drop for InFlightQuic {
    fn drop(&mut self) {
        drop(self.cancel_tx.take());
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[derive(Clone, Eq, Hash, PartialEq)]
enum SeenDirectTarget {
    Saved {
        proxy: Option<String>,
        address: SocketAddr,
    },
    Lan {
        interface_index: u32,
        address: SocketAddr,
    },
}

#[allow(clippy::too_many_arguments)]
async fn dial_direct_side(
    wsl_ports: Vec<u32>,
    recent_ips: Vec<DirectIpEndpoint>,
    lan_candidates: Vec<LanDiscoveryCandidate>,
    unproven_ips: Vec<DirectIpEndpoint>,
    recent_hostnames: Vec<DirectHostnameEndpoint>,
    unproven_hostnames: Vec<DirectHostnameEndpoint>,
    ctx: &DialContext,
    resolver: Arc<dyn HostResolver>,
    limits: DirectDialLimits,
    shared_permits: Option<Arc<Semaphore>>,
) -> Option<StagedDialResult> {
    // Keep WSL preference ahead of network direct ways (Spec #1168).
    for port in wsl_ports {
        let interest = ctx.dial_interest.subscribe();
        let way = Way::Wsl { port };
        match open_connection(&way, &ctx.dialer, Wanted(interest.clone()))
            .await
            .map_err(ConnectFailure::from_open_error)
        {
            Ok(stream) => {
                match upgrade_stream_to_carrier(
                    stream,
                    &ctx.tls,
                    &ctx.dialer,
                    interest,
                    crate::CarrierKind::Http2Wsl,
                )
                .await
                {
                    Ok(carrier) => {
                        return Some(StagedDialResult {
                            winner: StagedDialWinner {
                                way: StagedWay::Wsl { port },
                                resolved_address: None,
                                lan_candidate: None,
                                carrier,
                            },
                            failed_udp_keys_for_winner: Vec::new(),
                            late_upgrade: None,
                        });
                    }
                    Err(failure) => {
                        ctx.failures
                            .lock()
                            .expect("failures lock not poisoned")
                            .record_failure(true, &failure.kind);
                    }
                }
            }
            Err(failure) => {
                ctx.failures
                    .lock()
                    .expect("failures lock not poisoned")
                    .record_failure(true, &failure.kind);
            }
        }
    }

    if recent_ips.is_empty()
        && lan_candidates.is_empty()
        && unproven_ips.is_empty()
        && recent_hostnames.is_empty()
        && unproven_hostnames.is_empty()
    {
        return None;
    }

    let max_conc = limits.max_concurrent_direct_attempts.max(1);
    let permits = shared_permits.unwrap_or_else(|| Arc::new(Semaphore::new(max_conc)));
    let mut ready_targets: VecDeque<ReadyDirectTarget> = VecDeque::new();
    let mut seen_targets: HashSet<SeenDirectTarget> = HashSet::new();
    // Recent hostnames resolve before unproven hostnames; boolean tracks
    // whether resolved addresses should jump ahead of unproven queued IPs.
    let mut pending_hostnames: VecDeque<(DirectHostnameEndpoint, bool)> = recent_hostnames
        .into_iter()
        .map(|h| (h, true))
        .chain(unproven_hostnames.into_iter().map(|h| (h, false)))
        .collect();
    let mut lookups: JoinSet<(DirectHostnameEndpoint, bool, ResolveOutcome)> = JoinSet::new();

    type TcpAttemptJoin = (
        StagedDirectWay,
        SocketAddr,
        Option<DiscoveryCandidateKey>,
        Result<Carrier, ConnectFailure>,
    );
    let mut tcp_attempts: JoinSet<TcpAttemptJoin> = JoinSet::new();
    let mut in_flight_quics: HashMap<u64, InFlightQuic> = HashMap::new();
    let (quic_done_tx, mut quic_done_rx) = mpsc::unbounded_channel::<u64>();
    let mut next_target_id: u64 = 1;

    // TCP fallbacks waiting for `quic_tcp_head_start` (default 100 ms) while
    // their paired QUIC attempt runs, or promoted immediately on early QUIC failure.
    let mut scheduled_tcp_fallbacks: Vec<(tokio::time::Instant, u64, ReadyDirectTarget)> =
        Vec::new();
    let mut ready_tcp_fallbacks: VecDeque<ReadyDirectTarget> = VecDeque::new();
    // Parallel active-use QUIC retries queued during an active suppression
    // window without ever delaying TCP.
    let mut pending_active_quic_retries: VecDeque<(
        ReadyDirectTarget,
        SocketAddr,
        UdpSuppressionKey,
    )> = VecDeque::new();
    let mut udp_reachability_failed_keys: HashSet<UdpSuppressionKey> = HashSet::new();
    let mut next_stagger: Option<Pin<Box<tokio::time::Sleep>>> = None;

    // Scoped child interest dropped immediately on return/cancellation so all
    // losing lookups and TCP socket attempts cancel at once.
    let (direct_cancel_tx, _) = watch::channel(());
    let mut parent_interest = ctx.dial_interest.subscribe();

    let enqueue_saved = |way: StagedDirectWay,
                         address: SocketAddr,
                         front: bool,
                         proxies: &DirectProxies,
                         seen: &mut HashSet<SeenDirectTarget>,
                         queue: &mut VecDeque<ReadyDirectTarget>| {
        let proxy = match &way {
            StagedDirectWay::Hostname(ep) => proxies.for_hostname_and_address(&ep.host, address),
            StagedDirectWay::Ip(_) => proxies.for_address(address),
        };
        let proxy_key = proxy.as_ref().map(|intercept| intercept.uri().to_string());
        // Proxy restriction: raw UDP/QUIC NEVER bypasses an HTTP proxy!
        let udp_address = if proxy.is_none() {
            way.ports()
                .udp
                .map(|udp_port| SocketAddr::new(address.ip(), udp_port.get()))
        } else {
            None
        };
        if seen.insert(SeenDirectTarget::Saved {
            proxy: proxy_key,
            address,
        }) {
            let target = ReadyDirectTarget {
                way,
                address,
                udp_address,
                proxy,
                lan_confinement: None,
            };
            if front {
                queue.push_front(target);
            } else {
                queue.push_back(target);
            }
        }
    };

    let enqueue_lan = |candidate: LanDiscoveryCandidate,
                       seen: &mut HashSet<SeenDirectTarget>,
                       queue: &mut VecDeque<ReadyDirectTarget>| {
        let key = candidate.key();
        let addr = key.tcp_socket_addr();
        let udp_address = candidate
            .ports
            .udp
            .map(|udp_port| SocketAddr::new(addr.ip(), udp_port.get()));
        if seen.insert(SeenDirectTarget::Lan {
            interface_index: candidate.interface_index,
            address: addr,
        }) {
            queue.push_back(ReadyDirectTarget {
                way: StagedDirectWay::Ip(DirectIpEndpoint {
                    ip: candidate.ip,
                    ports: candidate.ports,
                    provenance: IpProvenance::Automatic,
                }),
                address: addr,
                udp_address,
                proxy: None,
                lan_confinement: Some((key, candidate.interface_name)),
            });
        }
    };

    // Priority tier 1 (ahead of unproven ways and never waiting on DNS):
    // Interleave recent successful saved IPs and fresh matched LAN candidates
    // so both race immediately without starving each other!
    let mut recent_iter = recent_ips.into_iter();
    let mut lan_iter = lan_candidates.into_iter();
    loop {
        let mut progressed = false;
        if let Some(ip) = recent_iter.next() {
            let addr = ip.tcp_socket_addr();
            enqueue_saved(
                StagedDirectWay::Ip(ip),
                addr,
                false,
                &ctx.dialer.proxies,
                &mut seen_targets,
                &mut ready_targets,
            );
            progressed = true;
        }
        if let Some(candidate) = lan_iter.next() {
            enqueue_lan(candidate, &mut seen_targets, &mut ready_targets);
            progressed = true;
        }
        if !progressed {
            break;
        }
    }

    // Priority tier 2: unproven saved literal IPs (queued behind recent
    // successes & fresh LAN matches, still never waiting on DNS).
    for ip in unproven_ips {
        let addr = ip.tcp_socket_addr();
        enqueue_saved(
            StagedDirectWay::Ip(ip),
            addr,
            false,
            &ctx.dialer.proxies,
            &mut seen_targets,
            &mut ready_targets,
        );
    }

    let spawn_tcp = |tcp_attempts: &mut JoinSet<TcpAttemptJoin>,
                     target: ReadyDirectTarget,
                     permit: tokio::sync::OwnedSemaphorePermit,
                     ctx: &DialContext,
                     direct_cancel_tx: &watch::Sender<()>,
                     attempt_timeout: Duration| {
        let tls = ctx.tls.clone();
        let dialer = ctx.dialer.clone();
        let interest = direct_cancel_tx.subscribe();
        let lan_key = target.lan_confinement.as_ref().map(|(key, _)| *key);
        tcp_attempts.spawn(async move {
            let _permit = permit;
            let result =
                dial_one_direct_target(&target, &tls, &dialer, attempt_timeout, interest).await;
            (target.way, target.address, lan_key, result)
        });
    };

    let spawn_quic = |in_flight_quics: &mut HashMap<u64, InFlightQuic>,
                      target_id: u64,
                      target: &ReadyDirectTarget,
                      udp_address: SocketAddr,
                      suppression_key: UdpSuppressionKey,
                      permit: tokio::sync::OwnedSemaphorePermit,
                      quic_dialer: Arc<dyn crate::DirectQuicDialer>,
                      ctx: &DialContext,
                      attempt_timeout: Duration,
                      quic_done_tx: &mpsc::UnboundedSender<u64>| {
        let per_attempt_timeout = ctx.dialer.handshake_timeout.min(attempt_timeout);
        let (cancel_tx, cancel_rx) = watch::channel(());
        let (result_tx, result_rx) = oneshot::channel();
        let lan_interface = target
            .lan_confinement
            .as_ref()
            .map(|(key, name)| (key.interface_index, name.clone()));
        let lan_candidate = target.lan_confinement.as_ref().map(|(key, _)| *key);
        let request = DirectQuicDialRequest {
            address: udp_address,
            server_pin: ctx.dialer.server,
            identity: ctx.tls.identity().clone(),
            enrollment_token: ctx.tls.enrollment_token().cloned(),
            timeout: per_attempt_timeout,
            lan_interface,
            wanted: Wanted(cancel_rx),
        };
        let done_tx = quic_done_tx.clone();
        let task = tokio::spawn(async move {
            let _permit = permit;
            let outcome = match tokio::time::timeout(
                per_attempt_timeout.saturating_add(Duration::from_millis(5)),
                quic_dialer.dial(request),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Err(QuicDialError::udp_reachability("UDP didn't answer")),
            };
            let _ = result_tx.send(outcome);
            let _ = done_tx.send(target_id);
        });
        in_flight_quics.insert(
            target_id,
            InFlightQuic {
                way: target.way.clone(),
                tcp_address: target.address,
                udp_address,
                lan_candidate,
                suppression_key,
                cancel_tx: Some(cancel_tx),
                result_rx: Some(result_rx),
                task: Some(task),
            },
        );
    };

    let try_launch_active_quic_retry = |pending_active_quic_retries: &mut VecDeque<(
        ReadyDirectTarget,
        SocketAddr,
        UdpSuppressionKey,
    )>,
                                        in_flight_quics: &mut HashMap<u64, InFlightQuic>,
                                        next_target_id: &mut u64,
                                        permit: tokio::sync::OwnedSemaphorePermit,
                                        ctx: &DialContext,
                                        attempt_timeout: Duration,
                                        quic_done_tx: &mpsc::UnboundedSender<u64>|
     -> bool {
        let Some(quic_dialer) = ctx.dialer.direct_quic.dialer() else {
            pending_active_quic_retries.clear();
            drop(permit);
            return false;
        };
        let Some((target, udp_address, suppression_key)) = pending_active_quic_retries.pop_front()
        else {
            drop(permit);
            return false;
        };
        let target_id = *next_target_id;
        *next_target_id = next_target_id.wrapping_add(1);
        spawn_quic(
            in_flight_quics,
            target_id,
            &target,
            udp_address,
            suppression_key,
            permit,
            quic_dialer,
            ctx,
            attempt_timeout,
            quic_done_tx,
        );
        true
    };

    let drain_active_quic_retries =
        |pending_active_quic_retries: &mut VecDeque<(
            ReadyDirectTarget,
            SocketAddr,
            UdpSuppressionKey,
        )>,
         in_flight_quics: &mut HashMap<u64, InFlightQuic>,
         next_target_id: &mut u64,
         tcp_in_flight: usize,
         has_scheduled_tcp_fallbacks: bool,
         max_conc: usize,
         permits: &Arc<tokio::sync::Semaphore>,
         ctx: &DialContext,
         attempt_timeout: Duration,
         quic_done_tx: &mpsc::UnboundedSender<u64>| {
            while tcp_in_flight + in_flight_quics.len() < max_conc
                && !pending_active_quic_retries.is_empty()
            {
                let reserve_for_tcp =
                    max_conc >= 2 && tcp_in_flight == 0 && has_scheduled_tcp_fallbacks;
                if reserve_for_tcp && tcp_in_flight + in_flight_quics.len() + 1 >= max_conc {
                    break;
                }
                let Ok(permit) = Arc::clone(permits).try_acquire_owned() else {
                    break;
                };
                if !try_launch_active_quic_retry(
                    pending_active_quic_retries,
                    in_flight_quics,
                    next_target_id,
                    permit,
                    ctx,
                    attempt_timeout,
                    quic_done_tx,
                ) {
                    break;
                }
            }
        };

    loop {
        // 0. Promote any scheduled TCP fallbacks whose head-start delay elapsed.
        let now = tokio::time::Instant::now();
        let mut idx = 0;
        while idx < scheduled_tcp_fallbacks.len() {
            if scheduled_tcp_fallbacks[idx].0 <= now {
                let (_, _, target) = scheduled_tcp_fallbacks.remove(idx);
                ready_tcp_fallbacks.push_back(target);
            } else {
                idx += 1;
            }
        }

        // 1. Feed bounded concurrent OS DNS lookups independently of literal IPs
        //    and fresh LAN candidates.
        while lookups.len() < max_conc {
            let Some((host_ep, is_recent)) = pending_hostnames.pop_front() else {
                break;
            };
            let resolver = Arc::clone(&resolver);
            let policy = ctx.dialer.direct_address_policy;
            let lookup_wanted = Wanted(direct_cancel_tx.subscribe());
            lookups.spawn(async move {
                let outcome = resolve_hostname_for_dial(
                    resolver.as_ref(),
                    &host_ep.host,
                    host_ep.ports.tcp,
                    policy,
                    limits,
                    lookup_wanted,
                )
                .await;
                (host_ep, is_recent, outcome)
            });
        }

        // 2a. Strict priority: launch ready TCP fallbacks (head-start elapsed
        //     or paired QUIC failed early) under the shared 4-attempt budget.
        while tcp_attempts.len() + in_flight_quics.len() < max_conc
            && !ready_tcp_fallbacks.is_empty()
        {
            let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                break;
            };
            let Some(target) = ready_tcp_fallbacks.pop_front() else {
                drop(permit);
                break;
            };
            spawn_tcp(
                &mut tcp_attempts,
                target,
                permit,
                ctx,
                &direct_cancel_tx,
                limits.direct_attempt_timeout,
            );
        }

        // 2b. Launch parallel active-use QUIC retries (from suppressed targets
        //     whose TCP leg already started immediately), without ever starving
        //     TCP fallbacks.
        drain_active_quic_retries(
            &mut pending_active_quic_retries,
            &mut in_flight_quics,
            &mut next_target_id,
            tcp_attempts.len(),
            !scheduled_tcp_fallbacks.is_empty(),
            max_conc,
            &permits,
            ctx,
            limits.direct_attempt_timeout,
            &quic_done_tx,
        );

        // 2c. Launch next direct candidate when a shared per-remote concurrency
        //     permit is available and either nothing is in flight or the
        //     stagger timer has elapsed. Reserve 1 permit whenever scheduled
        //     TCP fallbacks exist and no TCP attempt is running yet so blocked
        //     UDP attempts can never starve TCP fallback.
        while tcp_attempts.len() + in_flight_quics.len() < max_conc
            && ((tcp_attempts.is_empty() && in_flight_quics.is_empty()) || next_stagger.is_none())
            && !ready_targets.is_empty()
        {
            let reserve_for_tcp =
                max_conc >= 2 && tcp_attempts.is_empty() && !scheduled_tcp_fallbacks.is_empty();
            if reserve_for_tcp && tcp_attempts.len() + in_flight_quics.len() + 1 >= max_conc {
                break;
            }
            let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                break;
            };
            let Some(target) = ready_targets.pop_front() else {
                drop(permit);
                break;
            };

            let maybe_quic = ctx
                .dialer
                .direct_quic
                .dialer()
                .zip(target.udp_address)
                .filter(|_| target.proxy.is_none());

            match maybe_quic {
                Some((quic_dialer, udp_address)) => {
                    let suppression_key = UdpSuppressionKey {
                        network_generation: ctx.dialer.direct_quic.current_network_generation(),
                        server_pin: ctx.dialer.server,
                        udp_address,
                    };
                    match ctx
                        .dialer
                        .direct_quic
                        .suppression
                        .take_dial_plan(suppression_key, limits.allow_suppressed_active_retry)
                    {
                        UdpSuppressionDecision::TryQuicFirst => {
                            let target_id = next_target_id;
                            next_target_id = next_target_id.wrapping_add(1);
                            spawn_quic(
                                &mut in_flight_quics,
                                target_id,
                                &target,
                                udp_address,
                                suppression_key,
                                permit,
                                quic_dialer,
                                ctx,
                                limits.direct_attempt_timeout,
                                &quic_done_tx,
                            );
                            if !ctx.quic_only {
                                let tcp_at =
                                    tokio::time::Instant::now() + limits.quic_tcp_head_start;
                                scheduled_tcp_fallbacks.push((tcp_at, target_id, target));
                            }
                        }
                        UdpSuppressionDecision::PreferTcpWithOneActiveRetry => {
                            if ctx.quic_only {
                                let target_id = next_target_id;
                                next_target_id = next_target_id.wrapping_add(1);
                                spawn_quic(
                                    &mut in_flight_quics,
                                    target_id,
                                    &target,
                                    udp_address,
                                    suppression_key,
                                    permit,
                                    quic_dialer,
                                    ctx,
                                    limits.direct_attempt_timeout,
                                    &quic_done_tx,
                                );
                            } else {
                                // Prefer TCP immediately at t=0; run 1 active QUIC
                                // retry in parallel without delaying TCP.
                                let retry_target = target.clone();
                                spawn_tcp(
                                    &mut tcp_attempts,
                                    target,
                                    permit,
                                    ctx,
                                    &direct_cancel_tx,
                                    limits.direct_attempt_timeout,
                                );
                                pending_active_quic_retries.push_back((
                                    retry_target,
                                    udp_address,
                                    suppression_key,
                                ));
                            }
                        }
                        UdpSuppressionDecision::PreferTcpOnly => {
                            if ctx.quic_only {
                                drop(permit);
                            } else {
                                spawn_tcp(
                                    &mut tcp_attempts,
                                    target,
                                    permit,
                                    ctx,
                                    &direct_cancel_tx,
                                    limits.direct_attempt_timeout,
                                );
                            }
                        }
                    }
                }
                None => {
                    if ctx.quic_only {
                        drop(permit);
                    } else {
                        spawn_tcp(
                            &mut tcp_attempts,
                            target,
                            permit,
                            ctx,
                            &direct_cancel_tx,
                            limits.direct_attempt_timeout,
                        );
                    }
                }
            }

            if !ready_targets.is_empty() || !lookups.is_empty() || !pending_hostnames.is_empty() {
                next_stagger = Some(Box::pin(tokio::time::sleep(limits.address_attempt_stagger)));
            }
        }

        // Launch any parallel active QUIC retry queued right above if a permit
        // is immediately available without starving scheduled TCP fallbacks.
        drain_active_quic_retries(
            &mut pending_active_quic_retries,
            &mut in_flight_quics,
            &mut next_target_id,
            tcp_attempts.len(),
            !scheduled_tcp_fallbacks.is_empty(),
            max_conc,
            &permits,
            ctx,
            limits.direct_attempt_timeout,
            &quic_done_tx,
        );

        // 3. Done if nothing remains pending, resolving, queued, or in flight.
        if pending_hostnames.is_empty()
            && ready_targets.is_empty()
            && scheduled_tcp_fallbacks.is_empty()
            && ready_tcp_fallbacks.is_empty()
            && pending_active_quic_retries.is_empty()
            && lookups.is_empty()
            && tcp_attempts.is_empty()
            && in_flight_quics.is_empty()
        {
            return None;
        }

        // 4. Wait for parent cancellation, QUIC completion, TCP completion,
        //    lookup completion, scheduled TCP head-start timer, shared permit
        //    availability, or stagger timer.
        let total_in_flight = tcp_attempts.len() + in_flight_quics.len();
        let next_tcp_fallback_deadline = scheduled_tcp_fallbacks.iter().map(|(at, _, _)| *at).min();
        let stagger_active =
            next_stagger.is_some() && !ready_targets.is_empty() && total_in_flight < max_conc;
        let reserve_for_tcp = max_conc >= 2
            && tcp_attempts.is_empty()
            && !scheduled_tcp_fallbacks.is_empty()
            && total_in_flight + 1 >= max_conc;
        let can_launch_active_quic_retry = !pending_active_quic_retries.is_empty()
            && total_in_flight < max_conc
            && !reserve_for_tcp;
        let can_launch_new_target = !ready_targets.is_empty()
            && total_in_flight < max_conc
            && (total_in_flight == 0 || next_stagger.is_none())
            && !reserve_for_tcp;
        let waiting_for_shared_permit = total_in_flight < max_conc
            && (!ready_tcp_fallbacks.is_empty()
                || can_launch_active_quic_retry
                || can_launch_new_target);

        tokio::select! {
            biased;
            () = async { while parent_interest.changed().await.is_ok() {} } => {
                drop(direct_cancel_tx);
                lookups.abort_all();
                tcp_attempts.abort_all();
                in_flight_quics.clear();
                return None;
            }
            Some(finished_id) = quic_done_rx.recv(), if !in_flight_quics.is_empty() => {
                let Some(mut quic) = in_flight_quics.remove(&finished_id) else {
                    continue;
                };
                match quic
                    .result_rx
                    .as_mut()
                    .expect("in-flight QUIC holds result receiver")
                    .try_recv()
                {
                    Ok(Ok(success)) => {
                        ctx.dialer
                            .direct_quic
                            .suppression
                            .record_quic_success(quic.suppression_key);
                        let winner = StagedDialWinner {
                            way: StagedWay::Direct(quic.way.clone()),
                            resolved_address: Some(quic.tcp_address),
                            lan_candidate: quic.lan_candidate,
                            carrier: Carrier::from_custom(success.carrier, success.server),
                        };
                        drop(direct_cancel_tx);
                        lookups.abort_all();
                        tcp_attempts.abort_all();
                        in_flight_quics.clear();
                        return Some(StagedDialResult {
                            winner,
                            failed_udp_keys_for_winner: Vec::new(),
                            late_upgrade: None,
                        });
                    }
                    Ok(Err(quic_err)) => {
                        if quic_err.kind.counts_as_udp_reachability_failure() {
                            udp_reachability_failed_keys.insert(quic.suppression_key);
                            if ctx.quic_only {
                                ctx.failed_udp_keys
                                    .lock()
                                    .expect("failed udp keys lock not poisoned")
                                    .insert(quic.suppression_key);
                            }
                        }
                        ctx.failures
                            .lock()
                            .expect("failures lock not poisoned")
                            .record_failure(false, &quic_err.kind.into_attempt_failure());
                        // Promote this target's scheduled TCP fallback immediately
                        // rather than waiting out the 100 ms QUIC head start!
                        if let Some(pos) = scheduled_tcp_fallbacks
                            .iter()
                            .position(|(_, id, _)| *id == finished_id)
                        {
                            let (_, _, target) = scheduled_tcp_fallbacks.remove(pos);
                            ready_tcp_fallbacks.push_front(target);
                        }
                        next_stagger = None;
                    }
                    Err(_) => {
                        if let Some(pos) = scheduled_tcp_fallbacks
                            .iter()
                            .position(|(_, id, _)| *id == finished_id)
                        {
                            let (_, _, target) = scheduled_tcp_fallbacks.remove(pos);
                            ready_tcp_fallbacks.push_front(target);
                        }
                        next_stagger = None;
                    }
                }
            }
            Some(joined) = tcp_attempts.join_next(), if !tcp_attempts.is_empty() => {
                match joined {
                    Ok((way, address, lan_candidate, Ok(carrier))) => {
                        let failed_udp_keys_for_winner: Vec<UdpSuppressionKey> =
                            udp_reachability_failed_keys
                                .iter()
                                .copied()
                                .filter(|key| key.udp_address.ip() == address.ip())
                                .collect();
                        // Permit AT MOST ONE bounded late direct QUIC upgrade
                        // when an in-flight QUIC attempt is already running,
                        // cancelling all other losers immediately!
                        let late_upgrade = if limits.allow_late_upgrade && !in_flight_quics.is_empty() {
                            let selected_id = in_flight_quics
                                .iter()
                                .find(|(_, q)| q.tcp_address.ip() == address.ip())
                                .map(|(id, _)| *id)
                                .or_else(|| in_flight_quics.keys().min().copied());
                            selected_id
                                .and_then(|id| in_flight_quics.remove(&id))
                                .map(|q| {
                                    let same_ip_as_working_tcp =
                                        q.udp_address.ip() == address.ip();
                                    q.into_pending_late_upgrade(
                                        limits.late_upgrade_timeout,
                                        same_ip_as_working_tcp,
                                    )
                                })
                        } else {
                            None
                        };
                        drop(direct_cancel_tx);
                        lookups.abort_all();
                        tcp_attempts.abort_all();
                        in_flight_quics.clear();
                        return Some(StagedDialResult {
                            winner: StagedDialWinner {
                                way: StagedWay::Direct(way),
                                resolved_address: Some(address),
                                lan_candidate,
                                carrier,
                            },
                            failed_udp_keys_for_winner,
                            late_upgrade,
                        });
                    }
                    Ok((_way, _address, _lan_candidate, Err(failure))) => {
                        ctx.failures
                            .lock()
                            .expect("failures lock not poisoned")
                            .record_failure(false, &failure.kind);
                        // Fast failure or per-attempt timeout frees a slot
                        // immediately without waiting out the stagger interval.
                        next_stagger = None;
                    }
                    Err(_) => {
                        next_stagger = None;
                    }
                }
            }
            Some(joined) = lookups.join_next(), if !lookups.is_empty() => {
                if let Ok((host_ep, is_recent, ResolveOutcome::Resolved(addrs))) = joined {
                    let way = StagedDirectWay::Hostname(host_ep);
                    if is_recent {
                        // Push in reverse so first interleaved address sits at the front.
                        for addr in addrs.into_iter().rev() {
                            enqueue_saved(
                                way.clone(),
                                addr,
                                true,
                                &ctx.dialer.proxies,
                                &mut seen_targets,
                                &mut ready_targets,
                            );
                        }
                    } else {
                        for addr in addrs {
                            enqueue_saved(
                                way.clone(),
                                addr,
                                false,
                                &ctx.dialer.proxies,
                                &mut seen_targets,
                                &mut ready_targets,
                            );
                        }
                    }
                }
            }
            () = async {
                if let Some(deadline) = next_tcp_fallback_deadline {
                    tokio::time::sleep_until(deadline).await;
                }
            }, if next_tcp_fallback_deadline.is_some() => {
                // Loop header promotes all due scheduled TCP fallbacks.
            }
            permit = Arc::clone(&permits).acquire_owned(), if waiting_for_shared_permit => {
                if let Ok(permit) = permit {
                    if let Some(target) = ready_tcp_fallbacks.pop_front() {
                        spawn_tcp(
                            &mut tcp_attempts,
                            target,
                            permit,
                            ctx,
                            &direct_cancel_tx,
                            limits.direct_attempt_timeout,
                        );
                    } else if can_launch_active_quic_retry {
                        let _ = try_launch_active_quic_retry(
                            &mut pending_active_quic_retries,
                            &mut in_flight_quics,
                            &mut next_target_id,
                            permit,
                            ctx,
                            limits.direct_attempt_timeout,
                            &quic_done_tx,
                        );
                    } else if can_launch_new_target
                        && let Some(target) = ready_targets.pop_front()
                    {
                        // Re-push to front and release permit so step 2c handles
                        // QUIC vs TCP selection uniformly.
                        ready_targets.push_front(target);
                        drop(permit);
                    }
                }
            }
            () = async {
                if let Some(sleep) = next_stagger.as_mut() {
                    sleep.await;
                }
            }, if stagger_active => {
                next_stagger = None;
            }
        }
    }
}

async fn dial_one_direct_target(
    target: &ReadyDirectTarget,
    tls: &PinnedTls,
    dialer: &WayDialer,
    attempt_timeout: Duration,
    mut interest: watch::Receiver<()>,
) -> Result<Carrier, ConnectFailure> {
    let upgrade_interest = interest.clone();
    let per_attempt_timeout = dialer.handshake_timeout.min(attempt_timeout);
    let mut attempt_dialer = dialer.clone();
    attempt_dialer.handshake_timeout = per_attempt_timeout;
    let proxy = target.proxy.clone();
    let lan_confinement = target.lan_confinement.clone();
    let connecting = tokio::time::timeout(per_attempt_timeout, async {
        let stream = match lan_confinement {
            Some((lan_key, iface_name)) => open_direct_socket_on_interface(
                target.address,
                lan_key.interface_index,
                &iface_name,
                attempt_dialer.direct_address_policy,
            )
            .await
            .map_err(ConnectFailure::from_open_error)?,
            None => open_direct_socket(target.address, proxy, attempt_dialer.direct_address_policy)
                .await
                .map_err(ConnectFailure::from_open_error)?,
        };
        upgrade_stream_to_carrier(
            stream,
            tls,
            &attempt_dialer,
            upgrade_interest,
            crate::CarrierKind::Http2Tcp,
        )
        .await
    });
    tokio::select! {
        biased;
        () = async { while interest.changed().await.is_ok() {} } => {
            Err(ConnectFailure::connection_failed(crate::no_longer_wanted()))
        }
        result = connecting => match result {
            Ok(outcome) => outcome,
            Err(_) => Err(ConnectFailure::connection_failed(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "direct address connection attempt timed out",
            ))),
        }
    }
}

pub(crate) async fn dial_packet_relay(
    relay: &str,
    dialer: &WayDialer,
    tls: &PinnedTls,
    wanted: Wanted,
    trace: &crate::traversal::RelayDial,
) -> Option<Carrier> {
    let quic = dialer.direct_quic.dialer()?;
    let relays = dialer.relays.get()?;
    if !relays.chosen(relay) {
        return None;
    }
    let request = crate::direct_quic::PacketQuicDialRequest {
        join: relays.join_packet(relay.to_owned(), dialer.server, wanted.clone()),
        identity: tls.identity().clone(),
        server_pin: dialer.server,
        enrollment_token: tls.enrollment_token().cloned(),
        timeout: dialer.handshake_timeout,
        wanted,
    };
    trace.event("QUIC started");
    let success = trace.track_packet(quic.dial_packet(request)).await;
    if success.is_none() {
        trace.event("QUIC failed");
    }
    success.map(|s| Carrier::from_custom(s.carrier, s.server))
}

async fn dial_relay_side(relay_ways: Vec<String>, ctx: &DialContext) -> Option<StagedDialResult> {
    let mut relays = relay_ways.into_iter();
    while let Some(relay) = relays.next() {
        let mut trace = crate::traversal::RelayDial::start(ctx.dialer.server);
        // Give QUIC the same head start as before. A slow packet join can
        // still finish while the byte join authenticates. The enclosing race
        // bounds both handshakes and drops the loser before sending any work.
        let packet = async {
            dial_packet_relay(
                &relay,
                &ctx.dialer,
                &ctx.tls,
                Wanted(ctx.dial_interest.subscribe()),
                &trace,
            )
            .await
            .map(Ok)
        };
        let byte = async {
            trace.event("HTTP/2 started");
            let result = dial_byte_relay(&relay, ctx).await;
            if let Err(failure) = &result {
                trace.event("HTTP/2 failed");
                ctx.failures
                    .lock()
                    .expect("failures lock not poisoned")
                    .record_failure(false, &failure.kind);
                // Don't strand another relay behind a stalled packet join.
                // On the last relay we can still wait for QUIC.
                if relays.len() == 0 {
                    return None;
                }
            }
            Some(result)
        };
        let result = race(packet, byte, ctx.dialer.handshake_timeout / 2).await;
        let Some(Ok(carrier)) = result else {
            trace.finish("failed");
            continue;
        };
        trace.finish(if carrier.kind() == crate::CarrierKind::Http2Relay {
            "HTTP/2 connected"
        } else {
            "QUIC connected"
        });
        return Some(StagedDialResult {
            winner: StagedDialWinner {
                way: StagedWay::Relay(relay),
                resolved_address: None,
                lan_candidate: None,
                carrier,
            },
            failed_udp_keys_for_winner: Vec::new(),
            late_upgrade: None,
        });
    }
    None
}

async fn dial_byte_relay(relay: &str, ctx: &DialContext) -> Result<Carrier, ConnectFailure> {
    let interest = ctx.dial_interest.subscribe();
    let stream = open_connection(
        &Way::Relay(relay.to_owned()),
        &ctx.dialer,
        Wanted(interest.clone()),
    )
    .await
    .map_err(ConnectFailure::from_open_error)?;
    upgrade_stream_to_carrier(
        stream,
        &ctx.tls,
        &ctx.dialer,
        interest,
        crate::CarrierKind::Http2Relay,
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct ScriptedResolver {
        calls: AtomicUsize,
        seen_hosts: StdMutex<Vec<(String, u16)>>,
        delay: Duration,
        responses: StdMutex<VecDeque<std::io::Result<Vec<SocketAddr>>>>,
    }

    impl ScriptedResolver {
        fn new(delay: Duration, responses: Vec<std::io::Result<Vec<SocketAddr>>>) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                seen_hosts: StdMutex::new(Vec::new()),
                delay,
                responses: StdMutex::new(responses.into()),
            }
        }
    }

    impl HostResolver for ScriptedResolver {
        fn lookup(
            &self,
            ascii_host: &str,
            port: u16,
        ) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            self.seen_hosts
                .lock()
                .unwrap()
                .push((ascii_host.to_owned(), port));
            let delay = self.delay;
            let next = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Ok(Vec::new()));
            Box::pin(async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                next
            })
        }
    }

    #[test]
    fn filters_deduplicates_normalizes_and_interleaves_up_to_16_without_family_starvation() {
        let port = NonZeroU16::new(7777).unwrap();
        let mut raw = vec![
            // Ineligible entries must be dropped:
            SocketAddr::V6(SocketAddrV6::new("fe80::1".parse().unwrap(), 7777, 0, 3)),
            "169.254.1.2:7777".parse().unwrap(),
            "127.0.0.1:7777".parse().unwrap(),
            "0.0.0.0:7777".parse().unwrap(),
            "224.0.0.1:7777".parse().unwrap(),
            "255.255.255.255:7777".parse().unwrap(),
            // Scoped global IPv6 must also be dropped:
            SocketAddr::V6(SocketAddrV6::new(
                "2001:db8::99".parse().unwrap(),
                7777,
                0,
                2,
            )),
            // Mapped IPv4 normalizes and deduplicates with literal IPv4:
            "[::ffff:198.51.100.1]:7777".parse().unwrap(),
            "198.51.100.1:7777".parse().unwrap(),
        ];
        // Add 20 more IPv4s BEFORE 2 IPv6s to prove IPv6 is NOT starved by a
        // naive pre-interleave 16-entry truncation.
        for i in 2..=21u8 {
            raw.push(format!("198.51.100.{i}:9999").parse().unwrap());
        }
        raw.push("[2001:db8::1]:9999".parse().unwrap());
        raw.push("[2001:db8::2]:9999".parse().unwrap());
        // Duplicate IPv6:
        raw.push("[2001:db8::1]:9999".parse().unwrap());

        let result = filter_dedup_interleave_resolved(
            &raw,
            port,
            DirectAddressPolicy::STANDARD,
            MAX_RESOLVED_ADDRESSES_PER_NAME,
        );

        assert_eq!(result.len(), 16);
        // First eligible was IPv4 (normalized mapped 198.51.100.1), interleaved
        // with the two IPv6 addresses at indices 1 and 3, and all ports forced
        // to the target TCP port 7777.
        assert_eq!(result[0], "198.51.100.1:7777".parse().unwrap());
        assert_eq!(result[1], "[2001:db8::1]:7777".parse().unwrap());
        assert_eq!(result[2], "198.51.100.2:7777".parse().unwrap());
        assert_eq!(result[3], "[2001:db8::2]:7777".parse().unwrap());
        assert_eq!(result[4], "198.51.100.3:7777".parse().unwrap());
        assert!(result.iter().all(|addr| addr.port() == 7777));
    }

    #[test]
    fn interleaves_starting_with_ipv6_when_os_prefers_ipv6() {
        let port = NonZeroU16::new(8443).unwrap();
        let raw = vec![
            "[2001:db8::1]:8443".parse().unwrap(),
            "[2001:db8::2]:8443".parse().unwrap(),
            "198.51.100.1:8443".parse().unwrap(),
            "198.51.100.2:8443".parse().unwrap(),
        ];
        let result = filter_dedup_interleave_resolved(
            &raw,
            port,
            DirectAddressPolicy::STANDARD,
            MAX_RESOLVED_ADDRESSES_PER_NAME,
        );
        assert_eq!(
            result,
            vec![
                "[2001:db8::1]:8443".parse().unwrap(),
                "198.51.100.1:8443".parse().unwrap(),
                "[2001:db8::2]:8443".parse().unwrap(),
                "198.51.100.2:8443".parse().unwrap(),
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn resolve_preserves_absolute_lookup_times_out_fails_empties_and_cancels() {
        let port = NonZeroU16::new(7777).unwrap();
        let abs_host = DirectHostname::parse("Büro.Example.").unwrap();
        let limits = DirectDialLimits {
            lookup_timeout: Duration::from_millis(50),
            ..Default::default()
        };

        // 1. Absolute IDNA lookup passes trailing-dot punycode to OS resolver
        //    and returns fresh results on each dial (zero retention).
        let resolver = ScriptedResolver::new(
            Duration::ZERO,
            vec![
                Ok(vec!["198.51.100.10:7777".parse().unwrap()]),
                Ok(vec!["198.51.100.20:7777".parse().unwrap()]),
            ],
        );
        let (tx, _) = watch::channel(());
        let first = resolve_hostname_for_dial(
            &resolver,
            &abs_host,
            port,
            DirectAddressPolicy::STANDARD,
            limits,
            Wanted::while_held(&tx),
        )
        .await;
        let second = resolve_hostname_for_dial(
            &resolver,
            &abs_host,
            port,
            DirectAddressPolicy::STANDARD,
            limits,
            Wanted::while_held(&tx),
        )
        .await;
        assert!(matches!(
            first,
            ResolveOutcome::Resolved(ref addrs) if addrs == &["198.51.100.10:7777".parse().unwrap()]
        ));
        assert!(matches!(
            second,
            ResolveOutcome::Resolved(ref addrs) if addrs == &["198.51.100.20:7777".parse().unwrap()]
        ));
        assert_eq!(resolver.calls.load(Ordering::Acquire), 2);
        assert_eq!(
            *resolver.seen_hosts.lock().unwrap(),
            vec![
                ("xn--bro-hoa.example.".to_owned(), 7777),
                ("xn--bro-hoa.example.".to_owned(), 7777),
            ]
        );

        // 2. Empty and all-ineligible results yield ResolveOutcome::Empty.
        let empty_resolver = ScriptedResolver::new(
            Duration::ZERO,
            vec![
                Ok(Vec::new()),
                Ok(vec![
                    "169.254.1.2:7777".parse().unwrap(),
                    "[fe80::1]:7777".parse().unwrap(),
                    "127.0.0.1:7777".parse().unwrap(),
                ]),
            ],
        );
        assert!(matches!(
            resolve_hostname_for_dial(
                &empty_resolver,
                &abs_host,
                port,
                DirectAddressPolicy::STANDARD,
                limits,
                Wanted::while_held(&tx),
            )
            .await,
            ResolveOutcome::Empty
        ));
        assert!(matches!(
            resolve_hostname_for_dial(
                &empty_resolver,
                &abs_host,
                port,
                DirectAddressPolicy::STANDARD,
                limits,
                Wanted::while_held(&tx),
            )
            .await,
            ResolveOutcome::Empty
        ));

        // 3. OS lookup error yields ResolveOutcome::Failed.
        let failing_resolver = ScriptedResolver::new(
            Duration::ZERO,
            vec![Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "nxdomain",
            ))],
        );
        assert!(matches!(
            resolve_hostname_for_dial(
                &failing_resolver,
                &abs_host,
                port,
                DirectAddressPolicy::STANDARD,
                limits,
                Wanted::while_held(&tx),
            )
            .await,
            ResolveOutcome::Failed(_)
        ));

        // 4. Slow lookup exceeding injectable timeout yields TimedOut.
        let slow_resolver = ScriptedResolver::new(
            Duration::from_secs(5),
            vec![Ok(vec!["198.51.100.10:7777".parse().unwrap()])],
        );
        assert!(matches!(
            resolve_hostname_for_dial(
                &slow_resolver,
                &abs_host,
                port,
                DirectAddressPolicy::STANDARD,
                limits,
                Wanted::while_held(&tx),
            )
            .await,
            ResolveOutcome::TimedOut
        ));

        // 5. Dropping Wanted cancels an in-flight lookup immediately.
        let (cancel_tx, _) = watch::channel(());
        let cancel_wanted = Wanted::while_held(&cancel_tx);
        let hang_resolver = Arc::new(ScriptedResolver::new(
            Duration::from_secs(5),
            vec![Ok(vec!["198.51.100.10:7777".parse().unwrap()])],
        ));
        let host_clone = abs_host.clone();
        let task = tokio::spawn(async move {
            resolve_hostname_for_dial(
                hang_resolver.as_ref(),
                &host_clone,
                port,
                DirectAddressPolicy::STANDARD,
                limits,
                cancel_wanted,
            )
            .await
        });
        tokio::task::yield_now().await;
        drop(cancel_tx);
        assert!(matches!(task.await.unwrap(), ResolveOutcome::Cancelled));
    }

    #[test]
    fn proxy_policy_matches_hostname_idna_absolute_and_resolved_ip_exemptions() {
        let host = DirectHostname::parse("Büro.Example.").unwrap();
        let local_host = DirectHostname::parse("workstation.local").unwrap();
        let public_ip: SocketAddr = "198.51.100.10:7777".parse().unwrap();
        let private_ip: SocketAddr = "192.168.1.20:7777".parse().unwrap();

        // Proxy applies when neither hostname nor resolved IP is in NO_PROXY.
        let proxies = DirectProxies::given("http://127.0.0.1:3128", "");
        assert!(proxies.for_hostname_and_address(&host, public_ip).is_some());

        // NO_PROXY matching canonical ASCII hostname exempts even an absolute
        // trailing-dot IDNA name.
        let exempt_by_host = DirectProxies::given("http://127.0.0.1:3128", "xn--bro-hoa.example");
        assert!(
            exempt_by_host
                .for_hostname_and_address(&host, public_ip)
                .is_none()
        );

        // NO_PROXY matching `.local` exempts `.local` hostnames.
        let exempt_local = DirectProxies::given("http://127.0.0.1:3128", ".local");
        assert!(
            exempt_local
                .for_hostname_and_address(&local_host, private_ip)
                .is_none()
        );

        // NO_PROXY matching resolved IP CIDR exempts even when hostname is not listed.
        let exempt_by_ip = DirectProxies::given("http://127.0.0.1:3128", "192.168.0.0/16");
        assert!(
            exempt_by_ip
                .for_hostname_and_address(&host, private_ip)
                .is_none()
        );
        assert!(
            exempt_by_ip
                .for_hostname_and_address(&host, public_ip)
                .is_some()
        );
    }

    #[test]
    fn os_host_resolver_enforces_configured_concurrency_bound() {
        let default_resolver = OsHostResolver::default();
        assert_eq!(
            default_resolver.available_permits(),
            MAX_CONCURRENT_OS_DNS_LOOKUPS
        );

        let bounded = OsHostResolver::with_max_concurrent(4);
        assert_eq!(bounded.available_permits(), 4);

        // Zero is clamped to 1 so the semaphore can never deadlock every lookup.
        let clamped = OsHostResolver::with_max_concurrent(0);
        assert_eq!(clamped.available_permits(), 1);
    }
}
