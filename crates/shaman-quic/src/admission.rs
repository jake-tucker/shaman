//! Shared serving handshake admission and per-job client connect helpers for
//! QUIC v1 over `noq`, sharing [`ServingHandshakeAdmission`]'s 64 serving slots
//! and [`shaman_identity::ScheduledSigner`] with TCP, WSL, and relay arrivals
//! (ADR-0116, ADR-0121; #1182).

use std::{
    collections::VecDeque,
    fmt,
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};

use noq::{
    ConnectError, Connection, ConnectionError, ConnectionId, Endpoint, Incoming, TransportConfig,
};
use shaman_identity::{
    CancelRegistration, DeadlineRegistration, SignCancelToken, SignContext, SigningClock,
    SystemSigningClock,
};
use shaman_pairing::pq::{
    admission::{
        AdmissionShed, ArrivalKind, EstablishedGuard, HandshakeFailureKind, HandshakeSlot,
        ServingHandshakeAdmission,
    },
    tls::{PeerAuthFailure, PqPinnedServerVerifier},
};

use crate::{
    facts::{
        CompletedQuicPeerFacts, CompletedQuicServerFacts, QuicConnectionAuthError,
        extract_completed_peer_facts, extract_completed_server_facts,
    },
    signing::QuicSignFailureKind,
    tls::{QuicPinnedClient, QuicTlsConfigError, QuicTlsServerConfig},
};

/// An established post-quantum mutual TLS 1.3 QUIC serving connection whose
/// handshake admission slot has already been released.
pub struct EstablishedQuicConnection {
    pub connection: Connection,
    pub authenticated: CompletedQuicPeerFacts,
    pub kind: ArrivalKind,
    pub _established: EstablishedGuard,
}

impl fmt::Debug for EstablishedQuicConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EstablishedQuicConnection")
            .field("authenticated", &self.authenticated)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// Address-validation policy enforced on every incoming QUIC arrival before
/// acquiring a [`HandshakeSlot`], allocating TLS state, or scheduling signing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QuicAddressValidationPolicy {
    /// Admit arrivals directly (subject to the server's strict 3× pre-validation
    /// anti-amplification budget until address validation completes).
    #[default]
    AllowUnvalidated,
    /// Require every arrival to carry a validated address (`remote_address_validated()`).
    /// Unvalidated arrivals are answered with a stateless QUIC `Retry` (when legal)
    /// or ignored without acquiring a [`HandshakeSlot`], constructing TLS state,
    /// or scheduling signing.
    RequireValidatedOrRetry,
    /// Require every arrival to carry a validated address (`remote_address_validated()`).
    /// Unvalidated arrivals are silently ignored without sending `Retry`,
    /// acquiring a [`HandshakeSlot`], constructing TLS state, or scheduling signing.
    RequireValidatedOrIgnore,
}

/// Outcome of screening a single incoming QUIC arrival against
/// [`QuicAddressValidationPolicy`] before any expensive work begins.
#[derive(Debug)]
pub enum QuicIncomingScreen {
    /// Arrival satisfied the address-validation policy and may proceed to admission.
    Admit(Box<Incoming>),
    /// Arrival was unvalidated and answered with a stateless QUIC `Retry` packet.
    RetrySent,
    /// Arrival was unvalidated (or ineligible for Retry) and was silently ignored.
    UnvalidatedIgnored,
}

/// Screens every incoming QUIC arrival against `policy` before acquiring a
/// [`HandshakeSlot`], decrypting the Initial payload, allocating TLS state,
/// or scheduling signing.
pub fn screen_quic_incoming(
    incoming: Incoming,
    policy: QuicAddressValidationPolicy,
) -> QuicIncomingScreen {
    match policy {
        QuicAddressValidationPolicy::AllowUnvalidated => {
            QuicIncomingScreen::Admit(Box::new(incoming))
        }
        QuicAddressValidationPolicy::RequireValidatedOrRetry => {
            if incoming.remote_address_validated() {
                QuicIncomingScreen::Admit(Box::new(incoming))
            } else if incoming.may_retry() {
                match incoming.retry() {
                    Ok(()) => QuicIncomingScreen::RetrySent,
                    Err(err) => {
                        err.into_incoming().ignore();
                        QuicIncomingScreen::UnvalidatedIgnored
                    }
                }
            } else {
                incoming.ignore();
                QuicIncomingScreen::UnvalidatedIgnored
            }
        }
        QuicAddressValidationPolicy::RequireValidatedOrIgnore => {
            if incoming.remote_address_validated() {
                QuicIncomingScreen::Admit(Box::new(incoming))
            } else {
                incoming.ignore();
                QuicIncomingScreen::UnvalidatedIgnored
            }
        }
    }
}

/// How many refused clients [`RefusedArrivals`] remembers.
const REFUSED_ARRIVALS_REMEMBERED: usize = 256;

/// The clients a server lately refused, so that the rest of a refused hello is
/// refused with it.
///
/// A post-quantum hello fills more than one datagram, and `noq` forgets a client
/// as it refuses it. What is left of the hello, or a retransmission of it, then
/// arrives as if someone new had dialled. Admitted, it would hold a
/// [`HandshakeSlot`] until its deadline for a client that has gone, just when
/// slots are scarce.
///
/// Every attempt picks its own destination connection ID at random, so a client
/// that dials again is not mistaken for the attempt that was refused.
#[derive(Debug, Default)]
pub(crate) struct RefusedArrivals {
    recent: VecDeque<ConnectionId>,
}

impl RefusedArrivals {
    /// Refuses `incoming`, and remembers it.
    pub(crate) fn refuse(&mut self, incoming: Incoming) {
        if self.recent.len() == REFUSED_ARRIVALS_REMEMBERED {
            self.recent.pop_front();
        }
        self.recent.push_back(incoming.orig_dst_cid());
        incoming.refuse();
    }

    /// Refuses `incoming` again where it belongs to a client already refused,
    /// and otherwise hands it back. It answers rather than ignores, as the first
    /// refusal may have been lost.
    pub(crate) fn screen(&self, incoming: Incoming) -> Option<Incoming> {
        if self.recent.contains(&incoming.orig_dst_cid()) {
            incoming.refuse();
            None
        } else {
            Some(incoming)
        }
    }
}

/// Error returned when a serving QUIC PQ mTLS handshake does not establish.
#[derive(Debug)]
pub enum QuicServingHandshakeError {
    RetrySent,
    UnvalidatedIgnored,
    Shed(AdmissionShed),
    TimedOut,
    Cancelled,
    Config(QuicTlsConfigError),
    AuthInvariant(QuicConnectionAuthError),
    Connection(ConnectionError),
}

impl fmt::Display for QuicServingHandshakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RetrySent => {
                f.write_str("unvalidated QUIC arrival answered with stateless Retry")
            }
            Self::UnvalidatedIgnored => {
                f.write_str("unvalidated QUIC arrival ignored prior to admission")
            }
            Self::Shed(shed) => write!(f, "QUIC handshake shed transiently: {shed}"),
            Self::TimedOut => f.write_str("serving QUIC handshake exceeded enclosing deadline"),
            Self::Cancelled => f.write_str("serving QUIC handshake cancelled"),
            Self::Config(err) => write!(f, "serving QUIC TLS config failed: {err}"),
            Self::AuthInvariant(err) => {
                write!(f, "serving QUIC post-handshake check failed: {err}")
            }
            Self::Connection(err) => write!(f, "serving QUIC handshake failed: {err}"),
        }
    }
}

impl std::error::Error for QuicServingHandshakeError {}

/// An established post-quantum mutual TLS 1.3 QUIC client connection paired
/// with its immutable server facts and unshared per-attempt verifier.
pub struct EstablishedQuicClientConnection {
    pub connection: Connection,
    pub authenticated: CompletedQuicServerFacts,
    pub verifier: Arc<PqPinnedServerVerifier>,
}

impl fmt::Debug for EstablishedQuicClientConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EstablishedQuicClientConnection")
            .field("authenticated", &self.authenticated)
            .finish_non_exhaustive()
    }
}

/// Error returned when an outgoing QUIC PQ mTLS connect attempt does not
/// establish.
#[derive(Debug)]
pub enum QuicClientConnectError {
    TimedOut,
    Cancelled,
    Config(QuicTlsConfigError),
    Connect(ConnectError),
    Connection(ConnectionError),
    PeerAuth {
        failure: Box<PeerAuthFailure>,
        connection: ConnectionError,
    },
    AuthInvariant(QuicConnectionAuthError),
}

impl fmt::Display for QuicClientConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TimedOut => f.write_str("QUIC client handshake exceeded enclosing deadline"),
            Self::Cancelled => f.write_str("QUIC client handshake cancelled"),
            Self::Config(err) => write!(f, "QUIC client TLS config failed: {err}"),
            Self::Connect(err) => write!(f, "QUIC client connect failed: {err}"),
            Self::Connection(err) => write!(f, "QUIC client handshake failed: {err}"),
            Self::PeerAuth {
                failure,
                connection,
            } => write!(
                f,
                "QUIC client server authentication failed ({failure:?}): {connection}"
            ),
            Self::AuthInvariant(err) => {
                write!(f, "QUIC client post-handshake check failed: {err}")
            }
        }
    }
}

impl std::error::Error for QuicClientConnectError {}

/// Per-incoming options for [`accept_quic_incoming`] and
/// [`accept_quic_with_slot`].
#[derive(Clone, Default)]
pub struct QuicAcceptOptions {
    pub transport_config: Option<Arc<TransportConfig>>,
    pub enclosing_deadline: Option<Instant>,
    pub external_cancel: Option<SignCancelToken>,
    pub carried_opening_duration: Option<Duration>,
    pub address_validation: QuicAddressValidationPolicy,
}

impl QuicAcceptOptions {
    pub fn with_transport_config(mut self, transport: Arc<TransportConfig>) -> Self {
        self.transport_config = Some(transport);
        self
    }

    pub fn with_enclosing_deadline(mut self, deadline: Instant) -> Self {
        self.enclosing_deadline = Some(deadline);
        self
    }

    pub fn with_cancel(mut self, cancel: SignCancelToken) -> Self {
        self.external_cancel = Some(cancel);
        self
    }

    pub fn with_carried_opening_duration(mut self, duration: Duration) -> Self {
        self.carried_opening_duration = Some(duration);
        self
    }

    pub fn with_address_validation(mut self, policy: QuicAddressValidationPolicy) -> Self {
        self.address_validation = policy;
        self
    }
}

/// Per-attempt options for [`connect_quic_with_context`].
#[derive(Clone)]
pub struct QuicConnectOptions {
    pub transport_config: Option<Arc<TransportConfig>>,
    pub sign_context: SignContext,
    pub clock: Option<Arc<dyn SigningClock>>,
}

impl Default for QuicConnectOptions {
    fn default() -> Self {
        Self {
            transport_config: None,
            sign_context: SignContext::local(),
            clock: None,
        }
    }
}

impl QuicConnectOptions {
    pub fn with_sign_context(mut self, sign_context: SignContext) -> Self {
        self.sign_context = sign_context;
        self
    }

    pub fn with_transport_config(mut self, transport: Arc<TransportConfig>) -> Self {
        self.transport_config = Some(transport);
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn SigningClock>) -> Self {
        self.clock = Some(clock);
        self
    }
}

/// Accepts an incoming QUIC connection under the shared 64-slot
/// [`ServingHandshakeAdmission`] budget (shared with direct TCP, WSL, and
/// carried relay arrivals), threading `SignOrigin::Inbound`, carried deadline,
/// and cooperative cancellation into non-blocking TLS 1.3 signing.
///
/// - Sheds excess arrivals transiently via `incoming.refuse()` without touching
///   trust state.
/// - Pass [`ArrivalKind::Quic`] for direct QUIC arrivals and
///   [`ArrivalKind::Relay`] for relay-carried QUIC arrivals.
/// - Immediately releases the handshake admission slot as soon as mutual TLS
///   1.3 and post-handshake invariant checks succeed; established connections
///   hold zero handshake slots.
pub async fn accept_quic_incoming(
    admission: &ServingHandshakeAdmission,
    kind: ArrivalKind,
    tls_config: &QuicTlsServerConfig,
    incoming: Incoming,
    options: QuicAcceptOptions,
) -> Result<EstablishedQuicConnection, QuicServingHandshakeError> {
    // Check address validation on every arrival BEFORE acquiring a handshake
    // slot, constructing TLS state, or scheduling signing (RFC 9000 §8.1; #1183).
    let incoming = match screen_quic_incoming(incoming, options.address_validation) {
        QuicIncomingScreen::Admit(incoming) => *incoming,
        QuicIncomingScreen::RetrySent => return Err(QuicServingHandshakeError::RetrySent),
        QuicIncomingScreen::UnvalidatedIgnored => {
            return Err(QuicServingHandshakeError::UnvalidatedIgnored);
        }
    };
    if let Some(opening) = options.carried_opening_duration {
        admission.record_carried_opening(opening);
    }
    let slot = match admission.try_acquire_slot(kind, options.enclosing_deadline) {
        Ok(slot) => slot,
        Err(shed) => {
            incoming.refuse();
            return Err(QuicServingHandshakeError::Shed(shed));
        }
    };
    accept_screened_quic_with_slot(admission, slot, tls_config, incoming, options).await
}

/// Accepts an incoming QUIC connection using a pre-acquired [`HandshakeSlot`],
/// allowing callers to shed excess arrivals synchronously before spawning a
/// per-handshake task.
pub async fn accept_quic_with_slot(
    admission: &ServingHandshakeAdmission,
    slot: HandshakeSlot,
    tls_config: &QuicTlsServerConfig,
    incoming: Incoming,
    options: QuicAcceptOptions,
) -> Result<EstablishedQuicConnection, QuicServingHandshakeError> {
    let incoming = match screen_quic_incoming(incoming, options.address_validation) {
        QuicIncomingScreen::Admit(incoming) => *incoming,
        QuicIncomingScreen::RetrySent => {
            slot.finish_failed(HandshakeFailureKind::TransportFailed);
            return Err(QuicServingHandshakeError::RetrySent);
        }
        QuicIncomingScreen::UnvalidatedIgnored => {
            slot.finish_failed(HandshakeFailureKind::TransportFailed);
            return Err(QuicServingHandshakeError::UnvalidatedIgnored);
        }
    };
    accept_screened_quic_with_slot(admission, slot, tls_config, incoming, options).await
}

async fn accept_screened_quic_with_slot(
    admission: &ServingHandshakeAdmission,
    slot: HandshakeSlot,
    tls_config: &QuicTlsServerConfig,
    incoming: Incoming,
    options: QuicAcceptOptions,
) -> Result<EstablishedQuicConnection, QuicServingHandshakeError> {
    let kind = slot.kind();
    let clock = Arc::clone(&admission.config().clock);
    let deadline = slot.enclosing_deadline();
    let slot_cancel = slot.cancel_token();
    let cancel_link = options.external_cancel.as_ref().and_then(|ext| {
        let linked = slot_cancel.clone();
        ext.register(move || linked.cancel())
    });

    let per_incoming_tls = match tls_config.for_sign_context(slot.sign_context()) {
        Ok(cfg) => cfg,
        Err(err) => {
            drop(cancel_link);
            slot.finish_failed(HandshakeFailureKind::TransportFailed);
            incoming.refuse();
            return Err(QuicServingHandshakeError::Config(err));
        }
    };
    let failure_latch = per_incoming_tls.failure_latch();
    let noq_server_cfg =
        Arc::new(per_incoming_tls.into_noq_server_config_with_transport(options.transport_config));

    let connecting = match incoming.accept_with(noq_server_cfg) {
        Ok(connecting) => connecting,
        Err(conn_err) => {
            drop(cancel_link);
            let failure_kind = classify_serving_error(
                &conn_err,
                failure_latch.get(),
                slot_cancel.is_cancelled(),
                clock.now() >= deadline,
            );
            slot.finish_failed(failure_kind);
            return Err(map_serving_error(failure_kind, conn_err));
        }
    };

    let outcome =
        DriveQuicHandshake::new(connecting, slot_cancel.clone(), Some(deadline), clock).await;
    drop(cancel_link);

    let connection = match outcome {
        DriveOutcome::Connected(conn) => conn,
        DriveOutcome::TimedOut => {
            slot.finish_failed(HandshakeFailureKind::TimedOut);
            return Err(QuicServingHandshakeError::TimedOut);
        }
        DriveOutcome::Cancelled => {
            slot.finish_failed(HandshakeFailureKind::Cancelled);
            return Err(QuicServingHandshakeError::Cancelled);
        }
        DriveOutcome::Failed(conn_err) => {
            let failure_kind = classify_serving_error(
                &conn_err,
                failure_latch.get(),
                slot_cancel.is_cancelled(),
                admission.config().clock.now() >= deadline,
            );
            slot.finish_failed(failure_kind);
            return Err(map_serving_error(failure_kind, conn_err));
        }
    };

    let authenticated = match extract_completed_peer_facts(&connection) {
        Ok(facts) => facts,
        Err(err) => {
            connection.close(0u32.into(), b"auth invariant failed");
            slot.finish_failed(HandshakeFailureKind::AuthRefused);
            return Err(QuicServingHandshakeError::AuthInvariant(err));
        }
    };

    // Immediately release the handshake slot on establishment; established
    // traffic holds zero handshake slots.
    let established = slot.into_established();
    Ok(EstablishedQuicConnection {
        connection,
        authenticated,
        kind,
        _established: established,
    })
}

/// Dials a QUIC v1 connection with an explicit per-job [`SignContext`]
/// (origin, carried enclosing deadline, and cancellation token) and clock.
///
/// - Use [`shaman_identity::SignOrigin::Local`] for locally initiated pairing
///   and remote connections.
/// - Use [`shaman_identity::SignOrigin::Inbound`] when dialling out to accept
///   a join requested through a relay so relay requests never claim local
///   signing priority.
/// - Dropping the returned future cancels the attempt's child
///   [`SignCancelToken`] and closes the in-progress QUIC connection
///   immediately, releasing any queued client signing job.
pub async fn connect_quic_with_context(
    endpoint: &Endpoint,
    pinned: &QuicPinnedClient,
    addr: SocketAddr,
    server_name: &str,
    options: QuicConnectOptions,
) -> Result<EstablishedQuicClientConnection, QuicClientConnectError> {
    connect_quic_with_context_detailed(endpoint, pinned, addr, server_name, options)
        .await
        .0
}

pub(crate) async fn connect_quic_with_context_detailed(
    endpoint: &Endpoint,
    pinned: &QuicPinnedClient,
    addr: SocketAddr,
    server_name: &str,
    options: QuicConnectOptions,
) -> (
    Result<EstablishedQuicClientConnection, QuicClientConnectError>,
    crate::signing::QuicSignFailureLatch,
) {
    let empty_latch = crate::signing::QuicSignFailureLatch::new();
    let QuicConnectOptions {
        transport_config,
        sign_context,
        clock,
    } = options;
    let clock = clock.unwrap_or_else(|| Arc::new(SystemSigningClock));
    if sign_context.cancel.is_cancelled() {
        return (Err(QuicClientConnectError::Cancelled), empty_latch);
    }
    if let Some(deadline) = sign_context.enclosing_deadline
        && clock.now() >= deadline
    {
        return (Err(QuicClientConnectError::TimedOut), empty_latch);
    }

    let (attempt_cancel, _parent_link) = sign_context.cancel.linked_child();
    let attempt_ctx = SignContext {
        origin: sign_context.origin,
        enclosing_deadline: sign_context.enclosing_deadline,
        cancel: attempt_cancel.clone(),
    };

    let attempt = match pinned.for_attempt_with_context(attempt_ctx) {
        Ok(attempt) => attempt,
        Err(err) => return (Err(QuicClientConnectError::Config(err)), empty_latch),
    };
    let expected_pin = attempt.config.expected_pin();
    let failure_latch = attempt.failure_latch.clone();
    let (client_cfg, verifier) = attempt.into_noq_client_config_with_transport(transport_config);

    let connecting = match endpoint.connect_with(client_cfg, addr, server_name) {
        Ok(connecting) => connecting,
        Err(err) => return (Err(QuicClientConnectError::Connect(err)), failure_latch),
    };

    let deadline = sign_context.enclosing_deadline;
    let outcome = DriveQuicHandshake::new(
        connecting,
        attempt_cancel.clone(),
        deadline,
        Arc::clone(&clock),
    )
    .await;

    let connection = match outcome {
        DriveOutcome::Connected(conn) => conn,
        DriveOutcome::TimedOut => return (Err(QuicClientConnectError::TimedOut), failure_latch),
        DriveOutcome::Cancelled => return (Err(QuicClientConnectError::Cancelled), failure_latch),
        DriveOutcome::Failed(conn_err) => {
            if failure_latch.get() == QuicSignFailureKind::TimedOut
                || deadline.is_some_and(|d| clock.now() >= d)
            {
                return (Err(QuicClientConnectError::TimedOut), failure_latch);
            }
            if failure_latch.get() == QuicSignFailureKind::Cancelled
                || attempt_cancel.is_cancelled()
            {
                return (Err(QuicClientConnectError::Cancelled), failure_latch);
            }
            if let Some(failure) = verifier.last_failure() {
                return (
                    Err(QuicClientConnectError::PeerAuth {
                        failure: Box::new(failure),
                        connection: conn_err,
                    }),
                    failure_latch,
                );
            }
            return (
                Err(QuicClientConnectError::Connection(conn_err)),
                failure_latch,
            );
        }
    };

    let authenticated = match extract_completed_server_facts(&connection, &expected_pin) {
        Ok(facts) => facts,
        Err(err) => {
            connection.close(0u32.into(), b"server auth invariant failed");
            return (
                Err(QuicClientConnectError::AuthInvariant(err)),
                failure_latch,
            );
        }
    };

    (
        Ok(EstablishedQuicClientConnection {
            connection,
            authenticated,
            verifier,
        }),
        failure_latch,
    )
}

enum DriveOutcome {
    Connected(Connection),
    TimedOut,
    Cancelled,
    Failed(ConnectionError),
}

/// Drop-safe future driving `noq::Connecting` raced against `SignCancelToken`
/// and an optional [`SigningClock`] deadline without requiring Tokio's real-time
/// sleep (so deterministic [`shaman_identity::FakeSigningClock`] tests fire
/// immediately without sleeps).
struct DriveQuicHandshake {
    connecting: Option<noq::Connecting>,
    cancel: SignCancelToken,
    deadline: Option<Instant>,
    clock: Arc<dyn SigningClock>,
    cancel_waker: Option<Arc<Mutex<Waker>>>,
    cancel_reg: Option<CancelRegistration>,
    deadline_reg: Option<DeadlineRegistration>,
    finished: bool,
}

impl DriveQuicHandshake {
    fn new(
        connecting: noq::Connecting,
        cancel: SignCancelToken,
        deadline: Option<Instant>,
        clock: Arc<dyn SigningClock>,
    ) -> Self {
        Self {
            connecting: Some(connecting),
            cancel,
            deadline,
            clock,
            cancel_waker: None,
            cancel_reg: None,
            deadline_reg: None,
            finished: false,
        }
    }

    fn cleanup(&mut self, cancel_on_abort: bool) {
        self.cancel_reg = None;
        self.deadline_reg = None;
        // Drop `Connecting` before signalling cancel so `noq`'s ConnectionRef::drop
        // immediately initiates `implicit_close` -> `cancel_handshake()`.
        self.connecting = None;
        if cancel_on_abort {
            self.cancel.cancel();
        }
        self.finished = true;
    }
}

impl Drop for DriveQuicHandshake {
    fn drop(&mut self) {
        if !self.finished {
            self.cleanup(true);
        }
    }
}

impl Future for DriveQuicHandshake {
    type Output = DriveOutcome;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();

        if this.cancel.is_cancelled() {
            this.cleanup(true);
            return Poll::Ready(DriveOutcome::Cancelled);
        }
        if let Some(deadline) = this.deadline
            && this.clock.now() >= deadline
        {
            this.cleanup(true);
            return Poll::Ready(DriveOutcome::TimedOut);
        }

        // Register/update wakeups before polling `connecting` so cancellations
        // and clock advances wake this task immediately.
        let slot = this
            .cancel_waker
            .get_or_insert_with(|| Arc::new(Mutex::new(cx.waker().clone())))
            .clone();
        {
            let mut guard = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.will_wake(cx.waker()) {
                *guard = cx.waker().clone();
            }
        }
        if this.cancel_reg.is_none() {
            let waker_slot = Arc::clone(&slot);
            this.cancel_reg = this.cancel.register(move || {
                waker_slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .wake_by_ref();
            });
        }
        if let Some(deadline) = this.deadline {
            this.clock
                .register_deadline_waker(&mut this.deadline_reg, deadline, cx.waker());
        }

        // Re-check after registering wakeups to close any race window.
        if this.cancel.is_cancelled() {
            this.cleanup(true);
            return Poll::Ready(DriveOutcome::Cancelled);
        }
        if let Some(deadline) = this.deadline
            && this.clock.now() >= deadline
        {
            this.cleanup(true);
            return Poll::Ready(DriveOutcome::TimedOut);
        }

        let Some(connecting) = this.connecting.as_mut() else {
            this.cleanup(false);
            return Poll::Ready(DriveOutcome::Cancelled);
        };

        match Pin::new(connecting).poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(conn)) => {
                this.cleanup(false);
                Poll::Ready(DriveOutcome::Connected(conn))
            }
            Poll::Ready(Err(err)) => {
                this.cleanup(false);
                Poll::Ready(DriveOutcome::Failed(err))
            }
        }
    }
}

fn classify_serving_error(
    conn_err: &ConnectionError,
    sign_failure: QuicSignFailureKind,
    cancelled: bool,
    deadline_expired: bool,
) -> HandshakeFailureKind {
    match sign_failure {
        QuicSignFailureKind::TimedOut => return HandshakeFailureKind::TimedOut,
        QuicSignFailureKind::Cancelled => return HandshakeFailureKind::Cancelled,
        QuicSignFailureKind::Other | QuicSignFailureKind::None => {}
    }
    if deadline_expired {
        return HandshakeFailureKind::TimedOut;
    }
    if cancelled {
        return HandshakeFailureKind::Cancelled;
    }
    if sign_failure == QuicSignFailureKind::Other {
        return HandshakeFailureKind::TransportFailed;
    }
    if is_quic_tls_auth_error(conn_err) {
        HandshakeFailureKind::AuthRefused
    } else {
        HandshakeFailureKind::TransportFailed
    }
}

fn map_serving_error(
    kind: HandshakeFailureKind,
    conn_err: ConnectionError,
) -> QuicServingHandshakeError {
    match kind {
        HandshakeFailureKind::TimedOut => QuicServingHandshakeError::TimedOut,
        HandshakeFailureKind::Cancelled => QuicServingHandshakeError::Cancelled,
        HandshakeFailureKind::AuthRefused | HandshakeFailureKind::TransportFailed => {
            QuicServingHandshakeError::Connection(conn_err)
        }
    }
}

fn is_quic_tls_auth_error(err: &ConnectionError) -> bool {
    let ConnectionError::TransportError(transport) = err else {
        return false;
    };
    let Some(tls_err) = transport
        .crypto
        .as_deref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
    else {
        return false;
    };
    matches!(
        tls_err,
        rustls::Error::InvalidCertificate(_)
            | rustls::Error::NoCertificatesPresented
            | rustls::Error::AlertReceived(_)
            | rustls::Error::DecryptError
    )
}
