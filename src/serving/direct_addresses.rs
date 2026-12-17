//! Single injectable live source for the Serving TCP listener's direct
//! addresses (ADR-0119, #648).
//!
//! Replaces the divergent `machine_addresses` (`src/serving.rs`) and
//! `listened_ways` (`src/serving/pair_back.rs`) paths with one listener-driven
//! monitor shared by `/serve`, CLI `shaman serve invite`, pair-back delivery,
//! and staged Phase 1 consumers (`#507` live updates, `#1174` mDNS, `#1177`
//! cutover).
//!
//! Guarantees:
//! - Driven solely by the actual open TCP listener (`OpenTcpListener`) and its
//!   bound port (including when configured with port `0`).
//! - Normalizes mapped IPv4 and enforces the shared `shaman-pairing` direct
//!   address eligibility rules; never exports an interface scope.
//! - Zero OS interface polling while the listener is closed or bound to a
//!   specific address.
//! - Immediate refresh on open, rebind, configuration change, and issuance,
//!   plus periodic refresh every injectable `5 s` while a wildcard listener is
//!   open.
//! - Cancels obsolete scans across listener close/rebind and newer refreshes,
//!   and fences commits by listener generation and scan sequence.
//! - Retains the last good scan for the same listener on transient scan error
//!   or overflow (`> 64` IPs, never truncating), signals an unavailable initial
//!   scan explicitly, and withdraws automatic IPs on an authoritative empty
//!   scan.

use std::{
    fmt,
    future::Future,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex as StdMutex, Weak},
    time::Duration,
};

use tokio::{sync::watch, task::JoinHandle};

use crate::{
    pairing::{DirectAddressPolicy, MAX_DIRECT_ADDRESSES},
    protocol::Way,
};

/// Default periodic refresh interval while a wildcard Serving TCP listener is
/// open (Spec #1168, ADR-0119).
pub const DEFAULT_DIRECT_ADDRESS_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// Active pre-cutover direct way limit matching floor-147 pair-back receivers'
/// 33-way bound (`16 + 1 + 16`) until the coordinated Phase 1 cutover (#1177)
/// removes that bound and switches active writers to the staged 64-IP offers.
pub(crate) const PRE_CUTOVER_DIRECT_WAY_LIMIT: usize = 16;

/// One network interface address observed on the host OS.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InterfaceAddress {
    /// OS interface name (retained for diagnostics and staged per-interface
    /// consumers).
    pub name: String,
    /// Interface IP address as reported by the OS.
    pub ip: IpAddr,
    /// Whether the interface is operationally up (`IFF_UP` / `IfOperStatusUp`).
    pub is_up: bool,
    /// Optional OS interface index. Never exported in direct `SocketAddr` ways.
    pub scope_id: Option<u32>,
}

/// Injectable source of the host's network interfaces.
///
/// Production uses [`OsInterfaceScanner`], which runs `if_addrs::get_if_addrs`
/// off the async runtime threads via `tokio::task::spawn_blocking`.
pub trait InterfaceScanner: Send + Sync + 'static {
    fn scan(
        &self,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<InterfaceAddress>>> + Send + 'static>>;
}

/// Production [`InterfaceScanner`] backed by `if_addrs::get_if_addrs`.
#[derive(Debug, Default)]
pub struct OsInterfaceScanner;

impl InterfaceScanner for OsInterfaceScanner {
    fn scan(
        &self,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<InterfaceAddress>>> + Send + 'static>>
    {
        Box::pin(async {
            tokio::task::spawn_blocking(|| {
                let interfaces = if_addrs::get_if_addrs()?;
                Ok(interfaces
                    .into_iter()
                    .map(|interface| InterfaceAddress {
                        is_up: interface.is_oper_up(),
                        ip: interface.ip(),
                        scope_id: interface.index,
                        name: interface.name,
                    })
                    .collect())
            })
            .await
            .map_err(|error| {
                std::io::Error::other(format!("interface scan task failed: {error}"))
            })?
        })
    }
}

/// The actual open Serving TCP listener whose direct addresses are tracked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct OpenTcpListener {
    /// Actual bound socket address from `TcpListener::local_addr()`.
    pub(crate) address: SocketAddr,
    /// For an IPv6 wildcard bind (`[::]:port`), whether the socket accepts IPv4
    /// connections too (`!IPV6_V6ONLY`). Ignored for IPv4 or specific binds.
    pub(crate) dual_stack: bool,
}

impl OpenTcpListener {
    /// Whether this listener is bound to a wildcard address and therefore
    /// covers eligible addresses across up host interfaces.
    pub(crate) fn is_wildcard(self) -> bool {
        self.address.ip().to_canonical().is_unspecified()
    }

    /// Whether an already-normalized IP address falls within the address
    /// families this wildcard listener covers.
    pub(crate) fn covers_family(self, ip: IpAddr) -> bool {
        match self.address.ip().to_canonical() {
            IpAddr::V4(_) => ip.is_ipv4(),
            IpAddr::V6(_) => ip.is_ipv6() || self.dual_stack,
        }
    }
}

/// Why a direct-address scan failed to produce a new authoritative address set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DirectScanFailure {
    /// Enumerating OS network interfaces failed.
    ScanFailed { reason: String },
    /// Eligible direct addresses exceeded [`MAX_DIRECT_ADDRESSES`] (64).
    /// Offers are never silently truncated.
    Overflow { count: usize, limit: usize },
}

impl fmt::Display for DirectScanFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ScanFailed { reason } => write!(formatter, "{reason}"),
            Self::Overflow { count, limit } => write!(
                formatter,
                "this machine has {count} eligible direct addresses, exceeding the {limit}-address \
                 limit; bind serving.bindAddress to a specific address or omit automatic addresses \
                 with --no-addresses"
            ),
        }
    }
}

/// Live snapshot of the Serving TCP listener's direct addresses, staged for
/// Phase 1 live updates (`#507`), LAN discovery (`#1174`), and cutover (`#1177`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum DirectAddressSnapshot {
    /// The TCP listener is closed or failed to bind. No network scanning runs.
    #[default]
    Closed,
    /// The TCP listener is open, but no valid scan has succeeded for this
    /// listener yet (the initial scan failed or overflowed).
    OpenUnavailable {
        listener: SocketAddr,
        reason: DirectScanFailure,
    },
    /// The TCP listener is open with an authoritative sorted, deduplicated
    /// list of up to [`MAX_DIRECT_ADDRESSES`] (64) eligible direct addresses
    /// (possibly empty).
    ///
    /// When a subsequent refresh on the same listener fails or overflows, the
    /// last good `addresses` are retained and `last_error` records the failure.
    Open {
        listener: SocketAddr,
        addresses: Vec<SocketAddr>,
        last_error: Option<DirectScanFailure>,
    },
}

impl DirectAddressSnapshot {
    /// Staged full set of direct ways (up to [`MAX_DIRECT_ADDRESSES`] = 64),
    /// returning `Err` when the listener is open with no successful scan yet.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn staged_ways(&self) -> Result<Vec<Way>, DirectScanFailure> {
        match self {
            Self::Closed => Ok(Vec::new()),
            Self::OpenUnavailable { reason, .. } => Err(reason.clone()),
            Self::Open { addresses, .. } => {
                Ok(addresses.iter().copied().map(Way::Direct).collect())
            }
        }
    }

    /// Active pre-cutover direct `SocketAddr`s (capped at
    /// [`PRE_CUTOVER_DIRECT_WAY_LIMIT`], empty when closed or unavailable) for
    /// read-only client pushes and stale-invite detection.
    pub(crate) fn active_direct_addresses(&self) -> Vec<SocketAddr> {
        match self {
            Self::Closed | Self::OpenUnavailable { .. } => Vec::new(),
            Self::Open { addresses, .. } => addresses
                .iter()
                .take(PRE_CUTOVER_DIRECT_WAY_LIMIT)
                .copied()
                .collect(),
        }
    }

    /// Active pre-cutover direct ways shared consistently across `/serve`, CLI
    /// `shaman serve invite`, and pair-back delivery.
    ///
    /// Before the Phase 1 cutover (#1177) removes the floor-147 33-way
    /// pair-back limit, active offers cap at [`PRE_CUTOVER_DIRECT_WAY_LIMIT`]
    /// (16) while the staged snapshot holds up to [`MAX_DIRECT_ADDRESSES`] (64)
    /// and rejects `> 64` with [`DirectScanFailure::Overflow`].
    pub(crate) fn active_offered_ways(&self) -> Result<Vec<Way>, DirectScanFailure> {
        match self {
            Self::Closed => Ok(Vec::new()),
            Self::OpenUnavailable { reason, .. } => Err(reason.clone()),
            Self::Open { addresses, .. } => Ok(addresses
                .iter()
                .take(PRE_CUTOVER_DIRECT_WAY_LIMIT)
                .copied()
                .map(Way::Direct)
                .collect()),
        }
    }

    /// Current authoritative direct addresses, or `None` when closed or
    /// unavailable.
    pub(crate) fn addresses(&self) -> Option<&[SocketAddr]> {
        match self {
            Self::Open { addresses, .. } => Some(addresses),
            Self::Closed | Self::OpenUnavailable { .. } => None,
        }
    }
}

struct InFlightScan {
    generation: u64,
    seq: u64,
    task: JoinHandle<()>,
}

struct MonitorState {
    /// Monotonically incremented on every listener open, rebind, or close.
    generation: u64,
    /// Monotonically incremented on every scan started.
    scan_seq: u64,
    /// Actual open TCP listener, if any.
    open: Option<OpenTcpListener>,
    /// Last good scan for the current `generation` alone; cleared on rebind or
    /// close.
    last_good: Option<Vec<SocketAddr>>,
    /// Most recently published snapshot, always synchronized with `snapshot`
    /// while holding the state mutex.
    published: DirectAddressSnapshot,
    /// Periodic wildcard refresh task; `None` whenever closed or on a specific
    /// bind.
    poller: Option<JoinHandle<()>>,
    /// Currently running scan task, aborted on close, rebind, or newer scan.
    in_flight: Option<InFlightScan>,
    /// Callers waiting on the current generation's in-flight scan. Preserved
    /// when a newer scan supersedes an older scan within the same generation so
    /// every caller receives the fresh result; flushed immediately on close or
    /// rebind.
    waiters: Vec<tokio::sync::oneshot::Sender<DirectAddressSnapshot>>,
}

impl MonitorState {
    fn abort_tasks(&mut self) {
        if let Some(poller) = self.poller.take() {
            poller.abort();
        }
        if let Some(in_flight) = self.in_flight.take() {
            in_flight.task.abort();
        }
    }

    fn notify_waiters(&mut self, snapshot: &DirectAddressSnapshot) {
        for waiter in self.waiters.drain(..) {
            let _ = waiter.send(snapshot.clone());
        }
    }
}

/// Live direct-address monitor bound to the Serving TCP listener lifecycle.
///
/// Lock ordering: always acquire `state` before writing to `snapshot`
/// (`watch::Sender::send_if_modified`), and never acquire `state` while holding
/// a `watch::Ref`.
pub(crate) struct DirectAddressMonitor {
    scanner: Arc<dyn InterfaceScanner>,
    refresh_interval: Duration,
    policy: DirectAddressPolicy,
    state: StdMutex<MonitorState>,
    snapshot: watch::Sender<DirectAddressSnapshot>,
}

impl DirectAddressMonitor {
    /// Creates a closed monitor backed by `scanner`, refreshing open wildcard
    /// listeners every `refresh_interval` and filtering addresses with
    /// `policy`.
    pub(crate) fn new(
        scanner: Arc<dyn InterfaceScanner>,
        refresh_interval: Duration,
        policy: DirectAddressPolicy,
    ) -> Arc<Self> {
        Arc::new(Self {
            scanner,
            refresh_interval: refresh_interval.max(Duration::from_millis(1)),
            policy,
            state: StdMutex::new(MonitorState {
                generation: 0,
                scan_seq: 0,
                open: None,
                last_good: None,
                published: DirectAddressSnapshot::Closed,
                poller: None,
                in_flight: None,
                waiters: Vec::new(),
            }),
            snapshot: watch::Sender::new(DirectAddressSnapshot::Closed),
        })
    }

    /// Current snapshot without triggering a new scan.
    pub(crate) fn snapshot(&self) -> DirectAddressSnapshot {
        self.snapshot.borrow().clone()
    }

    /// Subscribes to live changes in the direct-address snapshot.
    pub(crate) fn subscribe(&self) -> watch::Receiver<DirectAddressSnapshot> {
        self.snapshot.subscribe()
    }

    /// Active pre-cutover direct ways from the current snapshot.
    pub(crate) fn active_offered_ways(&self) -> Result<Vec<Way>, DirectScanFailure> {
        self.snapshot.borrow().active_offered_ways()
    }

    /// Records that the Serving TCP listener opened or rebound to `open`,
    /// cancels any obsolete scan or poller from the previous listener, clears
    /// any previous listener's last good scan and published addresses, runs an
    /// immediate scan for the new listener, and starts periodic polling if
    /// `open` is a wildcard bind.
    ///
    /// Returns the new listener generation token so unexpected listener exit
    /// can close only if still at that generation.
    pub(crate) async fn listener_opened(self: &Arc<Self>, open: OpenTcpListener) -> u64 {
        let (generation, initial_scan) = {
            let mut state = self.lock_state();
            state.generation = state.generation.saturating_add(1);
            let generation = state.generation;
            state.abort_tasks();
            state.open = Some(open);
            state.last_good = None;

            if !open.is_wildcard() {
                // Specific binds are completely determined by the bound socket
                // address itself: no OS interface enumeration is needed.
                let addresses = select_specific_bind(open, self.policy);
                state.last_good = Some(addresses.clone());
                let next = DirectAddressSnapshot::Open {
                    listener: open.address,
                    addresses,
                    last_error: None,
                };
                self.publish_locked(&mut state, next.clone());
                state.notify_waiters(&next);
                return generation;
            }

            // Immediately clear any previous listener's addresses/port before
            // the new wildcard scan runs so a rebind never exposes stale data.
            let pending = DirectAddressSnapshot::OpenUnavailable {
                listener: open.address,
                reason: DirectScanFailure::ScanFailed {
                    reason: "direct address scan in progress".to_owned(),
                },
            };
            self.publish_locked(&mut state, pending.clone());
            // Wake any waiters from the previous listener generation so they do
            // not wait on a scan for the new listener.
            state.notify_waiters(&pending);
            let done_rx = self.start_wildcard_scan_locked(&mut state, generation, open);
            (generation, done_rx)
        };

        // Wait for the initial scan (or a superseding scan / close / rebind)
        // before starting the periodic timer.
        let _ = initial_scan.await;

        // Start periodic polling ONLY while a wildcard listener is still open
        // at this same generation.
        let mut state = self.lock_state();
        if state.generation == generation && state.open == Some(open) {
            let weak = Arc::downgrade(self);
            let interval = self.refresh_interval;
            let poller = tokio::spawn(async move {
                poll_wildcard_listener(weak, generation, open, interval).await;
            });
            state.poller = Some(poller);
        }
        generation
    }

    /// Records that the Serving TCP listener closed or failed to bind: cancels
    /// any active poller and in-flight scan immediately, clears cached state,
    /// and publishes [`DirectAddressSnapshot::Closed`].
    pub(crate) fn listener_closed(&self) {
        let mut state = self.lock_state();
        self.close_locked(&mut state);
    }

    /// Closes only if the monitor is still at `generation` (used when a
    /// listener accept task exits unexpectedly on its own).
    pub(crate) fn listener_closed_if_generation(&self, generation: u64) {
        let mut state = self.lock_state();
        if state.generation != generation {
            return;
        }
        self.close_locked(&mut state);
    }

    fn close_locked(&self, state: &mut MonitorState) {
        state.generation = state.generation.saturating_add(1);
        state.abort_tasks();
        state.open = None;
        state.last_good = None;
        let next = DirectAddressSnapshot::Closed;
        self.publish_locked(state, next.clone());
        state.notify_waiters(&next);
    }

    /// Triggers an immediate refresh if a TCP listener is currently open (e.g.
    /// on configuration change or invite issuance), cancelling any older
    /// in-flight scan. Performs zero network polling when the listener is
    /// closed.
    pub(crate) async fn refresh(self: &Arc<Self>) -> DirectAddressSnapshot {
        let current = {
            let state = self.lock_state();
            state.open.map(|open| (state.generation, open))
        };
        let Some((generation, open)) = current else {
            return DirectAddressSnapshot::Closed;
        };
        self.scan_for_generation(generation, open).await
    }

    async fn scan_for_generation(
        self: &Arc<Self>,
        generation: u64,
        open: OpenTcpListener,
    ) -> DirectAddressSnapshot {
        // Specific binds are completely determined by the bound socket address
        // itself: no OS interface enumeration is needed or performed.
        if !open.is_wildcard() {
            let addresses = select_specific_bind(open, self.policy);
            let mut state = self.lock_state();
            if state.generation != generation || state.open != Some(open) {
                return state.published.clone();
            }
            state.last_good = Some(addresses.clone());
            let next = DirectAddressSnapshot::Open {
                listener: open.address,
                addresses,
                last_error: None,
            };
            self.publish_locked(&mut state, next.clone());
            state.notify_waiters(&next);
            return next;
        }

        let done_rx = {
            let mut state = self.lock_state();
            if state.generation != generation || state.open != Some(open) {
                return state.published.clone();
            }
            self.start_wildcard_scan_locked(&mut state, generation, open)
        };

        // Wait for this scan (or a superseding scan on the same generation) to
        // commit, or for a close/rebind to flush waiters immediately.
        match done_rx.await {
            Ok(snapshot) => snapshot,
            Err(_) => self.snapshot(),
        }
    }

    fn start_wildcard_scan_locked(
        self: &Arc<Self>,
        state: &mut MonitorState,
        generation: u64,
        open: OpenTcpListener,
    ) -> tokio::sync::oneshot::Receiver<DirectAddressSnapshot> {
        if let Some(previous) = state.in_flight.take() {
            previous.task.abort();
        }
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        // Keep any existing waiters from the same generation so a caller whose
        // scan was superseded receives the superseding scan's fresh result.
        state.waiters.push(done_tx);
        state.scan_seq = state.scan_seq.saturating_add(1);
        let seq = state.scan_seq;
        let monitor = Arc::clone(self);
        let scan_future = self.scanner.scan();
        let task = tokio::spawn(async move {
            let raw = scan_future.await;
            monitor.commit_wildcard_scan(generation, seq, open, raw);
        });
        state.in_flight = Some(InFlightScan {
            generation,
            seq,
            task,
        });
        done_rx
    }

    fn commit_wildcard_scan(
        &self,
        generation: u64,
        seq: u64,
        open: OpenTcpListener,
        raw: std::io::Result<Vec<InterfaceAddress>>,
    ) {
        let evaluated = evaluate_wildcard_interfaces(open, raw, self.policy);
        let mut state = self.lock_state();
        // Clear in-flight handle if it still points to this scan.
        if state
            .in_flight
            .as_ref()
            .is_some_and(|flight| flight.generation == generation && flight.seq == seq)
        {
            state.in_flight = None;
        }
        // Reject obsolete scans from a superseded listener generation or an
        // older scan sequence.
        if state.generation != generation || state.scan_seq != seq || state.open != Some(open) {
            return;
        }
        let next = match evaluated {
            Ok(addresses) => {
                state.last_good = Some(addresses.clone());
                DirectAddressSnapshot::Open {
                    listener: open.address,
                    addresses,
                    last_error: None,
                }
            }
            Err(failure) => match state.last_good.clone() {
                Some(last_good) => DirectAddressSnapshot::Open {
                    listener: open.address,
                    addresses: last_good,
                    last_error: Some(failure),
                },
                None => DirectAddressSnapshot::OpenUnavailable {
                    listener: open.address,
                    reason: failure,
                },
            },
        };
        self.publish_locked(&mut state, next.clone());
        state.notify_waiters(&next);
    }

    fn publish_locked(&self, state: &mut MonitorState, next: DirectAddressSnapshot) {
        state.published = next.clone();
        self.snapshot.send_if_modified(|current| {
            if *current == next {
                false
            } else {
                *current = next;
                true
            }
        });
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, MonitorState> {
        self.state
            .lock()
            .expect("direct address monitor state lock is not poisoned")
    }
}

impl Drop for DirectAddressMonitor {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .expect("direct address monitor state lock is not poisoned");
        state.abort_tasks();
        state.waiters.clear();
    }
}

async fn poll_wildcard_listener(
    weak: Weak<DirectAddressMonitor>,
    generation: u64,
    open: OpenTcpListener,
    interval: Duration,
) {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick fires immediately; the open scan already ran before
    // spawning this task.
    ticker.tick().await;
    loop {
        ticker.tick().await;
        let Some(monitor) = weak.upgrade() else {
            break;
        };
        let still_current = {
            let state = monitor.lock_state();
            state.generation == generation && state.open == Some(open)
        };
        if !still_current {
            break;
        }
        let _ = monitor.scan_for_generation(generation, open).await;
    }
}

/// Evaluates a specific (non-wildcard) TCP listener bind against `policy`.
fn select_specific_bind(open: OpenTcpListener, policy: DirectAddressPolicy) -> Vec<SocketAddr> {
    // `normalize_socket_addr` rejects port 0, ineligible IPs (such as
    // link-local or loopback under `STANDARD`), and any IPv6 socket address
    // carrying a non-zero interface scope.
    match policy.normalize_socket_addr(open.address) {
        Ok(normalized) => vec![normalized],
        Err(_) => Vec::new(),
    }
}

/// Evaluates one wildcard OS interface scan for `open` under `policy`:
/// filters operationally up interfaces, normalizes mapped IPv4, enforces family
/// coverage and direct-address eligibility, strips any scope/flowinfo, sorts
/// and deduplicates, and rejects `> MAX_DIRECT_ADDRESSES` (64) without
/// truncating.
fn evaluate_wildcard_interfaces(
    open: OpenTcpListener,
    raw: std::io::Result<Vec<InterfaceAddress>>,
    policy: DirectAddressPolicy,
) -> Result<Vec<SocketAddr>, DirectScanFailure> {
    let interfaces = raw.map_err(|error| DirectScanFailure::ScanFailed {
        reason: error.to_string(),
    })?;
    let port = open.address.port();
    if port == 0 {
        return Ok(Vec::new());
    }
    let mut addresses = Vec::new();
    for interface in interfaces {
        if !interface.is_up {
            continue;
        }
        let Ok(ip) = policy.normalize_ip(interface.ip) else {
            continue;
        };
        if !open.covers_family(ip) {
            continue;
        }
        // Construct without interface scope or flowinfo: never export a scope.
        let socket = match ip {
            IpAddr::V4(v4) => SocketAddr::V4(std::net::SocketAddrV4::new(v4, port)),
            IpAddr::V6(v6) => SocketAddr::V6(std::net::SocketAddrV6::new(v6, port, 0, 0)),
        };
        addresses.push(socket);
    }
    addresses.sort_unstable();
    addresses.dedup();
    if addresses.len() > MAX_DIRECT_ADDRESSES {
        return Err(DirectScanFailure::Overflow {
            count: addresses.len(),
            limit: MAX_DIRECT_ADDRESSES,
        });
    }
    Ok(addresses)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6},
        sync::atomic::{AtomicUsize, Ordering},
    };

    use tokio::sync::{Notify, oneshot};

    use super::*;

    fn iface(name: &str, ip: &str, is_up: bool, scope_id: Option<u32>) -> InterfaceAddress {
        InterfaceAddress {
            name: name.to_owned(),
            ip: ip.parse().unwrap(),
            is_up,
            scope_id,
        }
    }

    struct ScriptedScanner {
        calls: AtomicUsize,
        results: StdMutex<VecDeque<std::io::Result<Vec<InterfaceAddress>>>>,
        fallback: StdMutex<std::io::Result<Vec<InterfaceAddress>>>,
    }

    impl ScriptedScanner {
        fn new(results: Vec<std::io::Result<Vec<InterfaceAddress>>>) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                results: StdMutex::new(results.into()),
                fallback: StdMutex::new(Ok(Vec::new())),
            })
        }

        fn with_fallback(
            self: Arc<Self>,
            fallback: std::io::Result<Vec<InterfaceAddress>>,
        ) -> Arc<Self> {
            *self.fallback.lock().unwrap() = fallback;
            self
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::Acquire)
        }
    }

    impl InterfaceScanner for ScriptedScanner {
        fn scan(
            &self,
        ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<InterfaceAddress>>> + Send + 'static>>
        {
            self.calls.fetch_add(1, Ordering::AcqRel);
            let next = self.results.lock().unwrap().pop_front().unwrap_or_else(|| {
                let guard = self.fallback.lock().unwrap();
                match &*guard {
                    Ok(list) => Ok(list.clone()),
                    Err(err) => Err(std::io::Error::new(err.kind(), err.to_string())),
                }
            });
            Box::pin(async move { next })
        }
    }

    type ScanResult = std::io::Result<Vec<InterfaceAddress>>;
    type ScanGate = (Arc<Notify>, oneshot::Receiver<ScanResult>);

    struct GatedScanner {
        started: AtomicUsize,
        dropped: Arc<AtomicUsize>,
        gates: StdMutex<VecDeque<ScanGate>>,
    }

    impl GatedScanner {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                started: AtomicUsize::new(0),
                dropped: Arc::new(AtomicUsize::new(0)),
                gates: StdMutex::new(VecDeque::new()),
            })
        }

        fn push_gate(
            &self,
        ) -> (
            Arc<Notify>,
            oneshot::Sender<std::io::Result<Vec<InterfaceAddress>>>,
        ) {
            let entered = Arc::new(Notify::new());
            let (tx, rx) = oneshot::channel();
            self.gates
                .lock()
                .unwrap()
                .push_back((Arc::clone(&entered), rx));
            (entered, tx)
        }
    }

    struct DropCounter {
        dropped: Arc<AtomicUsize>,
        completed: bool,
    }

    impl Drop for DropCounter {
        fn drop(&mut self) {
            if !self.completed {
                self.dropped.fetch_add(1, Ordering::AcqRel);
            }
        }
    }

    impl InterfaceScanner for GatedScanner {
        fn scan(
            &self,
        ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<InterfaceAddress>>> + Send + 'static>>
        {
            self.started.fetch_add(1, Ordering::AcqRel);
            let gate = self
                .gates
                .lock()
                .unwrap()
                .pop_front()
                .expect("test queued a gate for every scan");
            let dropped = Arc::clone(&self.dropped);
            Box::pin(async move {
                let mut guard = DropCounter {
                    dropped,
                    completed: false,
                };
                gate.0.notify_one();
                let res = gate
                    .1
                    .await
                    .unwrap_or_else(|_| Err(std::io::Error::other("gate sender dropped")));
                guard.completed = true;
                res
            })
        }
    }

    #[tokio::test]
    async fn wildcard_family_coverage_normalizes_mapped_ipv4_and_excludes_ineligible_and_down() {
        let interfaces = vec![
            // Eligible: LAN, VPN, ULA, global, mapped IPv4 (duplicates 192.168.1.20)
            iface("en0", "192.168.1.20", true, Some(4)),
            iface("en0", "::ffff:192.168.1.20", true, Some(4)),
            iface("utun4", "100.64.0.7", true, Some(9)),
            iface("utun4", "fd7a:115c:a1e0::1234:5678", true, Some(9)),
            iface("en0", "2001:db8::1", true, Some(4)),
            iface("en1", "::ffff:10.0.0.8", true, Some(5)),
            // Down interface: must be excluded
            iface("en2", "192.168.99.5", false, Some(6)),
            iface("en2", "2001:db8::99", false, Some(6)),
            // Ineligible: link-local v4 & v6, loopback, unspecified, multicast, broadcast
            iface("en0", "169.254.1.2", true, Some(4)),
            iface("en0", "fe80::1", true, Some(4)),
            iface("lo0", "127.0.0.1", true, Some(1)),
            iface("lo0", "::1", true, Some(1)),
            iface("en0", "0.0.0.0", true, Some(4)),
            iface("en0", "::", true, Some(4)),
            iface("en0", "224.0.0.1", true, Some(4)),
            iface("en0", "ff02::1", true, Some(4)),
            iface("en0", "255.255.255.255", true, Some(4)),
        ];

        // 1. IPv4 wildcard -> IPv4 only (sorted, deduplicated, mapped IPv4 normalized).
        let scanner = ScriptedScanner::new(vec![Ok(interfaces.clone())]);
        let monitor = DirectAddressMonitor::new(
            scanner,
            Duration::from_secs(60),
            DirectAddressPolicy::STANDARD,
        );
        monitor
            .listener_opened(OpenTcpListener {
                address: "0.0.0.0:7777".parse().unwrap(),
                dual_stack: false,
            })
            .await;
        assert_eq!(
            monitor.snapshot(),
            DirectAddressSnapshot::Open {
                listener: "0.0.0.0:7777".parse().unwrap(),
                addresses: vec![
                    "10.0.0.8:7777".parse().unwrap(),
                    "100.64.0.7:7777".parse().unwrap(),
                    "192.168.1.20:7777".parse().unwrap(),
                ],
                last_error: None,
            }
        );

        // 2. Dual-stack IPv6 wildcard (`[::]:port`, dual_stack = true) -> both IPv4 & IPv6, zero scope_id.
        let scanner = ScriptedScanner::new(vec![Ok(interfaces.clone())]);
        let monitor = DirectAddressMonitor::new(
            scanner,
            Duration::from_secs(60),
            DirectAddressPolicy::STANDARD,
        );
        monitor
            .listener_opened(OpenTcpListener {
                address: "[::]:8443".parse().unwrap(),
                dual_stack: true,
            })
            .await;
        let expected_dual = vec![
            "10.0.0.8:8443".parse().unwrap(),
            "100.64.0.7:8443".parse().unwrap(),
            "192.168.1.20:8443".parse().unwrap(),
            "[2001:db8::1]:8443".parse().unwrap(),
            "[fd7a:115c:a1e0::1234:5678]:8443".parse().unwrap(),
        ];
        assert_eq!(
            monitor.snapshot(),
            DirectAddressSnapshot::Open {
                listener: "[::]:8443".parse().unwrap(),
                addresses: expected_dual.clone(),
                last_error: None,
            }
        );
        for addr in expected_dual {
            if let SocketAddr::V6(v6) = addr {
                assert_eq!(v6.scope_id(), 0, "never export interface scope");
                assert_eq!(v6.flowinfo(), 0);
            }
        }

        // 3. IPv6-only wildcard (`[::]:port`, dual_stack = false) -> IPv6 only.
        let scanner = ScriptedScanner::new(vec![Ok(interfaces)]);
        let monitor = DirectAddressMonitor::new(
            scanner,
            Duration::from_secs(60),
            DirectAddressPolicy::STANDARD,
        );
        monitor
            .listener_opened(OpenTcpListener {
                address: "[::]:9000".parse().unwrap(),
                dual_stack: false,
            })
            .await;
        assert_eq!(
            monitor.snapshot(),
            DirectAddressSnapshot::Open {
                listener: "[::]:9000".parse().unwrap(),
                addresses: vec![
                    "[2001:db8::1]:9000".parse().unwrap(),
                    "[fd7a:115c:a1e0::1234:5678]:9000".parse().unwrap(),
                ],
                last_error: None,
            }
        );
    }

    #[tokio::test]
    async fn specific_binds_offer_only_that_eligible_address_without_scanning_interfaces() {
        let scanner = ScriptedScanner::new(vec![Ok(vec![iface("en0", "10.0.0.99", true, None)])]);
        let monitor = DirectAddressMonitor::new(
            scanner.clone(),
            Duration::from_millis(10),
            DirectAddressPolicy::STANDARD,
        );

        // Eligible specific IPv4 bind.
        monitor
            .listener_opened(OpenTcpListener {
                address: "192.168.1.20:7777".parse().unwrap(),
                dual_stack: false,
            })
            .await;
        assert_eq!(
            monitor.snapshot(),
            DirectAddressSnapshot::Open {
                listener: "192.168.1.20:7777".parse().unwrap(),
                addresses: vec!["192.168.1.20:7777".parse().unwrap()],
                last_error: None,
            }
        );
        assert_eq!(
            scanner.calls(),
            0,
            "specific bind must not scan OS interfaces"
        );

        // Specific mapped IPv4 bind normalizes to IPv4.
        monitor
            .listener_opened(OpenTcpListener {
                address: "[::ffff:192.168.1.20]:7777".parse().unwrap(),
                dual_stack: true,
            })
            .await;
        assert_eq!(
            monitor.snapshot().addresses(),
            Some(&["192.168.1.20:7777".parse().unwrap()][..])
        );

        // Specific loopback bind offers nothing under production policy.
        monitor
            .listener_opened(OpenTcpListener {
                address: "127.0.0.1:7777".parse().unwrap(),
                dual_stack: false,
            })
            .await;
        assert_eq!(monitor.snapshot().addresses(), Some(&[][..]));

        // Specific link-local binds (v4 & v6) offer nothing.
        for ineligible in ["169.254.1.2:7777", "[fe80::1]:7777"] {
            monitor
                .listener_opened(OpenTcpListener {
                    address: ineligible.parse().unwrap(),
                    dual_stack: false,
                })
                .await;
            assert_eq!(monitor.snapshot().addresses(), Some(&[][..]));
        }
        assert_eq!(scanner.calls(), 0);

        // Test-only `ALLOWING_LOOPBACK` admits a specific loopback bind.
        let loopback_monitor = DirectAddressMonitor::new(
            scanner.clone(),
            Duration::from_secs(60),
            DirectAddressPolicy::ALLOWING_LOOPBACK,
        );
        loopback_monitor
            .listener_opened(OpenTcpListener {
                address: "127.0.0.1:7777".parse().unwrap(),
                dual_stack: false,
            })
            .await;
        assert_eq!(
            loopback_monitor.snapshot().addresses(),
            Some(&["127.0.0.1:7777".parse().unwrap()][..])
        );
        assert_eq!(scanner.calls(), 0);
    }

    #[tokio::test]
    async fn link_local_only_last_good_scan_versus_empty_first_scan_unavailable_and_rebind() {
        let scanner = ScriptedScanner::new(vec![
            // 1. First scan fails -> OpenUnavailable.
            Err(std::io::Error::other("netlink unavailable")),
            // 2. Second scan succeeds -> Open with one address.
            Ok(vec![iface("en0", "192.168.1.20", true, Some(1))]),
            // 3. Transient error -> retains last good scan on same listener!
            Err(std::io::Error::other("transient scan error")),
            // 4. Link-local-only scan -> authoritative empty list withdraws automatic IPs!
            Ok(vec![
                iface("en0", "fe80::1", true, Some(1)),
                iface("en0", "169.254.4.5", true, Some(1)),
            ]),
            // 5. Interface comes back up with a new address.
            Ok(vec![iface("en0", "10.0.0.5", true, Some(1))]),
            // 6. Rebind to a new port where the first scan fails -> OpenUnavailable
            //    (must NOT leak old listener's last good addresses!).
            Err(std::io::Error::other("first scan after rebind failed")),
        ]);
        let monitor = DirectAddressMonitor::new(
            scanner.clone(),
            Duration::from_secs(60),
            DirectAddressPolicy::STANDARD,
        );
        let listener_a = OpenTcpListener {
            address: "[::]:7001".parse().unwrap(),
            dual_stack: true,
        };

        // 1. First scan unavailable.
        monitor.listener_opened(listener_a).await;
        assert_eq!(
            monitor.snapshot(),
            DirectAddressSnapshot::OpenUnavailable {
                listener: listener_a.address,
                reason: DirectScanFailure::ScanFailed {
                    reason: "netlink unavailable".to_owned(),
                },
            }
        );
        assert!(monitor.active_offered_ways().is_err());

        // 2. Good scan lands.
        let snap = monitor.refresh().await;
        assert_eq!(
            snap,
            DirectAddressSnapshot::Open {
                listener: listener_a.address,
                addresses: vec!["192.168.1.20:7001".parse().unwrap()],
                last_error: None,
            }
        );

        // 3. Transient error retains last good scan for the same listener.
        let snap = monitor.refresh().await;
        assert_eq!(
            snap,
            DirectAddressSnapshot::Open {
                listener: listener_a.address,
                addresses: vec!["192.168.1.20:7001".parse().unwrap()],
                last_error: Some(DirectScanFailure::ScanFailed {
                    reason: "transient scan error".to_owned(),
                }),
            }
        );

        // 4. Link-local-only scan is authoritative empty and withdraws automatic IPs.
        let snap = monitor.refresh().await;
        assert_eq!(
            snap,
            DirectAddressSnapshot::Open {
                listener: listener_a.address,
                addresses: Vec::new(),
                last_error: None,
            }
        );

        // 5. Interface comes back up.
        let snap = monitor.refresh().await;
        assert_eq!(
            snap.addresses(),
            Some(&["10.0.0.5:7001".parse().unwrap()][..])
        );

        // 6. Rebind clears previous listener's last good scan; initial error => OpenUnavailable.
        let listener_b = OpenTcpListener {
            address: "[::]:7002".parse().unwrap(),
            dual_stack: true,
        };
        monitor.listener_opened(listener_b).await;
        assert_eq!(
            monitor.snapshot(),
            DirectAddressSnapshot::OpenUnavailable {
                listener: listener_b.address,
                reason: DirectScanFailure::ScanFailed {
                    reason: "first scan after rebind failed".to_owned(),
                },
            }
        );
    }

    #[tokio::test]
    async fn overflow_at_65_ips_rejects_without_truncating_and_retains_last_good_scan() {
        let make_ips = |count: usize| -> Vec<InterfaceAddress> {
            (0..count)
                .map(|i| {
                    let third = u8::try_from(i / 250).unwrap();
                    let fourth = u8::try_from((i % 250) + 1).unwrap();
                    InterfaceAddress {
                        name: format!("eth{i}"),
                        ip: IpAddr::V4(Ipv4Addr::new(10, 1, third, fourth)),
                        is_up: true,
                        scope_id: None,
                    }
                })
                .collect()
        };

        // First scan overflow (65 IPs) -> OpenUnavailable with Overflow (never truncated!).
        let scanner = ScriptedScanner::new(vec![
            Ok(make_ips(MAX_DIRECT_ADDRESSES + 1)),
            Ok(make_ips(MAX_DIRECT_ADDRESSES)),
            Ok(make_ips(MAX_DIRECT_ADDRESSES + 2)),
        ]);
        let monitor = DirectAddressMonitor::new(
            scanner,
            Duration::from_secs(60),
            DirectAddressPolicy::STANDARD,
        );
        let listener = OpenTcpListener {
            address: "0.0.0.0:7777".parse().unwrap(),
            dual_stack: false,
        };

        monitor.listener_opened(listener).await;
        assert_eq!(
            monitor.snapshot(),
            DirectAddressSnapshot::OpenUnavailable {
                listener: listener.address,
                reason: DirectScanFailure::Overflow {
                    count: MAX_DIRECT_ADDRESSES + 1,
                    limit: MAX_DIRECT_ADDRESSES,
                },
            }
        );
        assert!(monitor.snapshot().staged_ways().is_err());

        // Exactly 64 IPs succeeds in full in the staged snapshot while active pre-cutover
        // offers stay bounded until #1177 cutover.
        let snap = monitor.refresh().await;
        let staged = snap.staged_ways().expect("64 IPs fit staged bound");
        assert_eq!(staged.len(), MAX_DIRECT_ADDRESSES);
        let active = snap.active_offered_ways().expect("active ways succeed");
        assert_eq!(active.len(), PRE_CUTOVER_DIRECT_WAY_LIMIT);
        assert_eq!(&active[..], &staged[..PRE_CUTOVER_DIRECT_WAY_LIMIT]);

        // Overflow after a good scan retains the 64-IP last good set with last_error = Overflow.
        let snap = monitor.refresh().await;
        match snap {
            DirectAddressSnapshot::Open {
                addresses,
                last_error,
                ..
            } => {
                assert_eq!(addresses.len(), MAX_DIRECT_ADDRESSES);
                assert_eq!(
                    last_error,
                    Some(DirectScanFailure::Overflow {
                        count: MAX_DIRECT_ADDRESSES + 2,
                        limit: MAX_DIRECT_ADDRESSES,
                    })
                );
            }
            other => panic!("expected last good Open snapshot, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn periodic_refresh_runs_only_while_open_and_stops_when_closed() {
        let scanner = ScriptedScanner::new(vec![
            Ok(vec![iface("en0", "192.168.1.10", true, None)]),
            Ok(vec![iface("en0", "192.168.1.20", true, None)]),
        ])
        .with_fallback(Ok(vec![iface("en0", "192.168.1.20", true, None)]));

        let monitor = DirectAddressMonitor::new(
            scanner.clone(),
            Duration::from_millis(15),
            DirectAddressPolicy::STANDARD,
        );
        let mut updates = monitor.subscribe();

        // While closed: zero polling, even after multiple intervals and explicit refresh().
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(monitor.refresh().await, DirectAddressSnapshot::Closed);
        assert_eq!(
            scanner.calls(),
            0,
            "no network polling while listener closed"
        );

        // Opening scans immediately, then refreshes on the injected interval.
        monitor
            .listener_opened(OpenTcpListener {
                address: "0.0.0.0:7777".parse().unwrap(),
                dual_stack: false,
            })
            .await;
        assert_eq!(
            monitor.snapshot().addresses(),
            Some(&["192.168.1.10:7777".parse().unwrap()][..])
        );
        let changed = tokio::time::timeout(
            Duration::from_secs(2),
            updates.wait_for(|snap| {
                snap.addresses() == Some(&["192.168.1.20:7777".parse().unwrap()][..])
            }),
        )
        .await
        .map(|res| res.is_ok());
        assert_eq!(
            changed,
            Ok(true),
            "periodic scan published interface change"
        );

        // Closing stops polling immediately.
        monitor.listener_closed();
        assert_eq!(monitor.snapshot(), DirectAddressSnapshot::Closed);
        let calls_at_close = scanner.calls();
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            scanner.calls(),
            calls_at_close,
            "zero scans after listener closed"
        );
    }

    #[tokio::test]
    async fn cancels_obsolete_scans_on_rebind_and_close() {
        let scanner = GatedScanner::new();
        let monitor = DirectAddressMonitor::new(
            scanner.clone(),
            Duration::from_secs(60),
            DirectAddressPolicy::STANDARD,
        );

        // Start open scan on listener A, pause inside scanner.
        let (entered_a, release_a) = scanner.push_gate();
        let monitor_a = Arc::clone(&monitor);
        let open_a = tokio::spawn(async move {
            monitor_a
                .listener_opened(OpenTcpListener {
                    address: "0.0.0.0:7001".parse().unwrap(),
                    dual_stack: false,
                })
                .await
        });
        entered_a.notified().await;

        // Rebind to listener B while scan A is still in flight: scan A must be cancelled.
        let (entered_b, release_b) = scanner.push_gate();
        let monitor_b = Arc::clone(&monitor);
        let open_b = tokio::spawn(async move {
            monitor_b
                .listener_opened(OpenTcpListener {
                    address: "0.0.0.0:7002".parse().unwrap(),
                    dual_stack: false,
                })
                .await
        });
        entered_b.notified().await;

        // Scan A's future must have been dropped (cancelled), and releasing it does nothing.
        assert_eq!(
            scanner.dropped.load(Ordering::Acquire),
            1,
            "obsolete scan from old listener must be cancelled"
        );
        let _ = release_a.send(Ok(vec![iface("en0", "192.168.1.1", true, None)]));
        let _ = open_a.await;

        release_b
            .send(Ok(vec![iface("en0", "10.0.0.2", true, None)]))
            .unwrap();
        let _ = open_b.await;
        assert_eq!(
            monitor.snapshot(),
            DirectAddressSnapshot::Open {
                listener: "0.0.0.0:7002".parse().unwrap(),
                addresses: vec!["10.0.0.2:7002".parse().unwrap()],
                last_error: None,
            }
        );

        // Start a refresh scan, then close the listener before it finishes.
        let (entered_c, _release_c) = scanner.push_gate();
        let monitor_c = Arc::clone(&monitor);
        let refresh_c = tokio::spawn(async move { monitor_c.refresh().await });
        entered_c.notified().await;

        monitor.listener_closed();
        let _ = refresh_c.await;
        assert_eq!(monitor.snapshot(), DirectAddressSnapshot::Closed);
        assert_eq!(
            scanner.dropped.load(Ordering::Acquire),
            2,
            "in-flight scan must be cancelled on listener close"
        );
    }

    #[tokio::test]
    async fn specific_ipv6_scoped_bind_is_never_exported_and_port_zero_uses_bound_port() {
        let scanner =
            ScriptedScanner::new(vec![Ok(vec![iface("en0", "192.168.1.20", true, None)])]);
        let monitor = DirectAddressMonitor::new(
            scanner.clone(),
            Duration::from_secs(60),
            DirectAddressPolicy::STANDARD,
        );

        // Scoped IPv6 specific bind -> excluded (never export interface scope).
        monitor
            .listener_opened(OpenTcpListener {
                address: SocketAddr::V6(SocketAddrV6::new(
                    Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 1),
                    7777,
                    0,
                    3,
                )),
                dual_stack: false,
            })
            .await;
        assert_eq!(monitor.snapshot().addresses(), Some(&[][..]));

        // Real OS ephemeral port (port 0 request -> actual nonzero bound port).
        let tcp = tokio::net::TcpListener::bind(SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::LOCALHOST,
            0,
        )))
        .await
        .unwrap();
        let bound_port = tcp.local_addr().unwrap().port();
        assert_ne!(bound_port, 0);
        monitor
            .listener_opened(OpenTcpListener {
                address: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, bound_port)),
                dual_stack: false,
            })
            .await;
        assert_eq!(
            monitor.snapshot().addresses(),
            Some(
                &[SocketAddr::V4(SocketAddrV4::new(
                    Ipv4Addr::new(192, 168, 1, 20),
                    bound_port
                ))][..]
            )
        );
    }

    #[tokio::test]
    async fn late_scan_commit_after_listener_close_cannot_overwrite_closed() {
        let scanner = GatedScanner::new();
        let monitor = DirectAddressMonitor::new(
            scanner.clone(),
            Duration::from_secs(60),
            DirectAddressPolicy::STANDARD,
        );
        let open = OpenTcpListener {
            address: "0.0.0.0:7001".parse().unwrap(),
            dual_stack: false,
        };

        let (entered, _release) = scanner.push_gate();
        let monitor_open = Arc::clone(&monitor);
        let open_task = tokio::spawn(async move { monitor_open.listener_opened(open).await });
        entered.notified().await;

        let (generation, seq) = {
            let state = monitor.lock_state();
            (state.generation, state.scan_seq)
        };

        // Close the listener while the scan is in flight.
        monitor.listener_closed();
        let _ = open_task.await;
        assert_eq!(monitor.snapshot(), DirectAddressSnapshot::Closed);

        // Even if the scan's commit runs after close (e.g. a late race before
        // abort takes effect), publishing under the state lock guarantees it
        // cannot overwrite `Closed`.
        monitor.commit_wildcard_scan(
            generation,
            seq,
            open,
            Ok(vec![iface("en0", "192.168.1.20", true, None)]),
        );
        assert_eq!(monitor.snapshot(), DirectAddressSnapshot::Closed);
    }

    #[tokio::test]
    async fn concurrent_refresh_superseding_in_flight_scan_returns_fresh_result_to_both_callers() {
        let scanner = GatedScanner::new();
        let monitor = DirectAddressMonitor::new(
            scanner.clone(),
            Duration::from_secs(60),
            DirectAddressPolicy::STANDARD,
        );
        let open = OpenTcpListener {
            address: "0.0.0.0:7777".parse().unwrap(),
            dual_stack: false,
        };

        // Initial open populates an old address.
        let (entered_init, release_init) = scanner.push_gate();
        let monitor_init = Arc::clone(&monitor);
        let init_task = tokio::spawn(async move { monitor_init.listener_opened(open).await });
        entered_init.notified().await;
        release_init
            .send(Ok(vec![iface("en0", "192.168.1.10", true, None)]))
            .unwrap();
        let _ = init_task.await;
        assert_eq!(
            monitor.snapshot().addresses(),
            Some(&["192.168.1.10:7777".parse().unwrap()][..])
        );

        // Caller 1 starts a refresh scan and pauses in flight.
        let (entered_1, release_1) = scanner.push_gate();
        let monitor_1 = Arc::clone(&monitor);
        let refresh_1 = tokio::spawn(async move { monitor_1.refresh().await });
        entered_1.notified().await;

        // Caller 2 starts a superseding refresh on the same generation.
        let (entered_2, release_2) = scanner.push_gate();
        let monitor_2 = Arc::clone(&monitor);
        let refresh_2 = tokio::spawn(async move { monitor_2.refresh().await });
        entered_2.notified().await;

        assert_eq!(
            scanner.dropped.load(Ordering::Acquire),
            1,
            "superseding same-generation scan must abort the older scan"
        );
        // Releasing the cancelled scan does nothing.
        let _ = release_1.send(Ok(vec![iface("en0", "192.168.1.99", true, None)]));

        // Complete the superseding scan with the fresh address.
        release_2
            .send(Ok(vec![iface("en0", "10.0.0.42", true, None)]))
            .unwrap();

        let expected = DirectAddressSnapshot::Open {
            listener: open.address,
            addresses: vec!["10.0.0.42:7777".parse().unwrap()],
            last_error: None,
        };
        let (res_1, res_2) = tokio::join!(refresh_1, refresh_2);
        assert_eq!(
            res_1.unwrap(),
            expected,
            "superseded caller must receive the superseding scan's fresh result, not stale data"
        );
        assert_eq!(res_2.unwrap(), expected);
        assert_eq!(monitor.snapshot(), expected);
    }

    #[tokio::test]
    async fn rebind_clears_previous_listener_addresses_while_new_scan_is_in_flight() {
        let scanner = GatedScanner::new();
        let monitor = DirectAddressMonitor::new(
            scanner.clone(),
            Duration::from_secs(60),
            DirectAddressPolicy::STANDARD,
        );

        // Open listener A on port 7001 and finish its scan.
        let (entered_a, release_a) = scanner.push_gate();
        let monitor_a = Arc::clone(&monitor);
        let open_a = tokio::spawn(async move {
            monitor_a
                .listener_opened(OpenTcpListener {
                    address: "0.0.0.0:7001".parse().unwrap(),
                    dual_stack: false,
                })
                .await
        });
        entered_a.notified().await;
        release_a
            .send(Ok(vec![iface("en0", "192.168.1.10", true, None)]))
            .unwrap();
        let _ = open_a.await;
        assert_eq!(
            monitor.snapshot().addresses(),
            Some(&["192.168.1.10:7001".parse().unwrap()][..])
        );

        // Rebind to listener B on port 7002 and pause while B's initial scan is
        // still in flight.
        let (entered_b, release_b) = scanner.push_gate();
        let monitor_b = Arc::clone(&monitor);
        let open_b = tokio::spawn(async move {
            monitor_b
                .listener_opened(OpenTcpListener {
                    address: "0.0.0.0:7002".parse().unwrap(),
                    dual_stack: false,
                })
                .await
        });
        entered_b.notified().await;

        // While B's scan is still in flight, snapshot must NEVER expose A's
        // port or addresses!
        assert!(
            matches!(
                monitor.snapshot(),
                DirectAddressSnapshot::OpenUnavailable { listener, .. }
                    if listener == "0.0.0.0:7002".parse::<SocketAddr>().unwrap()
            ),
            "rebind must clear previous listener's addresses immediately, got {:?}",
            monitor.snapshot()
        );
        assert!(monitor.active_offered_ways().is_err());

        // Complete B's scan and verify B's addresses publish cleanly.
        release_b
            .send(Ok(vec![iface("en0", "10.0.0.20", true, None)]))
            .unwrap();
        let _ = open_b.await;
        assert_eq!(
            monitor.snapshot(),
            DirectAddressSnapshot::Open {
                listener: "0.0.0.0:7002".parse().unwrap(),
                addresses: vec!["10.0.0.20:7002".parse().unwrap()],
                last_error: None,
            }
        );
    }
}
