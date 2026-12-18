//! Whether each Remote answers, as the core reads it: Unreachable once every
//! way to it has failed once, or once it has gone unanswered for a while as
//! it is reached anew, and answering again as soon as anything asked of it
//! is answered. Until then it holds its last reading, so nothing ever says
//! "reconnecting".
//!
//! Every reader and every act of a Remote asks over one transport, which
//! notes what each request found. A Remote is reached anew as the core
//! begins to follow it, as its catalog stream drops, and on the check the
//! core makes when the app comes to the front or the network path changes:
//! then each connection it holds is asked something cheap, what answers is
//! kept and the rest given up, and every reader is told to try now, so it
//! redials at once and its stream resumes by a fresh snapshot.
//!
//! With no network path at all nothing is dialled, and every Remote reads
//! Unreachable until a path is back.

use std::{
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use shaman_client::{PairingTransport, Transport, TransportResponse, TryNow};
use shaman_pairing::{ConnectionsChecked, Redeemer};
use shaman_protocol::{
    PeerCapability, SESSION_ERROR_CODE_HEADER, SessionError, SessionErrorCode, Way,
};
use tokio::{
    runtime::Handle,
    sync::{Notify, watch},
    task::JoinHandle,
};

use crate::{behind::Behind, recovery::DeviceVisibility};

/// Why a Remote reads Unreachable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unreached {
    /// No way to it answered.
    NoWay,
    /// This phone has no network path at all.
    NoNetwork,
}

/// How a Remote reads: answering, as far as anything says, or Unreachable
/// for why.
pub(crate) type Reading = Option<Unreached>;

/// Connection standing of one Remote across the ADR-0123 interruption clock:
/// `Available`, `Interrupted` (0..1 s silent stale), `Reconnecting` (1..3 s
/// subdued indication), and `Unreachable` (>= 3 s or definitive failure).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnectionStanding {
    Available,
    Interrupted,
    Reconnecting,
    Unreachable(Unreached),
}

impl ConnectionStanding {
    pub const fn unreached(self) -> Reading {
        match self {
            Self::Unreachable(why) => Some(why),
            Self::Available | Self::Interrupted | Self::Reconnecting => None,
        }
    }
}

/// Whether this phone has a network path at all, as Swift last said: it has
/// one until it says otherwise.
#[derive(Clone)]
pub(crate) struct Network(Arc<watch::Sender<bool>>);

impl Default for Network {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(true)))
    }
}

impl Network {
    pub fn has_path(&self) -> bool {
        *self.0.borrow()
    }

    pub fn set(&self, has_path: bool) {
        self.0.send_replace(has_path);
    }

    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.0.subscribe()
    }

    /// Why a Remote nothing answered is Unreachable, as the path stands.
    pub(crate) fn unreached(&self) -> Unreached {
        if self.has_path() {
            Unreached::NoWay
        } else {
            Unreached::NoNetwork
        }
    }
}

/// How one Remote reads, kept up as what is asked of it finds.
#[derive(Clone)]
pub(crate) struct Reach {
    inner: Arc<ReachInner>,
}

struct ReachInner {
    runtime: Handle,
    /// How long an interruption waits without usable progress before showing a
    /// subdued `"Reconnecting"` indication (default 1 s; ADR-0123).
    reconnecting_after: Duration,
    /// How long the Remote is reached anew without an answer before it
    /// reads Unreachable (default 3 s; ADR-0123).
    hold: Duration,
    network: Network,
    reading: watch::Sender<Reading>,
    standing: watch::Sender<ConnectionStanding>,
    /// Whether this Remote has ever answered at least once (so initial cold
    /// start does not flash `Interrupted` before its first snapshot).
    answered_once: AtomicBool,
    /// The Remote's being reached anew, while it is.
    settling: Mutex<Option<Settling>>,
    /// How many requests to it were answered, and how many failed by every
    /// way, so trying it again hears the next of either.
    answers: AtomicU64,
    failures: AtomicU64,
    /// How many checks of its connections have begun, and how many ended: a
    /// request a check overlapped may have ridden what the check gave up or
    /// abandoned, so its failure says nothing of the ways.
    checks_begun: AtomicU64,
    checks_ended: AtomicU64,
    /// Told of each.
    noted: Notify,
    /// The side too old for the other, where the Remote last answered that
    /// it and the phone can no longer work together; none once anything is
    /// answered with success.
    behind: watch::Sender<Option<Behind>>,
}

/// A Remote's being reached anew.
struct Settling {
    /// What ends it as Unreachable once the hold is out.
    timer: JoinHandle<()>,
}

impl Drop for Settling {
    fn drop(&mut self) {
        self.timer.abort();
    }
}

impl Reach {
    /// A Remote not yet asked, which reads as answering, its hold `hold` and
    /// reconnecting delay `reconnecting_after`, on a phone whose path is
    /// `network`.
    pub fn new(
        runtime: Handle,
        reconnecting_after: Duration,
        hold: Duration,
        network: Network,
    ) -> Self {
        Self {
            inner: Arc::new(ReachInner {
                runtime,
                reconnecting_after,
                hold,
                network,
                reading: watch::Sender::new(None),
                standing: watch::Sender::new(ConnectionStanding::Available),
                answered_once: AtomicBool::new(false),
                settling: Mutex::new(None),
                answers: AtomicU64::new(0),
                failures: AtomicU64::new(0),
                checks_begun: AtomicU64::new(0),
                checks_ended: AtomicU64::new(0),
                noted: Notify::new(),
                behind: watch::Sender::new(None),
            }),
        }
    }

    pub fn reading(&self) -> watch::Receiver<Reading> {
        self.inner.reading.subscribe()
    }

    /// Detailed connection standing (`Available`, `Interrupted`,
    /// `Reconnecting`, `Unreachable`), now and on every change.
    pub fn standing(&self) -> watch::Receiver<ConnectionStanding> {
        self.inner.standing.subscribe()
    }

    /// The side too old for the other, where the Remote and the phone can
    /// no longer work together, now and on every change: what every screen
    /// of the Remote's shows the side to update by.
    pub fn behind(&self) -> watch::Receiver<Option<Behind>> {
        self.inner.behind.subscribe()
    }

    /// What the Remote last answered says of whether it and the phone work
    /// together.
    pub(crate) fn found_behind(&self, behind: Option<Behind>) {
        self.inner.behind.send_if_modified(|held| {
            let changed = *held != behind;
            *held = behind;
            changed
        });
    }

    /// Something asked of the Remote was answered.
    pub fn answered(&self) {
        self.inner.answered_once.store(true, Ordering::Release);
        self.inner.answers.fetch_add(1, Ordering::AcqRel);
        self.inner.end(ConnectionStanding::Available);
        self.inner.noted.notify_waiters();
    }

    /// Every way to the Remote failed, as `why` says.
    pub fn unreached(&self, why: Unreached) {
        self.inner.failures.fetch_add(1, Ordering::AcqRel);
        self.inner.end(ConnectionStanding::Unreachable(why));
        self.inner.noted.notify_waiters();
    }

    pub(crate) fn begin_check(&self) {
        self.inner.checks_begun.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn end_check(&self) {
        self.inner.checks_ended.fetch_add(1, Ordering::AcqRel);
    }

    /// What a request sent now is told apart by: how many checks had ended
    /// as it was sent.
    fn sent(&self) -> u64 {
        self.inner.checks_ended.load(Ordering::Acquire)
    }

    /// Whether a request sent at `sent` was overlapped by a check — one
    /// under way as it was sent, or begun since — which may have given up,
    /// or abandoned, the connection it rode: then its failure is the
    /// check's doing, and says nothing of the ways.
    fn overlapped(&self, sent: u64) -> bool {
        self.inner.checks_begun.load(Ordering::Acquire) > sent
    }

    /// How many requests to the Remote have been answered, and how many
    /// failed by every way, so far.
    pub fn noted(&self) -> (u64, u64) {
        (
            self.inner.answers.load(Ordering::Acquire),
            self.inner.failures.load(Ordering::Acquire),
        )
    }

    /// Waits until a request to the Remote is answered after `since` was
    /// noted, answering `true`, or fails by every way, or the hold is out,
    /// answering `false`.
    pub async fn answers_after(&self, since: (u64, u64)) -> bool {
        let waiting = async {
            loop {
                let noted = self.inner.noted.notified();
                let (answers, failures) = self.noted();
                if answers > since.0 {
                    return true;
                }
                if failures > since.1 {
                    return false;
                }
                noted.await;
            }
        };
        tokio::time::timeout(self.inner.hold, waiting)
            .await
            .unwrap_or(false)
    }

    /// The Remote is being reached anew: it holds its reading until it
    /// answers, or every way fails, or the hold is out with neither, when it
    /// reads Unreachable. Reached anew while it is already, it waits on the
    /// one hold (never extending deadlines).
    pub fn settle(&self) {
        self.start_interruption(false);
    }

    /// Starts the interruption clock immediately (ADR-0123): if the Remote has
    /// previously answered and is currently `Available`, transitions to
    /// `Interrupted` immediately (freezing stale controls quietly), then
    /// `Reconnecting` at `reconnecting_after` (1 s), then `Unreachable` at
    /// `hold` (3 s). Coalesced calls while already interrupted NEVER extend
    /// deadlines.
    pub fn begin_interruption(&self) {
        self.start_interruption(true);
    }

    fn start_interruption(&self, mark_interrupted: bool) {
        let mut settling = self.inner.lock();
        if settling.is_some() {
            return;
        }
        let current = *self.inner.standing.borrow();
        if matches!(current, ConnectionStanding::Unreachable(_)) {
            return;
        }
        if mark_interrupted && self.inner.answered_once.load(Ordering::Acquire) {
            self.inner.set_standing(ConnectionStanding::Interrupted);
        }
        let inner = Arc::downgrade(&self.inner);
        let reconnecting_after = self.inner.reconnecting_after;
        let hold = self.inner.hold;
        let timer = self.inner.runtime.spawn(async move {
            if reconnecting_after < hold {
                tokio::time::sleep(reconnecting_after).await;
                if let Some(inner) = Weak::upgrade(&inner) {
                    inner.set_standing_if_not_unreachable(ConnectionStanding::Reconnecting);
                } else {
                    return;
                }
                tokio::time::sleep(hold - reconnecting_after).await;
            } else {
                tokio::time::sleep(hold).await;
            }
            if let Some(inner) = Weak::upgrade(&inner) {
                let why = inner.network.unreached();
                inner.end(ConnectionStanding::Unreachable(why));
            }
        });
        *settling = Some(Settling { timer });
    }
}

impl ReachInner {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Settling>> {
        self.settling
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn set_standing(&self, next: ConnectionStanding) {
        self.standing.send_if_modified(|current| {
            let changed = *current != next;
            *current = next;
            changed
        });
        let unreached = next.unreached();
        self.reading.send_if_modified(|reading| {
            let changed = *reading != unreached;
            *reading = unreached;
            changed
        });
    }

    fn set_standing_if_not_unreachable(&self, next: ConnectionStanding) {
        let current = *self.standing.borrow();
        if !matches!(current, ConnectionStanding::Unreachable(_)) {
            self.set_standing(next);
        }
    }

    /// Ends any reaching anew, with the Remote standing as `standing` says.
    fn end(&self, standing: ConnectionStanding) {
        drop(self.lock().take());
        self.set_standing(standing);
    }
}

/// The words a request is refused with while this phone has no network.
const NO_NETWORK: &str = "This phone has no network connection";

/// A Remote's transport — its Pairing's — noting what each request it
/// carries finds in the Remote's reading, and dialling nothing while the
/// phone has no network path.
pub(crate) struct Reaching {
    transport: Arc<dyn Transport>,
    reach: Reach,
    network: Network,
    visibility: Option<Arc<DeviceVisibility>>,
}

impl Reaching {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(transport: Arc<dyn Transport>, reach: Reach, network: Network) -> Self {
        Self {
            transport,
            reach,
            network,
            visibility: None,
        }
    }

    pub fn with_visibility(
        transport: Arc<dyn Transport>,
        reach: Reach,
        network: Network,
        visibility: Arc<DeviceVisibility>,
    ) -> Self {
        Self {
            transport,
            reach,
            network,
            visibility: Some(visibility),
        }
    }
}

#[async_trait::async_trait]
impl Transport for Reaching {
    async fn send(&self, request: http::Request<Bytes>) -> Result<TransportResponse, SessionError> {
        if !self.network.has_path() {
            self.reach.unreached(Unreached::NoNetwork);
            return Err(SessionError::new(
                SessionErrorCode::PairingConnectionFailed,
                NO_NETWORK.to_owned(),
            ));
        }
        let sent = self.reach.sent();
        let answered = self.transport.send(request).await;
        match &answered {
            // Refused by the Server as behind, which says so by the code it
            // stands its refusal under; or answered with success, so that
            // whatever kept the two apart no longer does.
            Ok(response) => {
                self.reach.answered();
                if response.status().is_success() {
                    self.reach.found_behind(None);
                } else if let Some(behind) = refused_as_behind(response.headers()) {
                    self.reach.found_behind(Some(behind));
                }
            }
            // Failed for what a check did to the way it rode, which the
            // reader asks again over one made afresh as the check tells it to.
            Err(_) if self.reach.overlapped(sent) => {}
            Err(failure)
                if matches!(
                    failure.code,
                    SessionErrorCode::PairingConnectionFailed | SessionErrorCode::ServerUnreachable
                ) =>
            {
                self.reach.unreached(self.network.unreached());
            }
            // Refused as too old for this phone, or too old for it: the
            // Remote answered, however little it will do.
            Err(failure) if Behind::of_code(failure.code).is_some() => {
                self.reach.answered();
                self.reach.found_behind(Behind::of_code(failure.code));
            }
            // Refused for its Pairing, or for being busy: either way it was
            // no answer about the ways.
            Err(_) => {}
        }
        answered
    }

    fn try_now(&self) -> TryNow {
        self.transport.try_now()
    }

    fn connection_replaced(&self) -> shaman_client::ConnectionChanges {
        self.transport.connection_replaced()
    }

    async fn allowed_again(&self, wanted: Option<PeerCapability>) {
        self.transport.allowed_again(wanted).await;
    }

    /// Pauses automatic stream/subscription reconnect loops while the app is
    /// backgrounded, has no network path, or while the single per-remote
    /// `RemoteRecovery` worker owns reconnection (`standing != Available`),
    /// without blocking bounded in-flight user mutations sent through `send`.
    async fn wait_for_stream_reconnect(&self) {
        let mut standing = self.reach.standing();
        let mut network = self.network.subscribe();
        let mut visibility = self.visibility.as_ref().map(|v| v.subscribe());
        loop {
            let backgrounded = self
                .visibility
                .as_ref()
                .is_some_and(|v| v.is_backgrounded());
            let has_path = self.network.has_path();
            let current_standing = *standing.borrow_and_update();
            if !backgrounded && has_path && current_standing == ConnectionStanding::Available {
                return;
            }
            tokio::select! {
                res = standing.changed() => if res.is_err() { return; },
                res = network.changed() => if res.is_err() { return; },
                res = async {
                    match visibility.as_mut() {
                        Some(rx) => rx.changed().await,
                        None => std::future::pending().await,
                    }
                } => if res.is_err() { return; },
            }
        }
    }

    /// Itself: a Pairing's transport attaches as itself, and a stream over
    /// it is noted as any request is.
    fn attached(self: Arc<Self>) -> Arc<dyn Transport> {
        self
    }
}

/// The side a refusal whose code `headers` carry says is behind, where it
/// says one is.
fn refused_as_behind(headers: &http::HeaderMap) -> Option<Behind> {
    let code = headers.get(SESSION_ERROR_CODE_HEADER)?.to_str().ok()?;
    let code = serde_json::from_value(serde_json::Value::String(code.to_owned())).ok()?;
    Behind::of_code(code)
}

/// Checks the Remote `name`, read over `transport`, as the app comes to the
/// front or the network path changes: it is reached anew, every reader over
/// it told to try now, and each connection it is asked over asked something
/// cheap within `deadline`, what answers kept and the rest given up, so the
/// readers that rode them redial at once; one still being dialled that does
/// not stand within `deadline` is abandoned and dialled afresh. What fails
/// for a request the check overlapped is the check's doing and is excused,
/// so the Remote holds its last state until every way has failed for a
/// request sent since, or the hold is out; every reader is told to try now
/// once more as it ends, so none waits out a backoff such a failure began.
/// With no network path nothing is asked, and it reads Unreachable. What
/// the check found.
pub(crate) async fn check(
    redeemer: &Redeemer,
    name: &str,
    transport: &PairingTransport,
    reach: &Reach,
    deadline: Duration,
) -> ConnectionsChecked {
    if !reach.inner.network.has_path() {
        reach.unreached(Unreached::NoNetwork);
        return ConnectionsChecked::default();
    }
    reach.settle();
    reach.inner.checks_begun.fetch_add(1, Ordering::AcqRel);
    transport.say_try_now();
    let checked = redeemer.check_connections(name, deadline).await;
    reach.inner.checks_ended.fetch_add(1, Ordering::AcqRel);
    if checked.answered > 0 {
        reach.answered();
    }
    transport.say_try_now();
    checked
}

/// Whether every way a Remote offering `ways` is dialled by — a Relay way
/// only where `dialled_relay` says its Relay is — is an address on the local
/// network: then a device refusing this app the local network fails them
/// all, as an unreachable host does.
pub(crate) fn only_local(ways: &[Way], dialled_relay: impl Fn(&str) -> bool) -> bool {
    let mut dialled = ways.iter().filter(|way| match way {
        Way::Direct(address) => {
            shaman_pairing::DirectAddressPolicy::STANDARD.is_eligible_socket_addr(*address)
        }
        Way::Hostname { .. } => true,
        Way::Relay(relay) => dialled_relay(relay),
        Way::Wsl { .. } | Way::Unknown => false,
    });
    let mut any = false;
    let all = dialled.all(|way| {
        any = true;
        matches!(way, Way::Direct(address) if shaman_pairing::is_local_network_direct_ip(address.ip()))
    });
    any && all
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use shaman_client::testing::{ScriptedTransport, unreachable as unreached_error};

    use super::*;

    const HOLD: Duration = Duration::from_secs(3);

    fn get() -> http::Request<Bytes> {
        http::Request::get("/v1/sessions")
            .body(Bytes::new())
            .unwrap()
    }

    #[tokio::test]
    async fn what_each_request_finds_is_noted_in_the_remotes_reading() {
        let refused = SessionError::new(
            SessionErrorCode::PairingAuthenticationFailed,
            "unknown peer",
        );
        let undelivered = SessionError::new(
            SessionErrorCode::PairingConnectionFailed,
            "could not reach Remote at any paired address",
        );
        let network = Network::default();
        let reach = reach(&network);
        let reaching = Arc::new(Reaching::new(
            Arc::new(ScriptedTransport::new(vec![
                Err(undelivered),
                Err(refused),
                Ok(http::Response::new(shaman_client::full_body(Vec::new()))),
                Err(unreached_error()),
            ])),
            reach.clone(),
            network,
        ));
        assert_eq!(unreached(&reach), None, "answering until asked");

        let _ = reaching.send(get()).await;
        assert_eq!(
            unreached(&reach),
            Some(Unreached::NoWay),
            "no way carried it"
        );
        let _ = reaching.send(get()).await;
        assert_eq!(
            unreached(&reach),
            Some(Unreached::NoWay),
            "a refusal of its Pairing says nothing of the ways"
        );
        let _ = reaching.clone().attached().send(get()).await;
        assert_eq!(
            unreached(&reach),
            None,
            "answered, over the attached transport too"
        );
        let _ = reaching.send(get()).await;
        assert_eq!(unreached(&reach), Some(Unreached::NoWay));
    }

    fn reach(network: &Network) -> Reach {
        Reach::new(
            Handle::current(),
            Duration::from_secs(1),
            HOLD,
            network.clone(),
        )
    }

    fn unreached(reach: &Reach) -> Option<Unreached> {
        *reach.reading().borrow()
    }

    #[tokio::test(start_paused = true)]
    async fn a_remote_reached_anew_holds_its_reading_until_the_hold_is_out() {
        let network = Network::default();
        let reach = reach(&network);
        reach.settle();
        tokio::time::sleep(HOLD - Duration::from_millis(1)).await;
        assert_eq!(unreached(&reach), None, "it holds what it read");
        tokio::time::sleep(Duration::from_millis(2)).await;
        assert_eq!(unreached(&reach), Some(Unreached::NoWay));
    }

    #[tokio::test(start_paused = true)]
    async fn every_way_failing_reads_unreachable_before_the_hold_is_out() {
        let reach = reach(&Network::default());
        reach.settle();
        reach.unreached(Unreached::NoWay);
        assert_eq!(unreached(&reach), Some(Unreached::NoWay), "at once");
        reach.answered();
        assert_eq!(unreached(&reach), None, "and back once it answers");
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_within_the_hold_keeps_it_answering_after() {
        let reach = reach(&Network::default());
        reach.settle();
        tokio::time::sleep(Duration::from_millis(100)).await;
        reach.answered();
        tokio::time::sleep(HOLD * 2).await;
        assert_eq!(unreached(&reach), None);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unreachable_remote_reached_anew_reads_unreachable_until_it_answers() {
        let reach = reach(&Network::default());
        reach.unreached(Unreached::NoWay);
        reach.settle();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            unreached(&reach),
            Some(Unreached::NoWay),
            "it holds that too"
        );
        reach.answered();
        assert_eq!(unreached(&reach), None);
    }

    #[tokio::test(start_paused = true)]
    async fn trying_again_hears_the_next_answer_or_failure_or_the_hold() {
        let reach = reach(&Network::default());
        let answering = reach.clone();
        let since = reach.noted();
        let (answered, ()) = tokio::join!(reach.answers_after(since), async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            answering.answered();
        });
        assert!(answered);

        let failing = reach.clone();
        let since = reach.noted();
        let (answered, ()) = tokio::join!(reach.answers_after(since), async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            failing.unreached(Unreached::NoWay);
        });
        assert!(!answered, "every way failed");

        let since = reach.noted();
        let started = tokio::time::Instant::now();
        assert!(!reach.answers_after(since).await);
        assert_eq!(
            started.elapsed(),
            HOLD,
            "nothing came before the hold was out"
        );
    }

    /// A transport whose every request waits until the test lets it fail by
    /// every way, as one riding a connection a check gives up does.
    struct Failing(Notify);

    #[async_trait::async_trait]
    impl Transport for Failing {
        async fn send(&self, _: http::Request<Bytes>) -> Result<TransportResponse, SessionError> {
            self.0.notified().await;
            Err(unreached_error())
        }

        fn try_now(&self) -> TryNow {
            TryNow::never()
        }

        async fn allowed_again(&self, _wanted: Option<PeerCapability>) {
            std::future::pending().await
        }

        fn attached(self: Arc<Self>) -> Arc<dyn Transport> {
            self
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_a_check_overlapped_is_excused_and_one_sent_after_it_is_not() {
        let network = Network::default();
        let reach = reach(&network);
        let failing = Arc::new(Failing(Notify::new()));
        let reaching = Arc::new(Reaching::new(failing.clone(), reach.clone(), network));

        // Sent before the check, and failing as the check gives up what it
        // rode, after the check has ended.
        let riding = tokio::spawn({
            let reaching = reaching.clone();
            async move { reaching.send(get()).await }
        });
        tokio::task::yield_now().await;
        reach.settle();
        reach.inner.checks_begun.fetch_add(1, Ordering::AcqRel);
        reach.inner.checks_ended.fetch_add(1, Ordering::AcqRel);
        failing.0.notify_one();
        assert!(riding.await.unwrap().is_err());
        assert_eq!(unreached(&reach), None, "it holds its last state");
        assert_eq!(reach.noted(), (0, 0), "and it is not counted");

        // Sent after the check: every way failing is every way failing.
        let after = tokio::spawn({
            let reaching = reaching.clone();
            async move { reaching.send(get()).await }
        });
        tokio::task::yield_now().await;
        failing.0.notify_one();
        assert!(after.await.unwrap().is_err());
        assert_eq!(unreached(&reach), Some(Unreached::NoWay));
    }

    #[tokio::test(start_paused = true)]
    async fn a_hold_out_with_no_network_reads_as_no_network() {
        let network = Network::default();
        let reach = reach(&network);
        network.set(false);
        reach.settle();
        tokio::time::sleep(HOLD * 2).await;
        assert_eq!(unreached(&reach), Some(Unreached::NoNetwork));
    }

    #[tokio::test(start_paused = true)]
    async fn interruption_clock_transitions_quietly_then_reconnecting_then_unreachable_without_extending_deadlines()
     {
        let network = Network::default();
        let reach = Reach::new(
            Handle::current(),
            Duration::from_secs(1),
            Duration::from_secs(3),
            network,
        );
        // Mark that the Remote has answered once so interruption enters quiet
        // `Interrupted` immediately (cold start never flashes interrupted).
        reach.answered();
        assert_eq!(*reach.standing().borrow(), ConnectionStanding::Available);

        reach.begin_interruption();
        assert_eq!(*reach.standing().borrow(), ConnectionStanding::Interrupted);
        assert_eq!(unreached(&reach), None);

        // Coalesced interruption events at 400 ms and 800 ms must NEVER extend
        // either the 1 s Reconnecting deadline or the 3 s Unreachable deadline.
        tokio::time::sleep(Duration::from_millis(400)).await;
        reach.begin_interruption();
        tokio::time::sleep(Duration::from_millis(400)).await;
        reach.settle();
        assert_eq!(
            *reach.standing().borrow(),
            ConnectionStanding::Interrupted,
            "still quiet before 1 s"
        );

        tokio::time::sleep(Duration::from_millis(201)).await;
        assert_eq!(
            *reach.standing().borrow(),
            ConnectionStanding::Reconnecting,
            "shows Reconnecting right after 1 s without deadline extension"
        );
        assert_eq!(unreached(&reach), None);

        // More coalesced triggers while Reconnecting must not extend the 3 s deadline.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        reach.begin_interruption();
        assert_eq!(
            *reach.standing().borrow(),
            ConnectionStanding::Reconnecting,
            "still Reconnecting before 3 s"
        );

        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(
            *reach.standing().borrow(),
            ConnectionStanding::Unreachable(Unreached::NoWay),
            "becomes Unreachable at 3 s without deadline extension"
        );
        assert_eq!(unreached(&reach), Some(Unreached::NoWay));

        // Answering restores silently.
        reach.answered();
        assert_eq!(*reach.standing().borrow(), ConnectionStanding::Available);
        assert_eq!(unreached(&reach), None);
    }

    #[tokio::test(start_paused = true)]
    async fn definitive_failure_acts_immediately_without_waiting_out_interruption_clock() {
        let network = Network::default();
        let reach = Reach::new(
            Handle::current(),
            Duration::from_secs(1),
            Duration::from_secs(3),
            network,
        );
        reach.answered();
        reach.begin_interruption();
        assert_eq!(*reach.standing().borrow(), ConnectionStanding::Interrupted);

        // Definitive failure transitions to Unreachable immediately.
        reach.unreached(Unreached::NoWay);
        assert_eq!(
            *reach.standing().borrow(),
            ConnectionStanding::Unreachable(Unreached::NoWay)
        );
        // Advancing past 1 s must not regress Unreachable back to Reconnecting.
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(
            *reach.standing().borrow(),
            ConnectionStanding::Unreachable(Unreached::NoWay)
        );
    }

    fn direct(address: &str) -> Way {
        Way::Direct(address.parse::<SocketAddr>().unwrap())
    }

    #[test]
    fn a_remote_whose_every_dialled_way_is_on_the_local_network_is_told_apart() {
        let never = |_: &str| false;
        assert!(only_local(
            &[direct("192.168.1.20:7791"), direct("10.0.0.4:7791")],
            never
        ));
        assert!(only_local(&[direct("[::ffff:192.168.1.20]:7791")], never));
        assert!(only_local(&[direct("[fd7a:115c::1]:7791")], never));
        assert!(only_local(&[direct("172.16.0.9:7791")], never));
        assert!(
            only_local(
                &[direct("[fe80::1]:7791"), direct("192.168.1.20:7791")],
                never
            ),
            "ineligible link-local entries are skipped without hiding surviving local ways"
        );
        assert!(
            !only_local(&[direct("[fe80::1]:7791")], never),
            "link-local IPv6 alone is never dialled"
        );
        assert!(
            !only_local(&[direct("169.254.3.1:7791")], never),
            "link-local IPv4 alone is never dialled"
        );
        assert!(only_local(
            &[
                direct("192.168.1.20:7791"),
                Way::Relay("https://relay.example.com".to_owned())
            ],
            never
        ));
        assert!(
            !only_local(
                &[
                    direct("192.168.1.20:7791"),
                    Way::Relay("https://relay.example.com".to_owned())
                ],
                |_| true
            ),
            "a Relay way dialled is not on the local network"
        );
        assert!(
            !only_local(
                &[direct("192.168.1.20:7791"), direct("100.64.0.7:7791")],
                never
            ),
            "a VPN's shared address is not"
        );
        assert!(!only_local(&[direct("127.0.0.1:7791")], never));
        assert!(!only_local(&[direct("203.0.113.9:7791")], never));
        assert!(!only_local(&[], never), "no way at all is no local way");
    }
}
