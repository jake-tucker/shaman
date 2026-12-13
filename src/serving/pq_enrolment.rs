//! Staged post-quantum Serving enrolment ledger, full-pin peer & revocation
//! stores, pin-based pair-back binding, grant replacement, and direct fresh
//! mTLS 1.3 serving harness (ADR-0108, ADR-0115, ADR-0117).
//!
//! Kept behind internal interfaces and exercised via the direct-TLS harness
//! pending the coordinated public cutover (#1146).

use std::{
    collections::HashMap,
    fmt,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex as StdMutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::{ConnectInfo, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    service::TowerToHyperService,
};
use shaman_identity::{
    CanonicalIdentity, Fingerprint, IdentityAlgorithm, IdentitySigner, IdentityStrategy,
};
use shaman_pairing::{
    Behind, ByteStream, EnrollmentPhase, EnrollmentResponse, MULTIPLEXED, PAIRING_WITHDRAWAL_PATH,
    PairingFailure, PairingHealth, PairingProtocol,
    invite_v2::{InviteToken, InviteV2, encode_invite_v2},
    pq::{
        AuthenticatedPeerConnection, ClientEligibility, ENROLL_PATH, EnrollmentRequestV2,
        PqClientVerifier, PqRemoteStore, pq_server_config,
    },
};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

use super::{
    ArrivedFrom, ConnectionRevocation, RevocableConnections, RevocableTlsStream, failure_response,
    peer_name,
};
use crate::protocol::{InviteText, PeerGrant, SessionErrorCode, SessionTimestamp, Way};

/// Default lifetime of an ordinary v2 Invite (10 minutes).
pub(crate) const DEFAULT_INVITE_TTL: Duration = Duration::from_secs(10 * 60);

/// Separate lifetime of a private pair-back v2 Invite (2 minutes).
pub(crate) const DEFAULT_PAIR_BACK_INVITE_TTL: Duration = Duration::from_secs(2 * 60);

/// Lifecycle state of a single issued v2 Invite token.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TokenStateV2 {
    Outstanding,
    Superseded,
    /// Spent atomically at Commit by the peer with full fingerprint `by`.
    Spent {
        by: Fingerprint,
    },
}

/// A single entry in [`PqInviteLedger`]. Never prints raw token bytes.
#[derive(Clone)]
pub(crate) struct IssuedTokenV2 {
    pub(crate) token: InviteToken,
    pub(crate) expires_at: tokio::time::Instant,
    pub(crate) state: TokenStateV2,
    /// Full 32-byte fingerprint of the authenticated counterpart permitted to
    /// redeem a pair-back token (`None` for ordinary shown Invites).
    pub(crate) bound_to: Option<Fingerprint>,
    /// Grant applied atomically when this token is committed.
    pub(crate) grant: PeerGrant,
}

impl IssuedTokenV2 {
    /// Whether `peer_pin` is eligible to learn of or redeem this token.
    ///
    /// A token bound to another fingerprint tells an unbound caller nothing.
    pub(crate) fn admits(&self, peer_pin: &Fingerprint) -> bool {
        self.bound_to.as_ref().is_none_or(|bound| bound == peer_pin)
    }

    /// Whether `peer_pin` may complete a TLS handshake on this token alone
    /// (ADR-0108):
    /// - Eligible presenter of an outstanding, expired, superseded, or spent
    ///   token (so another eligible presenter learns stale-token feedback after
    ///   proof).
    /// - NEVER the peer that spent the token (once that peer withdraws, its
    ///   spent token cannot let it back through the TLS perimeter).
    pub(crate) fn admits_to_handshake(&self, peer_pin: &Fingerprint) -> bool {
        let spent_by_self = matches!(&self.state, TokenStateV2::Spent { by } if by == peer_pin);
        self.admits(peer_pin) && !spent_by_self
    }
}

impl fmt::Debug for IssuedTokenV2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedTokenV2")
            .field("token", &self.token)
            .field("state", &self.state)
            .field("bound_to", &self.bound_to)
            .finish()
    }
}

/// Post-quantum v2 Invite ledger keyed by OS-generated 32-byte [`InviteToken`]
/// and full 32-byte [`Fingerprint`] bindings.
#[derive(Default)]
pub(crate) struct PqInviteLedger {
    issued: Vec<IssuedTokenV2>,
}

impl PqInviteLedger {
    /// Issues a new ordinary v2 Invite expiring at `expires_at`, superseding
    /// any prior outstanding unbound Invites while leaving pair-back tokens untouched.
    pub(crate) fn issue_invite_at(
        &mut self,
        serving_pin: Fingerprint,
        hostname: String,
        ways: Vec<Way>,
        grant: PeerGrant,
        expires_at: tokio::time::Instant,
    ) -> std::result::Result<(InviteV2, InviteText), PairingFailure> {
        let token = InviteToken::generate().map_err(|_| {
            PairingFailure::new(
                SessionErrorCode::PairingConnectionFailed,
                "could not generate invite token",
            )
        })?;
        let invite = InviteV2 {
            serving_pin,
            token: token.clone(),
            hostname,
            ways,
        };
        let encoded = encode_invite_v2(&invite).map_err(|err| {
            PairingFailure::new(SessionErrorCode::InvalidInviteWays, err.to_string())
        })?;
        for existing in &mut self.issued {
            if matches!(existing.state, TokenStateV2::Outstanding) && existing.bound_to.is_none() {
                existing.state = TokenStateV2::Superseded;
            }
        }
        self.issued.push(IssuedTokenV2 {
            token,
            expires_at,
            state: TokenStateV2::Outstanding,
            bound_to: None,
            grant,
        });
        Ok((invite, encoded))
    }

    /// Issues a private pair-back v2 Invite bound to the authenticated
    /// counterpart's full 32-byte `bound_to` fingerprint, expiring at
    /// `expires_at` completely outside ordinary Invite supersession.
    pub(crate) fn issue_pair_back_invite_at(
        &mut self,
        serving_pin: Fingerprint,
        bound_to: Fingerprint,
        hostname: String,
        ways: Vec<Way>,
        grant: PeerGrant,
        expires_at: tokio::time::Instant,
    ) -> std::result::Result<(InviteV2, InviteText), PairingFailure> {
        let token = InviteToken::generate().map_err(|_| {
            PairingFailure::new(
                SessionErrorCode::PairingConnectionFailed,
                "could not generate pair-back invite token",
            )
        })?;
        let invite = InviteV2 {
            serving_pin,
            token: token.clone(),
            hostname,
            ways,
        };
        let encoded = encode_invite_v2(&invite).map_err(|err| {
            PairingFailure::new(SessionErrorCode::InvalidInviteWays, err.to_string())
        })?;
        self.issued.push(IssuedTokenV2 {
            token,
            expires_at,
            state: TokenStateV2::Outstanding,
            bound_to: Some(bound_to),
            grant,
        });
        Ok((invite, encoded))
    }

    /// Pre-proof handshake eligibility check for `(peer_pin, token)`.
    pub(crate) fn admits_to_handshake(&self, peer_pin: &Fingerprint, token: &InviteToken) -> bool {
        self.issued
            .iter()
            .any(|issued| issued.token == *token && issued.admits_to_handshake(peer_pin))
    }

    /// Retires any pair-back tokens bound to `peer_pin` (e.g. on peer removal
    /// or withdrawal).
    pub(crate) fn retire_bound_to(&mut self, peer_pin: &Fingerprint) {
        self.issued
            .retain(|issued| issued.bound_to.as_ref() != Some(peer_pin));
    }

    /// Discards every token in the ledger.
    pub(crate) fn discard_all(&mut self) {
        self.issued.clear();
    }

    /// Looks up a mutable token entry matching `token` and admitting `peer_pin`.
    fn find_admitting_mut(
        &mut self,
        peer_pin: &Fingerprint,
        token: &InviteToken,
    ) -> Option<&mut IssuedTokenV2> {
        self.issued
            .iter_mut()
            .find(|issued| issued.token == *token && issued.admits(peer_pin))
    }
}

/// Enrolled Peer record keyed by full 32-byte canonical [`Fingerprint`],
/// storing verified strategy & algorithm for offline details (ADR-0115).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PqStoredPeer {
    pub(crate) fingerprint: Fingerprint,
    pub(crate) canonical_identity: Vec<u8>,
    pub(crate) strategy: IdentityStrategy,
    pub(crate) algorithm: IdentityAlgorithm,
    pub(crate) name: String,
    pub(crate) offer: Option<Uuid>,
    pub(crate) arrived_via_wsl: bool,
    pub(crate) grant: PeerGrant,
    pub(crate) paired_at: SessionTimestamp,
    pub(crate) last_seen_at: SessionTimestamp,
    pub(crate) grant_edits: u64,
}

/// Record of an existing Peer's grant being replaced by a new Invite commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GrantReplacement {
    pub(crate) peer: Fingerprint,
    pub(crate) previous: PeerGrant,
    pub(crate) current: PeerGrant,
}

/// Pre-proof eligibility policy checked inside `PqClientVerifier::verify_client_cert`
/// BEFORE expensive client signature verification.
#[derive(Clone)]
pub(crate) struct PqServingEligibility {
    peers: Arc<RwLock<Vec<PqStoredPeer>>>,
    invites: Arc<StdMutex<PqInviteLedger>>,
    revocations: Arc<RwLock<HashMap<Fingerprint, Arc<ConnectionRevocation>>>>,
}

impl fmt::Debug for PqServingEligibility {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PqServingEligibility")
    }
}

impl ClientEligibility for PqServingEligibility {
    fn is_eligible(
        &self,
        identity: &CanonicalIdentity,
        enrollment_token: Option<&InviteToken>,
    ) -> bool {
        let pin = identity.fingerprint();
        let invited = enrollment_token.is_some_and(|token| {
            self.invites
                .lock()
                .expect("PQ invite ledger lock is not poisoned")
                .admits_to_handshake(&pin, token)
        });
        // Check enrolled peers AFTER invites (ADR-0108): Commit writes the peer
        // record before marking the token spent, so a racing enrollee is always
        // recognized by one or the other.
        let known = self
            .peers
            .read()
            .expect("PQ peers lock is not poisoned")
            .iter()
            .any(|peer| peer.fingerprint == pin);
        // Revocation tombstones let a removed peer complete TLS proof only to
        // receive HTTP 401 Unauthorized on peer routes (ADR-0108).
        let revoked = self
            .revocations
            .read()
            .expect("PQ revocations lock is not poisoned")
            .get(&pin)
            .is_some_and(|revocation| !revocation.is_live());
        invited || known || revoked
    }
}

/// Clock function used to check Invite expiry (injectable in tests for
/// deterministic expiry without wall-clock sleeps).
pub(crate) type ClockFn = Arc<dyn Fn() -> tokio::time::Instant + Send + Sync>;

/// Staged Serving core implementing full-pin peer, revocation, and remote
/// lookups, tokenless connection-bound Prepare/Commit, pin-based pair-back
/// binding, and grant replacement.
#[derive(Clone)]
pub(crate) struct PqServingCore {
    signer: IdentitySigner,
    hostname: String,
    protocol: PairingProtocol,
    invites: Arc<StdMutex<PqInviteLedger>>,
    peers: Arc<RwLock<Vec<PqStoredPeer>>>,
    revocations: Arc<RwLock<HashMap<Fingerprint, Arc<ConnectionRevocation>>>>,
    connections: Arc<RevocableConnections>,
    remotes: PqRemoteStore,
    grant_replacements: Arc<StdMutex<Vec<GrantReplacement>>>,
    commit_writes: Arc<AtomicU64>,
    now: ClockFn,
}

impl PqServingCore {
    pub(crate) fn new(
        signer: IdentitySigner,
        hostname: impl Into<String>,
        protocol: PairingProtocol,
    ) -> Self {
        Self::with_clock(
            signer,
            hostname,
            protocol,
            Arc::new(tokio::time::Instant::now),
        )
    }

    pub(crate) fn with_clock(
        signer: IdentitySigner,
        hostname: impl Into<String>,
        protocol: PairingProtocol,
        now: ClockFn,
    ) -> Self {
        Self {
            signer,
            hostname: hostname.into(),
            protocol,
            invites: Arc::default(),
            peers: Arc::default(),
            revocations: Arc::default(),
            connections: Arc::default(),
            remotes: PqRemoteStore::new(),
            grant_replacements: Arc::default(),
            commit_writes: Arc::new(AtomicU64::new(0)),
            now,
        }
    }

    pub(crate) fn identity(&self) -> &CanonicalIdentity {
        self.signer.identity()
    }

    pub(crate) fn fingerprint(&self) -> Fingerprint {
        self.signer.fingerprint()
    }

    pub(crate) fn signer(&self) -> &IdentitySigner {
        &self.signer
    }

    pub(crate) fn remotes(&self) -> &PqRemoteStore {
        &self.remotes
    }

    pub(crate) fn eligibility(&self) -> Arc<dyn ClientEligibility> {
        Arc::new(PqServingEligibility {
            peers: self.peers.clone(),
            invites: self.invites.clone(),
            revocations: self.revocations.clone(),
        })
    }

    /// Issues an ordinary v2 Invite on this Serving core.
    pub(crate) fn issue_invite(
        &self,
        ways: Vec<Way>,
        grant: PeerGrant,
        ttl: Duration,
    ) -> std::result::Result<(InviteV2, InviteText), PairingFailure> {
        let now = (self.now)();
        self.invites
            .lock()
            .expect("PQ invite ledger lock is not poisoned")
            .issue_invite_at(
                self.fingerprint(),
                self.hostname.clone(),
                ways,
                grant,
                now + ttl,
            )
    }

    /// Issues a pair-back v2 Invite bound to `bound_to`'s full 32-byte pin.
    pub(crate) fn issue_pair_back_invite(
        &self,
        bound_to: Fingerprint,
        ways: Vec<Way>,
        grant: PeerGrant,
        ttl: Duration,
    ) -> std::result::Result<(InviteV2, InviteText), PairingFailure> {
        let now = (self.now)();
        self.invites
            .lock()
            .expect("PQ invite ledger lock is not poisoned")
            .issue_pair_back_invite_at(
                self.fingerprint(),
                bound_to,
                self.hostname.clone(),
                ways,
                grant,
                now + ttl,
            )
    }

    /// Discards every outstanding Invite.
    pub(crate) fn discard_invites(&self) {
        self.invites
            .lock()
            .expect("PQ invite ledger lock is not poisoned")
            .discard_all();
    }

    /// Looks up an enrolled Peer from a freshly authenticated connection
    /// (constant-time comparison on the full 32-byte fingerprint).
    pub(crate) fn enrolled_peer(&self, conn: &AuthenticatedPeerConnection) -> Option<PqStoredPeer> {
        self.peer_by_pin(&conn.fingerprint())
    }

    /// Looks up an enrolled Peer by full 32-byte fingerprint.
    pub(crate) fn peer_by_pin(&self, pin: &Fingerprint) -> Option<PqStoredPeer> {
        self.peers
            .read()
            .expect("PQ peers lock is not poisoned")
            .iter()
            .find(|peer| peer.fingerprint == *pin)
            .cloned()
    }

    /// Lists all currently enrolled Peers.
    pub(crate) fn list_peers(&self) -> Vec<PqStoredPeer> {
        self.peers
            .read()
            .expect("PQ peers lock is not poisoned")
            .clone()
    }

    /// Whether `pin` currently holds a revocation tombstone.
    pub(crate) fn is_revoked_pin(&self, pin: &Fingerprint) -> bool {
        self.revocations
            .read()
            .expect("PQ revocations lock is not poisoned")
            .get(pin)
            .is_some_and(|revocation| !revocation.is_live())
    }

    /// Total number of durable Commit writes executed so far.
    pub(crate) fn commit_writes(&self) -> u64 {
        self.commit_writes.load(Ordering::Acquire)
    }

    /// Recorded grant replacements `(peer, previous, current)`.
    pub(crate) fn grant_replacements(&self) -> Vec<GrantReplacement> {
        self.grant_replacements
            .lock()
            .expect("grant replacements lock is not poisoned")
            .clone()
    }

    /// Revokes an enrolled Peer by full 32-byte pin (ADR-0108):
    /// removes the peer record, cuts all live connections, retains a revocation
    /// tombstone so the peer receives HTTP 401 after fresh TLS proof, and
    /// retires any bound pair-back tokens.
    pub(crate) fn revoke_peer(&self, pin: &Fingerprint) -> bool {
        let removed = {
            let mut peers = self.peers.write().expect("PQ peers lock is not poisoned");
            let before = peers.len();
            peers.retain(|peer| peer.fingerprint != *pin);
            peers.len() != before
        };
        if removed {
            let mut revocations = self
                .revocations
                .write()
                .expect("PQ revocations lock is not poisoned");
            let revocation = revocations.entry(*pin).or_default();
            revocation.revoke();
            drop(revocations);
            self.invites
                .lock()
                .expect("PQ invite ledger lock is not poisoned")
                .retire_bound_to(pin);
        }
        removed
    }

    /// Withdraws the authenticated Peer from its own connection (ADR-0108):
    /// removes the peer record WITHOUT leaving a revocation tombstone (leaving
    /// the current withdrawal connection intact to deliver 204 No Content), and
    /// retires bound pair-back tokens.
    pub(crate) fn withdraw_peer(
        &self,
        conn: &AuthenticatedPeerConnection,
    ) -> std::result::Result<(), PairingFailure> {
        let pin = conn.fingerprint();
        let removed = {
            let mut peers = self.peers.write().expect("PQ peers lock is not poisoned");
            let before = peers.len();
            peers.retain(|peer| peer.fingerprint != pin);
            peers.len() != before
        };
        if !removed {
            return Err(PairingFailure::new(
                SessionErrorCode::PairingAuthenticationFailed,
                "Peer is not enrolled",
            ));
        }
        self.invites
            .lock()
            .expect("PQ invite ledger lock is not poisoned")
            .retire_bound_to(&pin);
        Ok(())
    }

    /// Handles `Prepare` and `Commit` strictly from the freshly authenticated
    /// connection `conn` and tokenless `request` (ADR-0115):
    /// - The ONLY authoritative token comes from `conn.enrollment_token()`.
    /// - The ONLY authoritative peer identity comes from `conn.identity()`.
    /// - `Prepare` rechecks ledger & pair-back binding and reserves NOTHING.
    /// - `Commit` rechecks ledger & pair-back binding, atomically writes/replaces
    ///   the peer record with the ledger grant, clears any revocation tombstone,
    ///   and spends the token once under the ledger lock.
    pub(crate) fn enroll(
        &self,
        conn: &AuthenticatedPeerConnection,
        request: EnrollmentRequestV2,
    ) -> std::result::Result<PeerGrant, PairingFailure> {
        if !self.protocol.speaks_with(request.protocol_version) {
            return Err(Behind::Peer.pairing_refused());
        }
        let Some(token) = conn.enrollment_token() else {
            return Err(PairingFailure::new(
                SessionErrorCode::PairingAuthenticationFailed,
                "Invite redemption requires an enrolment token in the authenticated client leaf",
            ));
        };
        let identity = conn.identity();
        let peer_pin = identity.fingerprint();
        let offer = request.offer.filter(|_| !self.remotes.holds_pin(&peer_pin));

        let mut invites = self
            .invites
            .lock()
            .expect("PQ invite ledger lock is not poisoned");

        let Some(issued) = invites.find_admitting_mut(&peer_pin, token) else {
            return Err(PairingFailure::new(
                SessionErrorCode::InviteSpent,
                "Invite token is unknown or already discarded",
            ));
        };

        match &issued.state {
            TokenStateV2::Superseded => {
                return Err(PairingFailure::new(
                    SessionErrorCode::InviteSuperseded,
                    "Invite was superseded by a newer Invite",
                ));
            }
            TokenStateV2::Spent { .. } => {
                return Err(PairingFailure::new(
                    SessionErrorCode::InviteSpent,
                    "Invite has already been spent",
                ));
            }
            TokenStateV2::Outstanding if (self.now)() >= issued.expires_at => {
                return Err(PairingFailure::new(
                    SessionErrorCode::InviteExpired,
                    "Invite has expired",
                ));
            }
            TokenStateV2::Outstanding => {}
        }

        if matches!(request.phase, EnrollmentPhase::Prepare) {
            return Ok(issued.grant.clone());
        }

        // Atomic Commit: write/replace peer record and spend token under the ledger lock.
        let grant = issued.grant.clone();
        let peer_id_hex = peer_pin.to_hex();
        let now = SessionTimestamp::now();

        let held_before = {
            let mut peers = self.peers.write().expect("PQ peers lock is not poisoned");
            let others: Vec<String> = peers
                .iter()
                .filter(|peer| peer.fingerprint != peer_pin)
                .map(|peer| peer.name.clone())
                .collect();
            let name = peer_name(
                request.hostname.as_deref(),
                &peer_id_hex,
                others.iter().map(String::as_str),
            );
            let existing = peers
                .iter()
                .find(|peer| peer.fingerprint == peer_pin)
                .cloned();
            let enrolled = PqStoredPeer {
                fingerprint: peer_pin,
                canonical_identity: identity.as_bytes().to_vec(),
                strategy: identity.strategy(),
                algorithm: identity.algorithm(),
                name,
                offer,
                arrived_via_wsl: conn.arrived_via_wsl(),
                grant: grant.clone(),
                paired_at: now,
                last_seen_at: now,
                grant_edits: existing.as_ref().map_or(0, |peer| peer.grant_edits + 1),
            };
            match peers.iter_mut().find(|peer| peer.fingerprint == peer_pin) {
                Some(slot) => *slot = enrolled,
                None => peers.push(enrolled),
            }
            self.commit_writes.fetch_add(1, Ordering::AcqRel);
            existing.map(|peer| peer.grant)
        };

        if let Some(previous) = held_before {
            self.grant_replacements
                .lock()
                .expect("grant replacements lock is not poisoned")
                .push(GrantReplacement {
                    peer: peer_pin,
                    previous,
                    current: grant.clone(),
                });
        }

        // Clear any prior revocation tombstone and ensure a live revocation entry.
        {
            let mut revocations = self
                .revocations
                .write()
                .expect("PQ revocations lock is not poisoned");
            let needs_fresh = revocations
                .get(&peer_pin)
                .is_none_or(|revocation| !revocation.is_live());
            if needs_fresh {
                revocations.insert(peer_pin, Arc::new(ConnectionRevocation::default()));
            }
        }

        issued.state = TokenStateV2::Spent { by: peer_pin };
        Ok(grant)
    }

    fn bind_connection_revocation(
        &self,
        pin: &Fingerprint,
        connection: &Arc<ConnectionRevocation>,
    ) {
        let revocations = self
            .revocations
            .read()
            .expect("PQ revocations lock is not poisoned");
        if let Some(peer_revocation) = revocations
            .get(pin)
            .filter(|revocation| revocation.is_live())
        {
            peer_revocation.revokes_with_it(connection);
        }
    }
}

/// Direct fresh-mTLS 1.3 + HTTP/2 Serving test harness exercising the full
/// staged PQ stack (`PqServingCore` + `pq_server_config` + `axum` routes).
pub(crate) struct PqDirectServer {
    addr: SocketAddr,
    core: PqServingCore,
    verifier: Arc<PqClientVerifier>,
    task: JoinHandle<()>,
}

impl PqDirectServer {
    pub(crate) async fn start(
        signer: IdentitySigner,
        hostname: impl Into<String>,
        protocol: PairingProtocol,
    ) -> Result<Self> {
        Self::start_with_core(PqServingCore::new(signer, hostname, protocol)).await
    }

    pub(crate) async fn start_with_core(core: PqServingCore) -> Result<Self> {
        let server_tls = pq_server_config(
            core.signer(),
            core.eligibility(),
            vec![MULTIPLEXED.to_vec()],
            false,
        )
        .context("build PQ direct Serving TLS config")?;
        let verifier = server_tls.verifier.clone();
        let acceptor = TlsAcceptor::from(server_tls.config);

        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .context("bind PQ direct test listener")?;
        let addr = listener.local_addr().context("read bound local addr")?;

        let router = Router::new()
            .route(ENROLL_PATH, post(pq_enroll_handler))
            .route("/health", get(pq_health_handler))
            .route(PAIRING_WITHDRAWAL_PATH, post(pq_withdraw_handler))
            .with_state(core.clone());

        let serve_core = core.clone();
        let task = tokio::spawn(async move {
            while let Ok((tcp, peer_addr)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let router = router.clone();
                let core = serve_core.clone();
                tokio::spawn(async move {
                    let Ok(tls_stream) =
                        acceptor.accept(Box::new(tcp) as Box<dyn ByteStream>).await
                    else {
                        return;
                    };
                    let Ok(conn) = AuthenticatedPeerConnection::from_server_connection(
                        tls_stream.get_ref().1,
                        false,
                    ) else {
                        return;
                    };
                    let connection_revocation = core.connections.register();
                    core.bind_connection_revocation(&conn.fingerprint(), &connection_revocation);
                    let revocable = RevocableTlsStream {
                        stream: tls_stream,
                        from: ArrivedFrom::Direct(peer_addr),
                        connection_revocation,
                    };
                    let service =
                        TowerToHyperService::new(router.layer(axum::Extension(ConnectInfo(conn))));
                    let h2 = hyper::server::conn::http2::Builder::new(TokioExecutor::new());
                    let _ = h2.serve_connection(TokioIo::new(revocable), service).await;
                });
            }
        });

        Ok(Self {
            addr,
            core,
            verifier,
            task,
        })
    }

    pub(crate) fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub(crate) fn core(&self) -> &PqServingCore {
        &self.core
    }

    pub(crate) fn verifier(&self) -> &Arc<PqClientVerifier> {
        &self.verifier
    }

    pub(crate) fn shutdown(&self) {
        self.core.connections.revoke_all();
        self.task.abort();
    }
}

impl Drop for PqDirectServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn pq_enroll_handler(
    State(core): State<PqServingCore>,
    axum::Extension(ConnectInfo(conn)): axum::Extension<ConnectInfo<AuthenticatedPeerConnection>>,
    Json(request): Json<EnrollmentRequestV2>,
) -> Response {
    match core.enroll(&conn, request) {
        Ok(grant) => Json(EnrollmentResponse {
            hostname: core.hostname.clone(),
            protocol_version: core.protocol.version,
            grant: grant.into(),
        })
        .into_response(),
        Err(failure) => failure_response(failure),
    }
}

async fn pq_health_handler(
    State(core): State<PqServingCore>,
    axum::Extension(ConnectInfo(conn)): axum::Extension<ConnectInfo<AuthenticatedPeerConnection>>,
) -> Response {
    let Some(peer) = core.enrolled_peer(&conn) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    Json(PairingHealth {
        protocol_version: core.protocol.version,
        host: None,
        grant: peer.grant.into(),
    })
    .into_response()
}

async fn pq_withdraw_handler(
    State(core): State<PqServingCore>,
    axum::Extension(ConnectInfo(conn)): axum::Extension<ConnectInfo<AuthenticatedPeerConnection>>,
) -> Response {
    if core.enrolled_peer(&conn).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match core.withdraw_peer(&conn) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => failure_response(failure),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;

    use axum::http::Method;
    use bytes::Bytes;
    use shaman_identity::{
        CallbackSigner, IdentityKind, IdentitySigner,
        testing::{deterministic_signer, fresh_signer},
    };
    use shaman_pairing::{
        EnrollmentPhase, PairingProtocol,
        invite_v2::{InviteToken, parse_invite_v2},
        pq::{
            ENROLL_PATH, EnrollmentRequestV2, PeerAuthFailure, PqDirectTarget, PqRemoteStore,
            dial_enroll_commit_direct, dial_enroll_prepare_direct, dial_health_direct,
            dial_withdrawal_direct, redeem_invite_v2_direct, send_fresh_direct_request,
        },
    };
    use tokio::sync::Barrier;

    use super::*;
    use crate::protocol::{PeerGrantPreset, PostureCeiling, SessionErrorCode};

    fn ok_or_panic<T>(result: std::result::Result<T, PairingFailure>) -> T {
        result.unwrap_or_else(|err| {
            panic!(
                "unexpected PairingFailure ({:?}): {}",
                err.code, err.message
            )
        })
    }

    fn counting_signer(inner: IdentitySigner) -> (IdentitySigner, Arc<AtomicU64>) {
        let count = Arc::new(AtomicU64::new(0));
        let counter = count.clone();
        let identity = inner.identity().clone();
        let signer = IdentitySigner::new(CallbackSigner::new(identity, move |msg| {
            counter.fetch_add(1, Ordering::AcqRel);
            inner.sign(msg)
        }));
        (signer, count)
    }

    #[tokio::test]
    async fn all_16_ordered_strategies_complete_prepare_commit_and_reconnect_over_direct_tls() {
        for (si, server_kind) in IdentityKind::ALL.into_iter().enumerate() {
            let (server_signer, server_signs) =
                counting_signer(deterministic_signer(server_kind, [si as u8 + 1; 32]));
            let server = PqDirectServer::start(
                server_signer.clone(),
                format!("server-{si}"),
                PairingProtocol::CURRENT,
            )
            .await
            .unwrap();
            let ways = vec![Way::Direct(server.addr())];
            let expected_grant = PeerGrantPreset::Operate.grant();

            for (ci, client_kind) in IdentityKind::ALL.into_iter().enumerate() {
                let (client_signer, client_signs) =
                    counting_signer(deterministic_signer(client_kind, [ci as u8 + 40; 32]));
                let server_signs_before = server_signs.load(Ordering::Acquire);

                let (_invite, encoded) = ok_or_panic(server.core().issue_invite(
                    ways.clone(),
                    expected_grant.clone(),
                    DEFAULT_INVITE_TTL,
                ));
                let decoded = parse_invite_v2(&encoded).unwrap();
                assert_eq!(decoded.serving_pin, server_signer.fingerprint());

                // Full two-phase Prepare + Commit on two separate fresh mTLS connections.
                let outcome = redeem_invite_v2_direct(
                    server.addr(),
                    &decoded,
                    &client_signer,
                    PairingProtocol::CURRENT,
                    Some(format!("client-{ci}")),
                    None,
                )
                .await
                .unwrap_or_else(|err| {
                    panic!(
                        "({server_kind:?}, {client_kind:?}) enrolment failed: {}",
                        err.message
                    )
                });
                assert_eq!(outcome.server_identity, *server_signer.identity());
                assert_eq!(
                    outcome
                        .prepare
                        .grant
                        .grant_spoken_at(outcome.prepare.protocol_version),
                    Some(expected_grant.clone())
                );
                assert_eq!(
                    outcome
                        .commit
                        .grant
                        .grant_spoken_at(outcome.commit.protocol_version),
                    Some(expected_grant.clone())
                );

                // Verify server recorded full pin + strategy + algorithm.
                let stored = server
                    .core()
                    .peer_by_pin(&client_signer.fingerprint())
                    .expect("enrolled peer stored by full pin");
                assert_eq!(stored.strategy, client_signer.strategy());
                assert_eq!(stored.algorithm, client_signer.algorithm());
                assert_eq!(stored.grant, expected_grant);

                // Fresh non-enrolment reconnect to /health proves post-enrolment peer access.
                let (status, health, auth_srv) = dial_health_direct(
                    server.addr(),
                    server_signer.fingerprint(),
                    &client_signer,
                    PairingProtocol::CURRENT,
                )
                .await
                .unwrap();
                assert_eq!(status, StatusCode::OK);
                let health = health.expect("health response body");
                assert_eq!(
                    health.grant.grant_spoken_at(health.protocol_version),
                    Some(expected_grant.clone())
                );
                assert_eq!(auth_srv.identity(), server_signer.identity());

                // Verify fresh proofs ran on all 3 connections (Prepare, Commit, Health).
                assert_eq!(
                    client_signs.load(Ordering::Acquire),
                    3,
                    "({server_kind:?}, {client_kind:?}): client must prove afresh on Prepare, Commit, and Health"
                );
                assert_eq!(
                    server_signs.load(Ordering::Acquire) - server_signs_before,
                    3,
                    "({server_kind:?}, {client_kind:?}): server must prove afresh on Prepare, Commit, and Health"
                );

                // Client remote store keyed by full pin records verified strategy & algorithm.
                let remotes = PqRemoteStore::new();
                let saved_remote = remotes.upsert_authenticated(
                    &auth_srv,
                    outcome.commit.hostname.clone(),
                    ways.clone(),
                    expected_grant.clone(),
                );
                assert_eq!(saved_remote.strategy, server_signer.strategy());
                assert_eq!(saved_remote.algorithm, server_signer.algorithm());
                assert_eq!(
                    remotes.find_by_authenticated_server(&auth_srv),
                    Some(saved_remote)
                );
            }

            server.shutdown();
        }
    }

    #[tokio::test]
    async fn race_prepares_reserve_nothing_and_race_commits_write_exactly_once() {
        let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [1; 32]);
        let server = PqDirectServer::start(server_signer, "workstation", PairingProtocol::CURRENT)
            .await
            .unwrap();
        let grant = PeerGrantPreset::Operate.grant();
        let (invite, _) = ok_or_panic(server.core().issue_invite(
            vec![Way::Direct(server.addr())],
            grant,
            DEFAULT_INVITE_TTL,
        ));

        // 1. Race 8 concurrent Prepares on fresh connections: ALL succeed, nothing reserved.
        let n_prepares = 8usize;
        let prepare_barrier = Arc::new(Barrier::new(n_prepares));
        let mut prepare_handles = Vec::new();
        for i in 0..n_prepares {
            let addr = server.addr();
            let invite = invite.clone();
            let barrier = prepare_barrier.clone();
            let signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [i as u8 + 10; 32]);
            prepare_handles.push(tokio::spawn(async move {
                barrier.wait().await;
                dial_enroll_prepare_direct(addr, &invite, &signer, PairingProtocol::CURRENT).await
            }));
        }
        for handle in prepare_handles {
            let res = handle.await.unwrap();
            assert!(res.is_ok(), "every concurrent Prepare must succeed");
        }
        assert_eq!(server.core().commit_writes(), 0);
        assert!(server.core().list_peers().is_empty());

        // 2. Race 12 concurrent Commits from distinct peers: EXACTLY ONE succeeds and writes!
        let n_commits = 12usize;
        let commit_barrier = Arc::new(Barrier::new(n_commits));
        let mut commit_handles = Vec::new();
        for i in 0..n_commits {
            let addr = server.addr();
            let invite = invite.clone();
            let barrier = commit_barrier.clone();
            let signer = deterministic_signer(IdentityKind::HardwareMlDsa65, [i as u8 + 100; 32]);
            commit_handles.push(tokio::spawn(async move {
                barrier.wait().await;
                dial_enroll_commit_direct(
                    addr,
                    &invite,
                    &signer,
                    PairingProtocol::CURRENT,
                    Some(format!("racer-{i}")),
                    None,
                )
                .await
            }));
        }

        let mut winners = 0usize;
        let mut spent_errors = 0usize;
        for handle in commit_handles {
            match handle.await.unwrap() {
                Ok(_) => winners += 1,
                Err(failure) => {
                    assert_eq!(
                        failure.code,
                        SessionErrorCode::InviteSpent,
                        "losing racer must see InviteSpent, got {:?}: {}",
                        failure.code,
                        failure.message
                    );
                    spent_errors += 1;
                }
            }
        }
        assert_eq!(winners, 1, "exactly one racing commit must succeed");
        assert_eq!(spent_errors, n_commits - 1);
        assert_eq!(
            server.core().commit_writes(),
            1,
            "only one commit may write"
        );
        assert_eq!(server.core().list_peers().len(), 1);

        server.shutdown();
    }

    #[tokio::test]
    async fn adr_0108_outcomes_for_spent_replay_withdrawal_and_revocation() {
        let server_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [2; 32]);
        let server = PqDirectServer::start(
            server_signer.clone(),
            "workstation",
            PairingProtocol::CURRENT,
        )
        .await
        .unwrap();
        let peer_a = deterministic_signer(IdentityKind::HardwareMlDsa87, [3; 32]);
        let peer_b = deterministic_signer(IdentityKind::HardwareMlDsa65, [4; 32]);

        let (invite, _) = ok_or_panic(server.core().issue_invite(
            vec![Way::Direct(server.addr())],
            PeerGrantPreset::Full.grant(),
            DEFAULT_INVITE_TTL,
        ));

        // Peer A enrols cleanly.
        ok_or_panic(
            redeem_invite_v2_direct(
                server.addr(),
                &invite,
                &peer_a,
                PairingProtocol::CURRENT,
                Some("laptop-a".to_owned()),
                None,
            )
            .await,
        );

        // 1. Another eligible presenter (Peer B) presenting the spent token completes
        //    TLS proof and learns InviteSpent (stale-token feedback), but gets 401 on /health
        //    and /withdrawal.
        let err =
            dial_enroll_prepare_direct(server.addr(), &invite, &peer_b, PairingProtocol::CURRENT)
                .await
                .err()
                .expect("replayed spent token must fail");
        assert_eq!(err.code, SessionErrorCode::InviteSpent);

        let health_on_spent = send_fresh_direct_request(
            PqDirectTarget {
                addr: server.addr(),
                expected_pin: server_signer.fingerprint(),
                signer: &peer_b,
                enrollment_token: Some(&invite.token),
            },
            PairingProtocol::CURRENT,
            Method::GET,
            "/health",
            Bytes::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            health_on_spent.status,
            StatusCode::UNAUTHORIZED,
            "stale-token presenter must get no application access"
        );

        // 2. Peer A withdraws cleanly -> 204 No Content.
        let (status, _) = dial_withdrawal_direct(
            server.addr(),
            server_signer.fingerprint(),
            &peer_a,
            PairingProtocol::CURRENT,
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(server.core().list_peers().is_empty());
        assert!(!server.core().is_revoked_pin(&peer_a.fingerprint()));

        // 3. After withdrawal, Peer A is refused at the TLS handshake on BOTH its peer
        //    leaf AND the spent invite leaf (ADR-0108: no return on spent token after withdrawal).
        assert!(
            dial_health_direct(
                server.addr(),
                server_signer.fingerprint(),
                &peer_a,
                PairingProtocol::CURRENT,
            )
            .await
            .is_err(),
            "withdrawn peer leaf must fail at TLS handshake"
        );
        assert_eq!(
            server.verifier().last_failure(),
            Some(PeerAuthFailure::NotEligible)
        );
        assert!(
            send_fresh_direct_request(
                PqDirectTarget {
                    addr: server.addr(),
                    expected_pin: server_signer.fingerprint(),
                    signer: &peer_a,
                    enrollment_token: Some(&invite.token),
                },
                PairingProtocol::CURRENT,
                Method::POST,
                ENROLL_PATH,
                Bytes::from_static(br#"{"protocol_version":146,"phase":"prepare"}"#),
            )
            .await
            .is_err(),
            "withdrawn peer presenting its own spent token must fail at TLS handshake"
        );
        assert_eq!(
            server.verifier().last_failure(),
            Some(PeerAuthFailure::NotEligible)
        );

        // 4. Peer A pairs again with a fresh Invite, then Server REVOKES Peer A.
        let (invite2, _) = ok_or_panic(server.core().issue_invite(
            vec![Way::Direct(server.addr())],
            PeerGrantPreset::Full.grant(),
            DEFAULT_INVITE_TTL,
        ));
        ok_or_panic(
            redeem_invite_v2_direct(
                server.addr(),
                &invite2,
                &peer_a,
                PairingProtocol::CURRENT,
                Some("laptop-a".to_owned()),
                None,
            )
            .await,
        );
        assert!(server.core().revoke_peer(&peer_a.fingerprint()));
        assert!(server.core().is_revoked_pin(&peer_a.fingerprint()));

        // Revoked Peer A proves its identity over fresh TLS (via tombstone) and gets HTTP 401!
        let (status, health, _) = dial_health_direct(
            server.addr(),
            server_signer.fingerprint(),
            &peer_a,
            PairingProtocol::CURRENT,
        )
        .await
        .unwrap();
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "proven revoked peer must receive HTTP 401"
        );
        assert!(health.is_none());

        server.shutdown();
    }

    #[tokio::test]
    async fn expired_and_superseded_invites_are_rechecked_at_prepare_and_commit() {
        let clock = Arc::new(StdMutex::new(tokio::time::Instant::now()));
        let clock_reader = clock.clone();
        let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [5; 32]);
        let core = PqServingCore::with_clock(
            server_signer,
            "workstation",
            PairingProtocol::CURRENT,
            Arc::new(move || *clock_reader.lock().unwrap()),
        );
        let server = PqDirectServer::start_with_core(core).await.unwrap();
        let client = deterministic_signer(IdentityKind::SoftwareMlDsa87, [6; 32]);
        let ways = vec![Way::Direct(server.addr())];

        // 1. Supersession: issuing Invite 2 supersedes Invite 1.
        let (invite1, _) = ok_or_panic(server.core().issue_invite(
            ways.clone(),
            PeerGrantPreset::Operate.grant(),
            DEFAULT_INVITE_TTL,
        ));
        let (invite2, _) = ok_or_panic(server.core().issue_invite(
            ways.clone(),
            PeerGrantPreset::Operate.grant(),
            DEFAULT_INVITE_TTL,
        ));
        let err =
            dial_enroll_prepare_direct(server.addr(), &invite1, &client, PairingProtocol::CURRENT)
                .await
                .err()
                .expect("superseded invite must fail Prepare");
        assert_eq!(err.code, SessionErrorCode::InviteSuperseded);

        // 2. Expiry between Prepare and Commit (deterministic injected clock):
        //    Prepare succeeds before TTL, clock advances past TTL, Commit rechecks
        //    ledger and fails with InviteExpired without writing.
        let (short_invite, _) = ok_or_panic(server.core().issue_invite(
            ways,
            PeerGrantPreset::Operate.grant(),
            DEFAULT_INVITE_TTL,
        ));
        // invite2 was superseded by short_invite.
        let err =
            dial_enroll_prepare_direct(server.addr(), &invite2, &client, PairingProtocol::CURRENT)
                .await
                .err()
                .expect("invite2 must be superseded by short_invite");
        assert_eq!(err.code, SessionErrorCode::InviteSuperseded);

        ok_or_panic(
            dial_enroll_prepare_direct(
                server.addr(),
                &short_invite,
                &client,
                PairingProtocol::CURRENT,
            )
            .await,
        );
        *clock.lock().unwrap() += DEFAULT_INVITE_TTL + Duration::from_secs(1);
        let err = dial_enroll_commit_direct(
            server.addr(),
            &short_invite,
            &client,
            PairingProtocol::CURRENT,
            Some("late-client".to_owned()),
            None,
        )
        .await
        .err()
        .expect("expired invite must fail Commit even after Prepare succeeded");
        assert_eq!(err.code, SessionErrorCode::InviteExpired);
        assert_eq!(server.core().commit_writes(), 0);
        assert!(server.core().list_peers().is_empty());

        server.shutdown();
    }

    #[tokio::test]
    async fn pin_based_pair_back_binding_isolates_token_to_bound_fingerprint_and_outside_supersession()
     {
        let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa65, [7; 32]);
        let server = PqDirectServer::start(server_signer, "workstation", PairingProtocol::CURRENT)
            .await
            .unwrap();
        let peer_a = deterministic_signer(IdentityKind::HardwareMlDsa87, [8; 32]);
        let peer_b = deterministic_signer(IdentityKind::SoftwareMlDsa87, [9; 32]);
        let ways = vec![Way::Direct(server.addr())];

        // Issue a pair-back invite bound to Peer A's full 32-byte fingerprint.
        let (pair_back_invite, _) = ok_or_panic(server.core().issue_pair_back_invite(
            peer_a.fingerprint(),
            ways.clone(),
            PeerGrantPreset::Operate.grant(),
            DEFAULT_PAIR_BACK_INVITE_TTL,
        ));

        // Issuing a new ordinary invite MUST NOT supersede the pair-back invite!
        let (_ordinary, _) = ok_or_panic(server.core().issue_invite(
            ways,
            PeerGrantPreset::Observe.grant(),
            DEFAULT_INVITE_TTL,
        ));

        // Peer B presenting Peer A's pair-back token is rejected BEFORE client signature
        // verification (NotEligible) and leaves Peer A's token intact.
        let sigs_before = server.verifier().signature_verifications();
        assert!(
            dial_enroll_prepare_direct(
                server.addr(),
                &pair_back_invite,
                &peer_b,
                PairingProtocol::CURRENT,
            )
            .await
            .is_err()
        );
        assert_eq!(
            server.verifier().last_failure(),
            Some(PeerAuthFailure::NotEligible)
        );
        assert_eq!(
            server.verifier().signature_verifications(),
            sigs_before,
            "wrong peer presenting pair-back token must fail before signature verification"
        );

        // Peer A redeems its own bound pair-back invite cleanly!
        ok_or_panic(
            redeem_invite_v2_direct(
                server.addr(),
                &pair_back_invite,
                &peer_a,
                PairingProtocol::CURRENT,
                Some("counterpart-a".to_owned()),
                None,
            )
            .await,
        );
        assert_eq!(server.core().list_peers().len(), 1);
        assert_eq!(
            server
                .core()
                .peer_by_pin(&peer_a.fingerprint())
                .unwrap()
                .grant,
            PeerGrantPreset::Operate.grant()
        );

        server.shutdown();
    }

    #[tokio::test]
    async fn re_enrollment_replaces_existing_grant_and_only_connection_cn_token_is_authoritative() {
        let server_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [15; 32]);
        let server = PqDirectServer::start(
            server_signer.clone(),
            "workstation",
            PairingProtocol::CURRENT,
        )
        .await
        .unwrap();
        let peer = fresh_signer(IdentityKind::HardwareMlDsa87);
        let ways = vec![Way::Direct(server.addr())];

        // 1. Initial enrolment with Full grant (Unrestricted posture ceiling).
        let full_grant = PeerGrantPreset::Full.grant();
        let (invite1, _) = ok_or_panic(server.core().issue_invite(
            ways.clone(),
            full_grant.clone(),
            DEFAULT_INVITE_TTL,
        ));
        ok_or_panic(
            redeem_invite_v2_direct(
                server.addr(),
                &invite1,
                &peer,
                PairingProtocol::CURRENT,
                Some("laptop".to_owned()),
                None,
            )
            .await,
        );

        let (status, health1, _) = dial_health_direct(
            server.addr(),
            server_signer.fingerprint(),
            &peer,
            PairingProtocol::CURRENT,
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            health1
                .unwrap()
                .grant
                .grant_spoken_at(PairingProtocol::CURRENT.version),
            Some(full_grant.clone())
        );

        // 2. Re-enrolment with a stricter Observe grant (Ask posture ceiling) REPLACES the grant.
        let observe_grant = PeerGrantPreset::Observe.grant();
        assert_eq!(observe_grant.posture_ceiling(), PostureCeiling::Ask);
        let (invite2, _) = ok_or_panic(server.core().issue_invite(
            ways,
            observe_grant.clone(),
            DEFAULT_INVITE_TTL,
        ));

        // Attempt to enrol over a non-enrolment peer connection smuggling invite2's token in
        // JSON body -> MUST FAIL because ONLY the client leaf CN token is authoritative!
        let smuggled_body = serde_json::json!({
            "token": invite2.token.enrollment_common_name().as_str(),
            "protocol_version": PairingProtocol::CURRENT.version,
            "phase": "commit",
            "hostname": "laptop"
        });
        let smuggled_res = send_fresh_direct_request(
            PqDirectTarget {
                addr: server.addr(),
                expected_pin: server_signer.fingerprint(),
                signer: &peer,
                enrollment_token: None,
            },
            PairingProtocol::CURRENT,
            Method::POST,
            ENROLL_PATH,
            Bytes::from(serde_json::to_vec(&smuggled_body).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(smuggled_res.status, StatusCode::BAD_GATEWAY);
        let smuggled_err: crate::protocol::SessionError = smuggled_res.json().unwrap();
        assert_eq!(
            smuggled_err.code,
            SessionErrorCode::PairingAuthenticationFailed
        );
        // Grant is untouched!
        assert_eq!(
            server
                .core()
                .peer_by_pin(&peer.fingerprint())
                .unwrap()
                .grant,
            full_grant
        );

        // Legitimate re-enrolment carrying invite2's token in the client leaf CN succeeds
        // and replaces the existing grant!
        let outcome = ok_or_panic(
            redeem_invite_v2_direct(
                server.addr(),
                &invite2,
                &peer,
                PairingProtocol::CURRENT,
                Some("laptop".to_owned()),
                None,
            )
            .await,
        );
        assert_eq!(
            outcome
                .commit
                .grant
                .grant_spoken_at(outcome.commit.protocol_version),
            Some(observe_grant.clone())
        );
        let stored = server.core().peer_by_pin(&peer.fingerprint()).unwrap();
        assert_eq!(stored.grant, observe_grant);
        assert_eq!(stored.grant_edits, 1);
        assert_eq!(
            server.core().grant_replacements(),
            vec![GrantReplacement {
                peer: peer.fingerprint(),
                previous: full_grant,
                current: observe_grant.clone(),
            }]
        );

        let (status, health2, _) = dial_health_direct(
            server.addr(),
            server_signer.fingerprint(),
            &peer,
            PairingProtocol::CURRENT,
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            health2
                .unwrap()
                .grant
                .grant_spoken_at(PairingProtocol::CURRENT.version),
            Some(observe_grant)
        );

        // Verify EnrollmentRequestV2 never serializes an HTTP token field.
        let encoded_req = serde_json::to_value(&EnrollmentRequestV2 {
            protocol_version: PairingProtocol::CURRENT.version,
            phase: EnrollmentPhase::Prepare,
            hostname: None,
            offer: None,
        })
        .unwrap();
        assert!(
            encoded_req.get("token").is_none(),
            "EnrollmentRequestV2 must never serialize an HTTP token field"
        );
        let _ = InviteToken::from_bytes([0u8; 32]);

        server.shutdown();
    }
}
