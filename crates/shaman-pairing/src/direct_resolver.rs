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
    collections::{HashSet, VecDeque},
    net::{IpAddr, SocketAddr, SocketAddrV4, SocketAddrV6},
    num::NonZeroU16,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex, OnceLock},
    time::Duration,
};

use futures_util::future::BoxFuture;
use hyper_util::client::proxy::matcher::Intercept;
use tokio::{
    sync::{Semaphore, watch},
    task::JoinSet,
};

use crate::{
    DirectAddressPolicy, DirectHostname, DirectHostnameEndpoint, DirectIpEndpoint, DirectProxies,
    DiscoveryCandidateKey, IpProvenance, LanDiscoveryCandidate, StagedDirectWay, StagedWay,
    StoredRemote, Wanted, canonical_relay,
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
    /// Maximum concurrent direct attempts per remote (default `4`).
    pub max_concurrent_direct_attempts: usize,
    /// Delay before launching the next direct candidate while earlier attempts
    /// are still pending (default `250 ms`).
    pub address_attempt_stagger: Duration,
    /// Per-attempt timeout covering TCP connect + TLS handshake + HTTP/2
    /// startup for one direct candidate (default `3 s`, separate from the
    /// overall 10 s dial budget).
    pub direct_attempt_timeout: Duration,
}

impl Default for DirectDialLimits {
    fn default() -> Self {
        Self {
            lookup_timeout: DEFAULT_DNS_LOOKUP_TIMEOUT,
            max_addresses_per_name: MAX_RESOLVED_ADDRESSES_PER_NAME,
            max_concurrent_direct_attempts: MAX_CONCURRENT_DIRECT_ATTEMPTS,
            address_attempt_stagger: DEFAULT_ADDRESS_ATTEMPT_STAGGER,
            direct_attempt_timeout: DEFAULT_DIRECT_ATTEMPT_TIMEOUT,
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
    Box::pin(async move {
        if !wanted.still() {
            return Err(StagedDialFailed {
                failures: AttemptFailures::default(),
                cancelled: true,
                timed_out: false,
            });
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
        let (local_interest_tx, _) = watch::channel(());
        let local_interest = Arc::new(local_interest_tx);
        let ctx = DialContext {
            tls,
            dialer: dialer.clone(),
            failures: Arc::clone(&failures),
            dial_interest: Arc::clone(&local_interest),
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
        result
    })
    .await
}

struct DialContext {
    tls: PinnedTls,
    dialer: WayDialer,
    failures: Arc<StdMutex<AttemptFailures>>,
    dial_interest: Arc<watch::Sender<()>>,
}

struct ReadyDirectTarget {
    way: StagedDirectWay,
    address: SocketAddr,
    proxy: Option<Intercept>,
    /// When `Some`, this target came from a matched LAN discovery candidate
    /// and MUST be dialled strictly confined to `(interface_index, name)` with
    /// NO HTTP proxy.
    lan_confinement: Option<(DiscoveryCandidateKey, String)>,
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
) -> Option<StagedDialWinner> {
    // Keep WSL preference ahead of network direct ways (Spec #1168).
    for port in wsl_ports {
        let interest = ctx.dial_interest.subscribe();
        let way = Way::Wsl { port };
        match open_connection(&way, &ctx.dialer, Wanted(interest.clone()))
            .await
            .map_err(ConnectFailure::from_open_error)
        {
            Ok(stream) => {
                match upgrade_stream_to_carrier(stream, &ctx.tls, &ctx.dialer, interest).await {
                    Ok(carrier) => {
                        return Some(StagedDialWinner {
                            way: StagedWay::Wsl { port },
                            resolved_address: None,
                            lan_candidate: None,
                            carrier,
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
    type DirectAttemptJoin = (
        StagedDirectWay,
        SocketAddr,
        Option<DiscoveryCandidateKey>,
        Result<Carrier, ConnectFailure>,
    );
    let mut attempts: JoinSet<DirectAttemptJoin> = JoinSet::new();
    let mut next_stagger: Option<Pin<Box<tokio::time::Sleep>>> = None;

    // Scoped child interest dropped immediately on return/cancellation so all
    // losing lookups and socket attempts cancel at once.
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
        if seen.insert(SeenDirectTarget::Saved {
            proxy: proxy_key,
            address,
        }) {
            let target = ReadyDirectTarget {
                way,
                address,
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

    loop {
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

        // 2. Launch next direct attempt when a shared per-remote concurrency
        //    permit is available and either nothing is in flight or the
        //    stagger timer has elapsed.
        while attempts.len() < max_conc
            && (attempts.is_empty() || next_stagger.is_none())
            && !ready_targets.is_empty()
        {
            let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                break;
            };
            let Some(target) = ready_targets.pop_front() else {
                drop(permit);
                break;
            };
            let tls = ctx.tls.clone();
            let dialer = ctx.dialer.clone();
            let interest = direct_cancel_tx.subscribe();
            let attempt_timeout = limits.direct_attempt_timeout;
            let lan_key = target.lan_confinement.as_ref().map(|(key, _)| *key);
            attempts.spawn(async move {
                let _permit = permit;
                let result =
                    dial_one_direct_target(&target, &tls, &dialer, attempt_timeout, interest).await;
                (target.way, target.address, lan_key, result)
            });
            if !ready_targets.is_empty() || !lookups.is_empty() || !pending_hostnames.is_empty() {
                next_stagger = Some(Box::pin(tokio::time::sleep(limits.address_attempt_stagger)));
            }
        }

        // 3. Done if nothing remains pending, resolving, queued, or in flight.
        if pending_hostnames.is_empty()
            && ready_targets.is_empty()
            && lookups.is_empty()
            && attempts.is_empty()
        {
            return None;
        }

        // 4. Wait for parent cancellation, lookup completion, attempt
        //    completion, shared permit availability, or stagger timer.
        let stagger_active =
            next_stagger.is_some() && !ready_targets.is_empty() && attempts.len() < max_conc;
        let waiting_for_shared_permit = !ready_targets.is_empty()
            && attempts.len() < max_conc
            && (attempts.is_empty() || next_stagger.is_none());
        tokio::select! {
            biased;
            () = async { while parent_interest.changed().await.is_ok() {} } => {
                drop(direct_cancel_tx);
                lookups.abort_all();
                attempts.abort_all();
                return None;
            }
            Some(joined) = attempts.join_next(), if !attempts.is_empty() => {
                match joined {
                    Ok((way, address, lan_candidate, Ok(carrier))) => {
                        drop(direct_cancel_tx);
                        lookups.abort_all();
                        attempts.abort_all();
                        return Some(StagedDialWinner {
                            way: StagedWay::Direct(way),
                            resolved_address: Some(address),
                            lan_candidate,
                            carrier,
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
            permit = Arc::clone(&permits).acquire_owned(), if waiting_for_shared_permit => {
                if let Ok(permit) = permit
                    && let Some(target) = ready_targets.pop_front()
                {
                    let tls = ctx.tls.clone();
                    let dialer = ctx.dialer.clone();
                    let interest = direct_cancel_tx.subscribe();
                    let attempt_timeout = limits.direct_attempt_timeout;
                    let lan_key = target.lan_confinement.as_ref().map(|(key, _)| *key);
                    attempts.spawn(async move {
                        let _permit = permit;
                        let result =
                            dial_one_direct_target(&target, &tls, &dialer, attempt_timeout, interest)
                                .await;
                        (target.way, target.address, lan_key, result)
                    });
                    if !ready_targets.is_empty()
                        || !lookups.is_empty()
                        || !pending_hostnames.is_empty()
                    {
                        next_stagger =
                            Some(Box::pin(tokio::time::sleep(limits.address_attempt_stagger)));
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
        upgrade_stream_to_carrier(stream, tls, &attempt_dialer, upgrade_interest).await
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

async fn dial_relay_side(relay_ways: Vec<String>, ctx: &DialContext) -> Option<StagedDialWinner> {
    for relay in relay_ways {
        let interest = ctx.dial_interest.subscribe();
        let way = Way::Relay(relay.clone());
        match open_connection(&way, &ctx.dialer, Wanted(interest.clone()))
            .await
            .map_err(ConnectFailure::from_open_error)
        {
            Ok(stream) => {
                match upgrade_stream_to_carrier(stream, &ctx.tls, &ctx.dialer, interest).await {
                    Ok(carrier) => {
                        return Some(StagedDialWinner {
                            way: StagedWay::Relay(relay),
                            resolved_address: None,
                            lan_candidate: None,
                            carrier,
                        });
                    }
                    Err(failure) => {
                        ctx.failures
                            .lock()
                            .expect("failures lock not poisoned")
                            .record_failure(false, &failure.kind);
                    }
                }
            }
            Err(failure) => {
                ctx.failures
                    .lock()
                    .expect("failures lock not poisoned")
                    .record_failure(false, &failure.kind);
            }
        }
    }
    None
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
