//! Non-blocking QUIC TLS 1.3 signing adapter connecting `rustls::sign::Signer`
//! to Shaman's shared bounded [`shaman_identity::ScheduledSigner`] scheduler
//! (ADR-0116, ADR-0121; #1182).

use std::{
    fmt,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    task::{Context, Poll},
};

use rustls::{
    Error as TlsError, SignatureAlgorithm, SignatureScheme,
    pki_types::{CertificateDer, SubjectPublicKeyInfoDer},
    sign::{CertifiedKey, PendingSign, SignOperation},
};
use shaman_identity::{IdentitySigner, PendingSignature, SignContext, SignError};
use shaman_pairing::invite_v2::InviteToken;
use shaman_pairing::pq::leaf::{build_client_leaf, build_server_leaf};
use shaman_tls::rustls_signature_scheme;

/// Structured failure class observed by [`QuicPqSigningKey`] when the shared
/// signing scheduler rejects, cancels, or expires a QUIC handshake signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum QuicSignFailureKind {
    None = 0,
    TimedOut = 1,
    Cancelled = 2,
    Other = 3,
}

impl QuicSignFailureKind {
    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::TimedOut,
            2 => Self::Cancelled,
            3 => Self::Other,
            _ => Self::None,
        }
    }

    fn classify(err: &SignError) -> Self {
        let msg = err.message();
        if msg.contains("timed out") || msg.contains("deadline") || msg.contains("expired") {
            Self::TimedOut
        } else if msg.contains("cancelled") {
            Self::Cancelled
        } else {
            Self::Other
        }
    }
}

/// Shared per-attempt failure latch recorded when signing fails so admission
/// metrics distinguish signing timeout/cancellation from peer auth failures.
#[derive(Clone, Default)]
pub(crate) struct QuicSignFailureLatch {
    kind: Arc<AtomicU8>,
    started: Arc<AtomicBool>,
}

impl QuicSignFailureLatch {
    pub(crate) fn new() -> Self {
        Self {
            kind: Arc::new(AtomicU8::new(QuicSignFailureKind::None as u8)),
            started: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn mark_started(&self) {
        self.started.store(true, Ordering::Release);
    }

    pub(crate) fn sign_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    pub(crate) fn record(&self, err: &SignError) {
        let kind = QuicSignFailureKind::classify(err) as u8;
        let _ = self.kind.compare_exchange(
            QuicSignFailureKind::None as u8,
            kind,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    pub(crate) fn get(&self) -> QuicSignFailureKind {
        QuicSignFailureKind::from_u8(self.kind.load(Ordering::Acquire))
    }
}

impl fmt::Debug for QuicSignFailureLatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("QuicSignFailureLatch")
            .field(&self.get())
            .finish()
    }
}

/// Asynchronous [`PendingSign`] adapter wrapping [`PendingSignature`] without
/// blocking any runtime thread or holding endpoint/connection locks.
struct PendingQuicSign {
    pending: Mutex<PendingSignature>,
    failure_latch: QuicSignFailureLatch,
}

impl fmt::Debug for PendingQuicSign {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingQuicSign")
            .field("failure_latch", &self.failure_latch)
            .finish_non_exhaustive()
    }
}

impl PendingSign for PendingQuicSign {
    fn poll_sign(&mut self, cx: &mut Context<'_>) -> Poll<Result<Vec<u8>, TlsError>> {
        let mut guard = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match Pin::new(&mut *guard).poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(sig)) => Poll::Ready(Ok(sig)),
            Poll::Ready(Err(err)) => {
                self.failure_latch.record(&err);
                Poll::Ready(Err(TlsError::General(err.to_string())))
            }
        }
    }
}

/// Adapts a [`shaman_identity::IdentitySigner`] to `rustls::sign::SigningKey`
/// and `rustls::sign::Signer` with an explicit per-job [`SignContext`]
/// (origin, carried enclosing deadline, and cooperative cancellation token).
///
/// Uses [`rustls::sign::Signer::start_sign`] backed by
/// [`IdentitySigner::submit_with_context`] so TLS 1.3 suspends cleanly at
/// `CertificateVerify` and resumes via task wakeup without holding any shared
/// endpoint or connection lock.
#[derive(Clone, Debug)]
pub(crate) struct QuicPqSigningKey {
    signer: IdentitySigner,
    context: SignContext,
    failure_latch: QuicSignFailureLatch,
}

impl QuicPqSigningKey {
    pub(crate) fn new(
        signer: IdentitySigner,
        context: SignContext,
        failure_latch: QuicSignFailureLatch,
    ) -> Self {
        Self {
            signer,
            context,
            failure_latch,
        }
    }
}

impl rustls::sign::SigningKey for QuicPqSigningKey {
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

impl rustls::sign::Signer for QuicPqSigningKey {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, TlsError> {
        self.failure_latch.mark_started();
        self.signer
            .sign_with_context(message, &self.context)
            .map_err(|err| {
                self.failure_latch.record(&err);
                TlsError::General(err.to_string())
            })
    }

    fn start_sign(&self, message: &[u8]) -> SignOperation {
        self.failure_latch.mark_started();
        match self
            .signer
            .submit_with_context(message.to_vec(), &self.context)
        {
            Ok(mut pending) => {
                // Fast-path already-resolved submissions (e.g. unscheduled test
                // signers) without suspending; scheduled jobs return `Pending`
                // and will register the real task waker on `poll_handshake`.
                let noop = std::task::Waker::noop();
                let mut cx = Context::from_waker(noop);
                match Pin::new(&mut pending).poll(&mut cx) {
                    Poll::Ready(Ok(sig)) => SignOperation::Ready(Ok(sig)),
                    Poll::Ready(Err(err)) => {
                        self.failure_latch.record(&err);
                        SignOperation::Ready(Err(TlsError::General(err.to_string())))
                    }
                    Poll::Pending => SignOperation::Pending(Box::new(PendingQuicSign {
                        pending: Mutex::new(pending),
                        failure_latch: self.failure_latch.clone(),
                    })),
                }
            }
            Err(err) => {
                self.failure_latch.record(&err);
                SignOperation::Ready(Err(TlsError::General(err.to_string())))
            }
        }
    }

    fn scheme(&self) -> SignatureScheme {
        rustls_signature_scheme(self.signer.tls_scheme())
    }
}

/// Builds a `rustls` [`CertifiedKey`] carrying a single RFC 9925 unsigned
/// client or server leaf wired to non-blocking scheduled signing with `context`.
pub(crate) fn certified_quic_leaf_from_parts(
    leaf: CertificateDer<'static>,
    signer: IdentitySigner,
    context: SignContext,
    failure_latch: QuicSignFailureLatch,
) -> Arc<CertifiedKey> {
    Arc::new(CertifiedKey::new(
        vec![leaf],
        Arc::new(QuicPqSigningKey::new(signer, context, failure_latch)),
    ))
}

/// Builds a pre-encoded unsigned server leaf for `signer`.
pub(crate) fn prebuilt_server_leaf(signer: &IdentitySigner) -> CertificateDer<'static> {
    build_server_leaf(signer.identity())
}

/// Builds a pre-encoded unsigned client leaf for `signer` and optional
/// `enrollment_token`.
pub(crate) fn prebuilt_client_leaf(
    signer: &IdentitySigner,
    enrollment_token: Option<&InviteToken>,
) -> CertificateDer<'static> {
    build_client_leaf(signer.identity(), enrollment_token)
}
