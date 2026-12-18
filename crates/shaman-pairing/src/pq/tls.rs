//! Post-quantum mutual TLS 1.3 signing, certificate verifiers, config builders,
//! and typed authenticated connection extractors (ADR-0108, ADR-0115, ADR-0117).
//!
//! Enforces:
//! - TLS 1.3 only, 256-bit AEAD suites only, `X25519MLKEM768` key exchange only
//!   (no classical fallback or retry).
//! - Mandatory fresh mutual authentication (`client_auth_mandatory = true`,
//!   no resumption, zero TLS 1.3 tickets, zero early data).
//! - Single RFC 9925 unsigned leaf (`<= 4096` DER bytes) on both roles carrying
//!   the mandatory critical Shaman extension.
//! - Client verifies serving pin, `CertificateVerify`, and `Finished` before
//!   sending its leaf or disclosing any enrolment token.
//! - Server checks leaf bounds, identity validity, and peer/revocation/invite
//!   eligibility before expensive client signature verification.

use std::{
    fmt,
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context as TaskContext, Poll, Wake, Waker},
    time::Instant,
};

use anyhow::{Context, Result};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, DistinguishedName,
    Error as TlsError, HandshakeKind, NamedGroup, ProtocolVersion, ServerConfig, ServerConnection,
    SignatureAlgorithm, SignatureScheme,
    client::{
        ResolvesClientCert, Resumption,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    pki_types::{CertificateDer, ServerName, SubjectPublicKeyInfoDer, UnixTime},
    server::{
        ClientHello, NoServerSessionStorage, ResolvesServerCert,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
    sign::{CertifiedKey, SingleCertAndKey},
};
use shaman_identity::{
    CancelRegistration, CanonicalIdentity, DeadlineRegistration, DecodeError, Fingerprint,
    IdentitySigner, SignCancelToken, SignContext, SignOrigin, SigningClock, SystemSigningClock,
    VerifyError, current_sign_context, with_sign_context,
};
use shaman_tls::{PQ_SIGNATURE_SCHEMES, pq_pairing_provider, rustls_signature_scheme};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::{TlsAcceptor, TlsConnector};

use super::leaf::{LeafError, LeafRole, build_client_leaf, build_server_leaf, parse_unsigned_leaf};
use crate::{MULTIPLEXED, invite_v2::InviteToken};

/// Structured failure class from peer authentication during a PQ mTLS handshake.
///
/// Separates unsupported future/legacy identities, structurally damaged leaves,
/// wrong pins, ineligible peers, and failed cryptographic proofs so diagnostics
/// never conflate unsupported identities with invalid proofs (ADR-0115).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerAuthFailure {
    /// Well-formed leaf declaring an unsupported format, strategy, algorithm, or combination.
    Unsupported(DecodeError),
    /// Oversized, chained, non-RFC-9925, malformed DER, bad extension, or damaged key.
    Damaged(LeafError),
    /// Valid identity whose full 32-byte fingerprint did not match the expected pin.
    WrongPin {
        expected: Fingerprint,
        actual: Fingerprint,
    },
    /// Valid identity that is not an enrolled peer, revoked tombstone, or eligible invite presenter.
    NotEligible,
    /// Identity and pin/eligibility matched, but `CertificateVerify` proof failed.
    FailedProof(VerifyError),
}

impl fmt::Display for PeerAuthFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(err) => write!(f, "unsupported peer identity: {err}"),
            Self::Damaged(err) => write!(f, "damaged peer leaf: {err}"),
            Self::WrongPin { expected, actual } => {
                write!(
                    f,
                    "wrong peer identity pin: expected {expected}, got {actual}"
                )
            }
            Self::NotEligible => f.write_str("peer identity is not eligible"),
            Self::FailedProof(err) => write!(f, "peer identity proof failed: {err}"),
        }
    }
}

impl std::error::Error for PeerAuthFailure {}

impl From<LeafError> for PeerAuthFailure {
    fn from(err: LeafError) -> Self {
        match err {
            LeafError::UnsupportedIdentity(decode) => Self::Unsupported(decode),
            other => Self::Damaged(other),
        }
    }
}

fn leaf_error_to_tls(err: LeafError) -> TlsError {
    match err {
        LeafError::UnsupportedIdentity(_) => {
            TlsError::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
        }
        _ => TlsError::InvalidCertificate(CertificateError::BadEncoding),
    }
}

/// Adapts a [`shaman_identity::IdentitySigner`] to `rustls::sign::SigningKey`
/// and `rustls::sign::Signer`, signing exclusively with the single TLS 1.3
/// signature scheme bound to the signer's canonical identity and threading the
/// active [`SignContext`] (or role default [`SignOrigin`]) into the shared
/// bounded signing scheduler.
#[derive(Clone, Debug)]
struct PqTlsSigningKey {
    signer: IdentitySigner,
    default_origin: SignOrigin,
}

impl PqTlsSigningKey {
    fn new(signer: IdentitySigner, default_origin: SignOrigin) -> Self {
        Self {
            signer,
            default_origin,
        }
    }
}

impl rustls::sign::SigningKey for PqTlsSigningKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn rustls::sign::Signer>> {
        let scheme = rustls_signature_scheme(self.signer.tls_scheme());
        offered
            .contains(&scheme)
            .then(|| Box::new(self.clone()) as Box<dyn rustls::sign::Signer>)
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::Unknown(0)
    }

    fn public_key(&self) -> Option<SubjectPublicKeyInfoDer<'_>> {
        Some(SubjectPublicKeyInfoDer::from(
            self.signer.identity().spki_der(),
        ))
    }
}

impl rustls::sign::Signer for PqTlsSigningKey {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, TlsError> {
        let ctx = current_sign_context().unwrap_or_else(|| SignContext::new(self.default_origin));
        self.signer
            .sign_with_context(message, &ctx)
            .map_err(|err| TlsError::General(err.to_string()))
    }

    fn scheme(&self) -> SignatureScheme {
        rustls_signature_scheme(self.signer.tls_scheme())
    }
}

/// Builds a `rustls` [`CertifiedKey`] carrying a single RFC 9925 unsigned leaf
/// for a Serving Server backed by `signer` (defaults to [`SignOrigin::Inbound`]).
pub fn certified_server_leaf(signer: &IdentitySigner) -> Arc<CertifiedKey> {
    let leaf = build_server_leaf(signer.identity());
    Arc::new(CertifiedKey::new(
        vec![leaf],
        Arc::new(PqTlsSigningKey::new(signer.clone(), SignOrigin::Inbound)),
    ))
}

/// Builds a `rustls` [`CertifiedKey`] carrying a single RFC 9925 unsigned leaf
/// for a Peer client backed by `signer` (carrying `enrollment_token` in its
/// CommonName only during enrolment; defaults to [`SignOrigin::Local`]).
pub fn certified_client_leaf(
    signer: &IdentitySigner,
    enrollment_token: Option<&InviteToken>,
) -> Arc<CertifiedKey> {
    let leaf = build_client_leaf(signer.identity(), enrollment_token);
    Arc::new(CertifiedKey::new(
        vec![leaf],
        Arc::new(PqTlsSigningKey::new(signer.clone(), SignOrigin::Local)),
    ))
}

/// Builds a `rustls` [`CertifiedKey`] from an explicit leaf certificate and
/// `signer`, for negative tests that substitute or tamper with the presented leaf.
#[cfg(any(test, feature = "test-support"))]
pub fn certified_custom_leaf(
    leaf: CertificateDer<'static>,
    signer: &IdentitySigner,
) -> Arc<CertifiedKey> {
    Arc::new(CertifiedKey::new(
        vec![leaf],
        Arc::new(PqTlsSigningKey::new(signer.clone(), SignOrigin::Local)),
    ))
}

/// Shared forwarding waker bridging an async task's [`Waker`] across
/// `tokio::task::spawn_blocking` handshake polls without requiring a
/// multithreaded Tokio runtime.
struct HandshakeForwardWaker {
    waker: StdMutex<Waker>,
    woken: AtomicBool,
}

impl Wake for HandshakeForwardWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, Ordering::Release);
        self.waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .wake_by_ref();
    }
}

enum HandshakePollState<F, O> {
    Idle(Option<F>),
    Polling(tokio::task::JoinHandle<(F, Poll<io::Result<O>>)>),
    Done,
}

/// Drives a synchronous-signing `tokio_rustls` handshake future (`Accept` or
/// `Connect`) by polling each handshake step on Tokio's blocking pool with
/// [`with_sign_context`] installed.
///
/// - Works identically on `current_thread` and `multi_thread` Tokio runtimes
///   (zero `rt-multi-thread` requirement).
/// - Keeps unrelated async I/O and timers completely responsive even while a
///   hardware signing call blocks or stalls.
/// - Cancels the handshake's [`SignCancelToken`] immediately on drop
///   (disconnect, enclosing timeout, or shutdown), freeing waiting signing
///   capacity and unblocking the synchronous `rustls` wait at once.
struct PqTlsHandshake<F, O> {
    state: HandshakePollState<F, O>,
    context: SignContext,
    cancel: SignCancelToken,
    _parent_link: Option<CancelRegistration>,
    cancel_wake_reg: Option<CancelRegistration>,
    deadline_reg: Option<DeadlineRegistration>,
    forward_waker: Option<Arc<HandshakeForwardWaker>>,
}

impl<F, O> PqTlsHandshake<F, O> {
    fn new(future: F, parent_context: SignContext) -> Self {
        let (cancel, parent_link) = parent_context.cancel.linked_child();
        let context = SignContext {
            origin: parent_context.origin,
            enclosing_deadline: parent_context.enclosing_deadline,
            cancel: cancel.clone(),
        };
        Self {
            state: HandshakePollState::Idle(Some(future)),
            context,
            cancel,
            _parent_link: parent_link,
            cancel_wake_reg: None,
            deadline_reg: None,
            forward_waker: None,
        }
    }

    fn disarm_wakeups(&mut self) {
        self.cancel_wake_reg = None;
        self.deadline_reg = None;
    }
}

impl<F, O> Drop for PqTlsHandshake<F, O> {
    fn drop(&mut self) {
        self.disarm_wakeups();
        self.cancel.cancel();
    }
}

impl<F, O> Future for PqTlsHandshake<F, O>
where
    F: Future<Output = io::Result<O>> + Unpin + Send + 'static,
    O: Send + 'static,
{
    type Output = io::Result<O>;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let forward = this
            .forward_waker
            .get_or_insert_with(|| {
                Arc::new(HandshakeForwardWaker {
                    waker: StdMutex::new(cx.waker().clone()),
                    woken: AtomicBool::new(false),
                })
            })
            .clone();
        {
            let mut slot = forward
                .waker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !slot.will_wake(cx.waker()) {
                *slot = cx.waker().clone();
            }
        }

        // Arm cancellation and deadline wakeups across socket I/O waits (not only
        // after `Signer::sign` starts) so a silent peer never stalls past
        // `cancel` or `enclosing_deadline`.
        if this.cancel_wake_reg.is_none() && !this.cancel.is_cancelled() {
            let forward_for_cancel = Arc::clone(&forward);
            this.cancel_wake_reg = this
                .cancel
                .register(move || forward_for_cancel.wake_by_ref());
        }
        if let Some(deadline) = this.context.enclosing_deadline
            && Instant::now() < deadline
        {
            let timer_waker = Waker::from(Arc::clone(&forward));
            SystemSigningClock.register_deadline_waker(
                &mut this.deadline_reg,
                deadline,
                &timer_waker,
            );
        }

        loop {
            match &mut this.state {
                HandshakePollState::Idle(slot) => {
                    if this.context.cancel.is_cancelled() {
                        this.disarm_wakeups();
                        this.state = HandshakePollState::Done;
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::Interrupted,
                            "TLS handshake cancelled",
                        )));
                    }
                    if let Some(deadline) = this.context.enclosing_deadline
                        && Instant::now() >= deadline
                    {
                        this.disarm_wakeups();
                        this.cancel.cancel();
                        this.state = HandshakePollState::Done;
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "TLS handshake deadline expired",
                        )));
                    }
                    let Some(mut fut) = slot.take() else {
                        this.disarm_wakeups();
                        this.state = HandshakePollState::Done;
                        return Poll::Ready(Err(io::Error::other(
                            "TLS handshake polled after completion",
                        )));
                    };
                    forward.woken.store(false, Ordering::Release);
                    let waker = Waker::from(Arc::clone(&forward));
                    let ctx = this.context.clone();
                    let handle = tokio::task::spawn_blocking(move || {
                        let poll = with_sign_context(&ctx, || {
                            let mut task_cx = TaskContext::from_waker(&waker);
                            Pin::new(&mut fut).poll(&mut task_cx)
                        });
                        (fut, poll)
                    });
                    this.state = HandshakePollState::Polling(handle);
                }
                HandshakePollState::Polling(handle) => match Pin::new(handle).poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Ok((_fut, Poll::Ready(result)))) => {
                        this.disarm_wakeups();
                        this.state = HandshakePollState::Done;
                        return Poll::Ready(result);
                    }
                    Poll::Ready(Ok((fut, Poll::Pending))) => {
                        this.state = HandshakePollState::Idle(Some(fut));
                        if this.context.cancel.is_cancelled() {
                            this.disarm_wakeups();
                            this.state = HandshakePollState::Done;
                            return Poll::Ready(Err(io::Error::new(
                                io::ErrorKind::Interrupted,
                                "TLS handshake cancelled",
                            )));
                        }
                        if let Some(deadline) = this.context.enclosing_deadline
                            && Instant::now() >= deadline
                        {
                            this.disarm_wakeups();
                            this.cancel.cancel();
                            this.state = HandshakePollState::Done;
                            return Poll::Ready(Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "TLS handshake deadline expired",
                            )));
                        }
                        if !forward.woken.swap(false, Ordering::AcqRel) {
                            return Poll::Pending;
                        }
                    }
                    Poll::Ready(Err(join_err)) => {
                        this.disarm_wakeups();
                        this.state = HandshakePollState::Done;
                        return Poll::Ready(Err(io::Error::other(format!(
                            "TLS handshake worker aborted: {join_err}"
                        ))));
                    }
                },
                HandshakePollState::Done => {
                    this.disarm_wakeups();
                    return Poll::Ready(Err(io::Error::other(
                        "TLS handshake polled after completion",
                    )));
                }
            }
        }
    }
}

/// Accepts a post-quantum mutual TLS 1.3 connection while threading `context`
/// (origin, enclosing deadline, and drop-triggered cancellation) into
/// synchronous `rustls::sign::Signer::sign` without blocking the Tokio event
/// loop (works on both `current_thread` and `multi_thread` runtimes).
pub async fn pq_tls_accept_with_context<IO>(
    acceptor: &TlsAcceptor,
    io: IO,
    context: SignContext,
) -> io::Result<tokio_rustls::server::TlsStream<IO>>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    PqTlsHandshake::new(acceptor.accept(io), context).await
}

/// Finishes a pre-parsed [`tokio_rustls::StartHandshake`] while threading
/// `context` into synchronous PQ signing without blocking the Tokio event loop.
pub async fn pq_tls_finish_handshake_with_context<IO>(
    start: tokio_rustls::StartHandshake<IO>,
    config: Arc<ServerConfig>,
    context: SignContext,
) -> io::Result<tokio_rustls::server::TlsStream<IO>>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    PqTlsHandshake::new(start.into_stream(config), context).await
}

/// Connects a post-quantum mutual TLS 1.3 client while threading `context`
/// (origin, enclosing deadline, and drop-triggered cancellation) into
/// synchronous `rustls::sign::Signer::sign` without blocking the Tokio event
/// loop (works on both `current_thread` and `multi_thread` runtimes).
pub async fn pq_tls_connect_with_context<IO>(
    connector: &TlsConnector,
    domain: ServerName<'static>,
    io: IO,
    context: SignContext,
) -> io::Result<tokio_rustls::client::TlsStream<IO>>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    PqTlsHandshake::new(connector.connect(domain, io), context).await
}

/// Server certificate resolver that resolves a Serving identity only when the
/// client offered HTTP/2 (`h2`) ALPN, matching carried Relay connection rules.
#[derive(Debug)]
struct MultiplexedServerCert(Arc<CertifiedKey>);

impl ResolvesServerCert for MultiplexedServerCert {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let multiplexed = client_hello
            .alpn()
            .is_some_and(|mut protocols| protocols.any(|protocol| protocol == MULTIPLEXED));
        multiplexed.then(|| self.0.clone())
    }
}

/// Client-side `ServerCertVerifier` pinning a Serving Server's full 32-byte
/// canonical identity fingerprint over RFC 9925 unsigned leaves.
///
/// Created fresh per connection attempt by `PinnedTls::for_attempt` so
/// `last_failure()` belongs strictly to that single handshake attempt.
pub struct PqPinnedServerVerifier {
    expected_pin: Fingerprint,
    last_failure: StdMutex<Option<PeerAuthFailure>>,
    cert_verified_count: AtomicU64,
    sig_verified_count: AtomicU64,
}

impl PqPinnedServerVerifier {
    /// Creates a verifier pinning `expected_pin`.
    pub fn new(expected_pin: Fingerprint) -> Self {
        Self {
            expected_pin,
            last_failure: StdMutex::new(None),
            cert_verified_count: AtomicU64::new(0),
            sig_verified_count: AtomicU64::new(0),
        }
    }

    /// The pinned full 32-byte serving fingerprint.
    pub const fn expected_pin(&self) -> Fingerprint {
        self.expected_pin
    }

    /// The structured authentication failure recorded for this verifier's
    /// attempt, if any.
    pub fn last_failure(&self) -> Option<PeerAuthFailure> {
        self.last_failure
            .lock()
            .expect("verifier failure lock is not poisoned")
            .clone()
    }

    /// How many times `verify_server_cert` succeeded.
    pub fn cert_verified_count(&self) -> u64 {
        self.cert_verified_count.load(Ordering::Acquire)
    }

    /// How many times `verify_tls13_signature` succeeded.
    pub fn sig_verified_count(&self) -> u64 {
        self.sig_verified_count.load(Ordering::Acquire)
    }

    fn record_failure(&self, failure: PeerAuthFailure) {
        *self
            .last_failure
            .lock()
            .expect("verifier failure lock is not poisoned") = Some(failure);
    }
}

impl fmt::Debug for PqPinnedServerVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PqPinnedServerVerifier")
            .field("expected_pin", &self.expected_pin)
            .finish()
    }
}

impl ServerCertVerifier for PqPinnedServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let parsed = match parse_unsigned_leaf(end_entity, intermediates, LeafRole::Server) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.record_failure(PeerAuthFailure::from(err));
                return Err(leaf_error_to_tls(err));
            }
        };
        if let Err(shaman_identity::AuthError::WrongPin { expected, actual }) =
            parsed.identity.check_pin(&self.expected_pin)
        {
            self.record_failure(PeerAuthFailure::WrongPin { expected, actual });
            return Err(TlsError::InvalidCertificate(
                CertificateError::UnknownIssuer,
            ));
        }
        self.cert_verified_count.fetch_add(1, Ordering::AcqRel);
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Err(TlsError::General("TLS 1.3 is required".to_owned()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        let parsed = match parse_unsigned_leaf(cert, &[], LeafRole::Server) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.record_failure(PeerAuthFailure::from(err));
                return Err(leaf_error_to_tls(err));
            }
        };
        if let Err(shaman_identity::AuthError::WrongPin { expected, actual }) =
            parsed.identity.check_pin(&self.expected_pin)
        {
            self.record_failure(PeerAuthFailure::WrongPin { expected, actual });
            return Err(TlsError::InvalidCertificate(
                CertificateError::UnknownIssuer,
            ));
        }
        if let Err(err) =
            parsed
                .identity
                .verify_with_tls_scheme(u16::from(dss.scheme), message, dss.signature())
        {
            self.record_failure(PeerAuthFailure::FailedProof(err));
            return Err(TlsError::InvalidCertificate(CertificateError::BadSignature));
        }
        self.sig_verified_count.fetch_add(1, Ordering::AcqRel);
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        PQ_SIGNATURE_SCHEMES.to_vec()
    }
}

/// Server-side pre-proof eligibility policy evaluated during `verify_client_cert`,
/// BEFORE expensive post-quantum client signature verification.
///
/// Eligibility grants nothing on its own; all application access and durable
/// changes remain gated on completed TLS proof and post-handshake checks.
pub trait ClientEligibility: Send + Sync + fmt::Debug {
    fn is_eligible(
        &self,
        identity: &CanonicalIdentity,
        enrollment_token: Option<&InviteToken>,
    ) -> bool;
}

/// Server-side `ClientCertVerifier` enforcing mandatory mutual TLS 1.3 with
/// single RFC 9925 unsigned client leaves, pre-proof eligibility checks, and
/// post-quantum `CertificateVerify` verification.
pub struct PqClientVerifier {
    eligibility: Arc<dyn ClientEligibility>,
    last_failure: StdMutex<Option<PeerAuthFailure>>,
    eligibility_checks: AtomicU64,
    signature_verifications: AtomicU64,
}

impl PqClientVerifier {
    pub fn new(eligibility: Arc<dyn ClientEligibility>) -> Self {
        Self {
            eligibility,
            last_failure: StdMutex::new(None),
            eligibility_checks: AtomicU64::new(0),
            signature_verifications: AtomicU64::new(0),
        }
    }

    /// The most recent structured authentication failure, if any.
    pub fn last_failure(&self) -> Option<PeerAuthFailure> {
        self.last_failure
            .lock()
            .expect("verifier failure lock is not poisoned")
            .clone()
    }

    /// How many times `verify_client_cert` checked eligibility.
    pub fn eligibility_checks(&self) -> u64 {
        self.eligibility_checks.load(Ordering::Acquire)
    }

    /// How many times `verify_tls13_signature` ran expensive client verification.
    pub fn signature_verifications(&self) -> u64 {
        self.signature_verifications.load(Ordering::Acquire)
    }

    fn record_failure(&self, failure: PeerAuthFailure) {
        *self
            .last_failure
            .lock()
            .expect("verifier failure lock is not poisoned") = Some(failure);
    }
}

impl fmt::Debug for PqClientVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PqClientVerifier")
            .field("eligibility", &self.eligibility)
            .finish()
    }
}

impl ClientCertVerifier for PqClientVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, TlsError> {
        let parsed = match parse_unsigned_leaf(end_entity, intermediates, LeafRole::Client) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.record_failure(PeerAuthFailure::from(err));
                return Err(leaf_error_to_tls(err));
            }
        };
        self.eligibility_checks.fetch_add(1, Ordering::AcqRel);
        if !self
            .eligibility
            .is_eligible(&parsed.identity, parsed.enrollment_token.as_ref())
        {
            self.record_failure(PeerAuthFailure::NotEligible);
            return Err(TlsError::InvalidCertificate(
                CertificateError::UnknownIssuer,
            ));
        }
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Err(TlsError::General("TLS 1.3 is required".to_owned()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.signature_verifications.fetch_add(1, Ordering::AcqRel);
        let parsed = match parse_unsigned_leaf(cert, &[], LeafRole::Client) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.record_failure(PeerAuthFailure::from(err));
                return Err(leaf_error_to_tls(err));
            }
        };
        if let Err(err) =
            parsed
                .identity
                .verify_with_tls_scheme(u16::from(dss.scheme), message, dss.signature())
        {
            self.record_failure(PeerAuthFailure::FailedProof(err));
            return Err(TlsError::InvalidCertificate(CertificateError::BadSignature));
        }
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        PQ_SIGNATURE_SCHEMES.to_vec()
    }
}

/// Client-side PQ mTLS configuration paired with its verifier for structured
/// diagnostics.
#[derive(Clone)]
pub struct PqClientTls {
    pub config: Arc<ClientConfig>,
    pub verifier: Arc<PqPinnedServerVerifier>,
}

/// Server-side PQ mTLS configuration paired with its verifier for structured
/// diagnostics.
#[derive(Clone)]
pub struct PqServerTls {
    pub config: Arc<ServerConfig>,
    pub verifier: Arc<PqClientVerifier>,
}

/// Builds a fresh-mTLS TLS 1.3 `ClientConfig` pinning `expected_pin`, using
/// `X25519MLKEM768` alone with resumption, early data, and SNI disabled.
pub fn pq_client_config(
    expected_pin: Fingerprint,
    signer: &IdentitySigner,
    enrollment_token: Option<&InviteToken>,
    alpn_protocols: Vec<Vec<u8>>,
) -> Result<PqClientTls> {
    let resolver: Arc<dyn ResolvesClientCert> = Arc::new(SingleCertAndKey::from(
        certified_client_leaf(signer, enrollment_token),
    ));
    pq_client_config_with_resolver(expected_pin, resolver, alpn_protocols)
}

/// Builds a fresh-mTLS TLS 1.3 `ClientConfig` with an explicit
/// [`ResolvesClientCert`], used by tests to observe client certificate
/// resolution (for example, asserting zero token disclosure on wrong pin or
/// `Finished` failure) without duplicating TLS policy.
pub fn pq_client_config_with_resolver(
    expected_pin: Fingerprint,
    resolver: Arc<dyn ResolvesClientCert>,
    alpn_protocols: Vec<Vec<u8>>,
) -> Result<PqClientTls> {
    let verifier = Arc::new(PqPinnedServerVerifier::new(expected_pin));
    let mut tls = ClientConfig::builder_with_provider(pq_pairing_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("choose PQ pairing client TLS 1.3 version")?
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone())
        .with_client_cert_resolver(resolver);
    tls.resumption = Resumption::disabled();
    tls.enable_early_data = false;
    tls.enable_sni = false;
    tls.alpn_protocols = alpn_protocols;
    Ok(PqClientTls {
        config: Arc::new(tls),
        verifier,
    })
}

/// Builds a fresh-mTLS TLS 1.3 `ServerConfig` proving `signer`, requiring
/// mandatory client authentication over `X25519MLKEM768` alone with zero
/// session storage, zero TLS 1.3 tickets, and zero early data (ADR-0108,
/// ADR-0115).
pub fn pq_server_config(
    signer: &IdentitySigner,
    eligibility: Arc<dyn ClientEligibility>,
    alpn_protocols: Vec<Vec<u8>>,
    require_multiplexed_alpn: bool,
) -> Result<PqServerTls> {
    let certified = certified_server_leaf(signer);
    let cert_resolver: Arc<dyn ResolvesServerCert> = if require_multiplexed_alpn {
        Arc::new(MultiplexedServerCert(certified))
    } else {
        Arc::new(SingleCertAndKey::from(certified))
    };
    pq_server_config_with_resolver(cert_resolver, eligibility, alpn_protocols)
}

/// Builds a fresh-mTLS TLS 1.3 `ServerConfig` with an explicit server
/// certificate resolver (for negative leaf/declaration tests).
pub fn pq_server_config_with_resolver(
    cert_resolver: Arc<dyn ResolvesServerCert>,
    eligibility: Arc<dyn ClientEligibility>,
    alpn_protocols: Vec<Vec<u8>>,
) -> Result<PqServerTls> {
    let verifier = Arc::new(PqClientVerifier::new(eligibility));
    let mut tls = ServerConfig::builder_with_provider(pq_pairing_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("choose PQ pairing server TLS 1.3 version")?
        .with_client_cert_verifier(verifier.clone())
        .with_cert_resolver(cert_resolver);
    tls.session_storage = Arc::new(NoServerSessionStorage {});
    tls.send_tls13_tickets = 0;
    tls.max_early_data_size = 0;
    tls.alpn_protocols = alpn_protocols;
    Ok(PqServerTls {
        config: Arc::new(tls),
        verifier,
    })
}

/// Why a completed TLS connection failed post-handshake invariant verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionAuthError {
    HandshakeIncomplete,
    NotTls13,
    NotX25519MlKem768,
    NotFreshHandshake,
    MissingPeerLeaf,
    InvalidPeerLeaf(LeafError),
    WrongServerPin {
        expected: Fingerprint,
        actual: Fingerprint,
    },
}

impl fmt::Display for ConnectionAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HandshakeIncomplete => f.write_str("TLS handshake is not complete"),
            Self::NotTls13 => f.write_str("connection did not negotiate TLS 1.3"),
            Self::NotX25519MlKem768 => f.write_str("connection did not negotiate X25519MLKEM768"),
            Self::NotFreshHandshake => {
                f.write_str("connection did not complete a fresh non-resumed handshake")
            }
            Self::MissingPeerLeaf => f.write_str("connection has no peer leaf certificate"),
            Self::InvalidPeerLeaf(err) => write!(f, "invalid peer leaf on connection: {err}"),
            Self::WrongServerPin { expected, actual } => {
                write!(f, "server pin mismatch: expected {expected}, got {actual}")
            }
        }
    }
}

impl std::error::Error for ConnectionAuthError {}

/// Typed, freshly authenticated client connection carried into Serving routes
/// (including `Prepare` and `Commit`).
///
/// Can only be constructed from a completed TLS 1.3 `ServerConnection` that
/// negotiated `X25519MLKEM768` on a full (non-resumed) handshake and proved a
/// single RFC 9925 unsigned client leaf. Carries the ONLY authoritative
/// enrolment token (from the client leaf's CommonName).
#[derive(Clone)]
pub struct AuthenticatedPeerConnection {
    identity: CanonicalIdentity,
    enrollment_token: Option<InviteToken>,
    arrived_via_wsl: bool,
}

impl AuthenticatedPeerConnection {
    /// Extracts the proven peer identity and optional enrolment token from a
    /// completed `ServerConnection`, re-checking every TLS 1.3 / KEM / fresh /
    /// leaf invariant as defense in depth.
    pub fn from_server_connection(
        conn: &ServerConnection,
        arrived_via_wsl: bool,
    ) -> Result<Self, ConnectionAuthError> {
        if conn.is_handshaking() {
            return Err(ConnectionAuthError::HandshakeIncomplete);
        }
        if conn.protocol_version() != Some(ProtocolVersion::TLSv1_3) {
            return Err(ConnectionAuthError::NotTls13);
        }
        if conn.negotiated_key_exchange_group().map(|g| g.name())
            != Some(NamedGroup::X25519MLKEM768)
        {
            return Err(ConnectionAuthError::NotX25519MlKem768);
        }
        if conn.handshake_kind() != Some(HandshakeKind::Full) {
            return Err(ConnectionAuthError::NotFreshHandshake);
        }
        let Some(certs) = conn.peer_certificates() else {
            return Err(ConnectionAuthError::MissingPeerLeaf);
        };
        let Some((leaf, intermediates)) = certs.split_first() else {
            return Err(ConnectionAuthError::MissingPeerLeaf);
        };
        let parsed = parse_unsigned_leaf(leaf, intermediates, LeafRole::Client)
            .map_err(ConnectionAuthError::InvalidPeerLeaf)?;
        Ok(Self {
            identity: parsed.identity,
            enrollment_token: parsed.enrollment_token,
            arrived_via_wsl,
        })
    }

    /// The proven canonical identity of the connected peer.
    pub fn identity(&self) -> &CanonicalIdentity {
        &self.identity
    }

    /// The full 32-byte BLAKE3-256 fingerprint of the proven peer.
    pub fn fingerprint(&self) -> Fingerprint {
        self.identity.fingerprint()
    }

    /// The authoritative enrolment token from the client leaf's CommonName,
    /// if this connection presented an enrolment leaf.
    pub fn enrollment_token(&self) -> Option<&InviteToken> {
        self.enrollment_token.as_ref()
    }

    /// Whether this connection arrived over the host-only WSL transport.
    pub fn arrived_via_wsl(&self) -> bool {
        self.arrived_via_wsl
    }
}

impl fmt::Debug for AuthenticatedPeerConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthenticatedPeerConnection")
            .field("identity", &self.identity)
            .field("has_enrollment_token", &self.enrollment_token.is_some())
            .field("arrived_via_wsl", &self.arrived_via_wsl)
            .finish()
    }
}

/// Typed, freshly authenticated server connection extracted on the redeeming
/// (client) side after verifying the pinned Serving Server.
#[derive(Clone, Debug)]
pub struct AuthenticatedServerConnection {
    identity: CanonicalIdentity,
}

impl AuthenticatedServerConnection {
    /// Constructs verified server connection facts from an already-completed
    /// mutual TLS 1.3 transport handshake (such as `shaman-quic`'s verified
    /// `CompletedQuicServerFacts`), re-checking exact 32-byte pin equality.
    pub fn from_verified_identity(
        identity: CanonicalIdentity,
        expected_pin: &Fingerprint,
    ) -> Result<Self, ConnectionAuthError> {
        let actual = identity.fingerprint();
        if &actual != expected_pin {
            return Err(ConnectionAuthError::WrongServerPin {
                expected: *expected_pin,
                actual,
            });
        }
        Ok(Self { identity })
    }

    /// Extracts the proven serving identity from a completed `ClientConnection`,
    /// re-checking TLS 1.3, `X25519MLKEM768`, fresh handshake, single RFC 9925
    /// server leaf, and exact 32-byte pin match.
    pub fn from_client_connection(
        conn: &ClientConnection,
        expected_pin: &Fingerprint,
    ) -> Result<Self, ConnectionAuthError> {
        if conn.is_handshaking() {
            return Err(ConnectionAuthError::HandshakeIncomplete);
        }
        if conn.protocol_version() != Some(ProtocolVersion::TLSv1_3) {
            return Err(ConnectionAuthError::NotTls13);
        }
        if conn.negotiated_key_exchange_group().map(|g| g.name())
            != Some(NamedGroup::X25519MLKEM768)
        {
            return Err(ConnectionAuthError::NotX25519MlKem768);
        }
        if conn.handshake_kind() != Some(HandshakeKind::Full) {
            return Err(ConnectionAuthError::NotFreshHandshake);
        }
        let Some(certs) = conn.peer_certificates() else {
            return Err(ConnectionAuthError::MissingPeerLeaf);
        };
        let Some((leaf, intermediates)) = certs.split_first() else {
            return Err(ConnectionAuthError::MissingPeerLeaf);
        };
        let parsed = parse_unsigned_leaf(leaf, intermediates, LeafRole::Server)
            .map_err(ConnectionAuthError::InvalidPeerLeaf)?;
        if let Err(shaman_identity::AuthError::WrongPin { expected, actual }) =
            parsed.identity.check_pin(expected_pin)
        {
            return Err(ConnectionAuthError::WrongServerPin { expected, actual });
        }
        Ok(Self {
            identity: parsed.identity,
        })
    }

    /// The proven canonical identity of the Serving Server (including its
    /// declared strategy and algorithm for offline details).
    pub fn identity(&self) -> &CanonicalIdentity {
        &self.identity
    }

    /// The full 32-byte BLAKE3-256 fingerprint of the Serving Server.
    pub fn fingerprint(&self) -> Fingerprint {
        self.identity.fingerprint()
    }

    /// Constructs a synthetic authenticated server connection for unit tests
    /// that inject a pre-established in-memory HTTP/2 transport without a TLS
    /// handshake.
    #[cfg(test)]
    pub(crate) fn for_test(identity: CanonicalIdentity) -> Self {
        Self { identity }
    }
}

#[cfg(test)]
pub(crate) mod test_acceptors {
    use super::*;

    #[derive(Debug)]
    struct AllowAnyClient;

    impl ClientEligibility for AllowAnyClient {
        fn is_eligible(
            &self,
            _identity: &CanonicalIdentity,
            _enrollment_token: Option<&InviteToken>,
        ) -> bool {
            true
        }
    }

    /// Builds a `TlsAcceptor` presenting a well-formed RFC 9925 leaf with an
    /// unrecognized future identity strategy byte (`0x04`).
    pub(crate) fn unsupported_strategy(identity: &crate::IdentityMaterial) -> TlsAcceptor {
        let leaf = crate::pq::leaf::testing::custom_unsigned_leaf(
            0x01,
            0x04,
            identity.identity().spki_der(),
            None,
        );
        let certified = certified_custom_leaf(leaf, &identity.signer);
        let resolver = Arc::new(SingleCertAndKey::from(certified));
        let pq = pq_server_config_with_resolver(
            resolver,
            Arc::new(AllowAnyClient),
            vec![MULTIPLEXED.to_vec()],
        )
        .unwrap();
        TlsAcceptor::from(pq.config)
    }

    /// Builds a `TlsAcceptor` presenting `identity`'s exact pinned leaf but
    /// corrupting every TLS 1.3 `CertificateVerify` signature byte.
    pub(crate) fn corrupt_proof(identity: &crate::IdentityMaterial) -> TlsAcceptor {
        let honest = identity.signer.clone();
        let bad = IdentitySigner::new(shaman_identity::CallbackSigner::new(
            identity.identity().clone(),
            move |msg| {
                let mut sig = honest.sign(msg)?;
                sig[0] ^= 0xFF;
                Ok(sig)
            },
        ));
        let pq = pq_server_config(
            &bad,
            Arc::new(AllowAnyClient),
            vec![MULTIPLEXED.to_vec()],
            true,
        )
        .unwrap();
        TlsAcceptor::from(pq.config)
    }
}

#[cfg(test)]
mod verifier_attempt_scope_tests {
    use super::*;

    #[test]
    fn pinned_tls_for_attempt_isolates_verifier_failures_between_attempts() {
        let server_pin = Fingerprint::from_bytes([0x11; 32]);
        let peer = crate::IdentityMaterial::fresh();
        let pinned = crate::client::PinnedTls::new(server_pin, &peer, None).unwrap();

        let first = pinned.for_attempt().unwrap();
        let second = pinned.for_attempt().unwrap();
        assert!(!Arc::ptr_eq(&first.verifier, &second.verifier));

        first.verifier.record_failure(PeerAuthFailure::Unsupported(
            shaman_identity::DecodeError::UnsupportedFormat(99),
        ));
        assert!(matches!(
            first.verifier.last_failure(),
            Some(PeerAuthFailure::Unsupported(
                shaman_identity::DecodeError::UnsupportedFormat(99)
            ))
        ));
        assert_eq!(
            second.verifier.last_failure(),
            None,
            "a failure on one attempt's verifier must not be visible on another attempt"
        );
    }
}
