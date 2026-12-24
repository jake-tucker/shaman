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
        Arc, Mutex as StdMutex, RwLock, Weak,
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
    Behind, ByteStream, EnrollmentPhase, MULTIPLEXED, PAIRING_WITHDRAWAL_PATH, PairingFailure,
    PairingHealth, PairingProtocol, WslListener,
    invite_v2::{
        InviteDecodeError, InviteErrorKind, InviteToken, InviteV2, encode_invite_v2_with_policy,
        parse_user_invite_v2,
    },
    pq::{
        ArrivalKind, AuthenticatedPeerConnection, BoundedArrivalInbox, ClientEligibility,
        CountingStream, ENROLL_PATH, EnrollmentRequestV2, EstablishedGuard,
        MultiplexerShutdownHandle, PqClientVerifier, PqRemoteStore, PqServingMultiplexer,
        ServingAdmissionConfig, ServingHandshakeAdmission, pq_server_config,
    },
};
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

use super::{
    ConnectionRevocation, InvalidationReason, RevocableConnections, ServingDiscoveryStore,
    failure_response, peer_name,
};
use crate::protocol::{
    InvitePreview, InviteText, PeerGrant, SessionErrorCode, SessionTimestamp, Way,
};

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
        let token = shaman_pairing::generate_invite_token().map_err(|_| {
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
        let encoded = encode_invite_v2_with_policy(
            &invite,
            shaman_pairing::DirectAddressPolicy::ALLOWING_LOOPBACK,
        )
        .map_err(|err| PairingFailure::new(SessionErrorCode::InvalidInviteWays, err.to_string()))?;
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
        let token = shaman_pairing::generate_invite_token().map_err(|_| {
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
        let encoded = encode_invite_v2_with_policy(
            &invite,
            shaman_pairing::DirectAddressPolicy::ALLOWING_LOOPBACK,
        )
        .map_err(|err| PairingFailure::new(SessionErrorCode::InvalidInviteWays, err.to_string()))?;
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

    /// Looks up an outstanding, unexpired token's expiry instant.
    pub(crate) fn outstanding_expiry(
        &self,
        token: &InviteToken,
        now: tokio::time::Instant,
    ) -> Option<tokio::time::Instant> {
        self.issued.iter().find_map(|issued| {
            (issued.token == *token
                && matches!(issued.state, TokenStateV2::Outstanding)
                && now < issued.expires_at)
                .then_some(issued.expires_at)
        })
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

impl PqStoredPeer {
    /// Converts this authenticated peer's declared strategy and algorithm into
    /// protocol [`crate::protocol::SavedIdentityDetails`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn saved_identity_details(&self) -> crate::protocol::SavedIdentityDetails {
        crate::protocol::SavedIdentityDetails {
            strategy: match self.strategy {
                IdentityStrategy::Hardware => crate::protocol::IdentityStrategyTag::Hardware,
                IdentityStrategy::Hybrid => crate::protocol::IdentityStrategyTag::Hybrid,
                IdentityStrategy::Software => crate::protocol::IdentityStrategyTag::Software,
            },
            algorithm: match self.algorithm {
                IdentityAlgorithm::MlDsa87 => crate::protocol::IdentityAlgorithmTag::MlDsa87,
                IdentityAlgorithm::MlDsa65 => crate::protocol::IdentityAlgorithmTag::MlDsa65,
                IdentityAlgorithm::MlDsa65EcdsaP256Sha512 => {
                    crate::protocol::IdentityAlgorithmTag::MlDsa65EcdsaP256Sha512
                }
            },
            unknown_attempt: false,
        }
    }

    /// Projects this authenticated peer into a client-facing [`crate::protocol::Peer`]
    /// carrying its full 64-hex fingerprint and saved identity details for offline display.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn to_protocol_peer(&self, connected: bool) -> crate::protocol::Peer {
        let hex = self.fingerprint.to_hex();
        crate::protocol::Peer {
            id: hex.clone(),
            fingerprint: hex,
            name: self.name.clone(),
            behind: false,
            connected,
            saved_grant: None,
            grant_revision: 0,
            active_paths: Vec::new(),
            paired_at: Some(self.paired_at),
            last_seen_at: Some(self.last_seen_at),
            grant: crate::protocol::StatedGrant::from(self.grant.clone()),
            identity: Some(self.saved_identity_details()),
            network_sharing: Default::default(),
        }
    }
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

/// Connections opened for a Peer fingerprint that has no live revocation yet
/// (such as enrolment connections opened before Commit, or tombstone
/// connections before re-enrolment). Attached to the Peer's live revocation
/// atomically on Commit, or revoked directly if the Peer is revoked.
type PqAwaitingRevocation = Arc<StdMutex<HashMap<Fingerprint, Vec<Weak<ConnectionRevocation>>>>>;

/// Staged Serving core implementing full-pin peer, revocation, and remote
/// lookups, tokenless connection-bound Prepare/Commit, pin-based pair-back
/// binding, and grant replacement.
///
/// Lock acquisition order (strictly preserved across all methods):
/// `invites` -> `peers` -> `revocations` -> `awaiting_revocation`.
#[derive(Clone)]
pub(crate) struct PqServingCore {
    signer: IdentitySigner,
    hostname: String,
    protocol: PairingProtocol,
    invites: Arc<StdMutex<PqInviteLedger>>,
    peers: Arc<RwLock<Vec<PqStoredPeer>>>,
    revocations: Arc<RwLock<HashMap<Fingerprint, Arc<ConnectionRevocation>>>>,
    awaiting_revocation: PqAwaitingRevocation,
    connections: Arc<RevocableConnections>,
    remotes: PqRemoteStore,
    grant_replacements: Arc<StdMutex<Vec<GrantReplacement>>>,
    commit_writes: Arc<AtomicU64>,
    invite_changes: watch::Sender<u64>,
    discovery_secret: Option<ServingDiscoveryStore>,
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
            awaiting_revocation: Arc::default(),
            connections: Arc::default(),
            remotes: PqRemoteStore::new(),
            grant_replacements: Arc::default(),
            commit_writes: Arc::new(AtomicU64::new(0)),
            invite_changes: watch::channel(0).0,
            discovery_secret: None,
            now,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn with_discovery_store(mut self, store: ServingDiscoveryStore) -> Self {
        self.discovery_secret = Some(store);
        self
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
        let result = self
            .invites
            .lock()
            .expect("PQ invite ledger lock is not poisoned")
            .issue_invite_at(
                self.fingerprint(),
                self.hostname.clone(),
                ways,
                grant,
                now + ttl,
            );
        if result.is_ok() {
            self.notify_invite_changed();
        }
        result
    }

    /// Returns `Some(expires_at)` if `token` is currently `Outstanding` and
    /// unexpired at `now`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn outstanding_invite_expiry(
        &self,
        token: &InviteToken,
        now: tokio::time::Instant,
    ) -> Option<tokio::time::Instant> {
        self.invites
            .lock()
            .expect("PQ invite ledger lock is not poisoned")
            .outstanding_expiry(token, now)
    }

    /// Subscribes to invite ledger changes (supersession, commit redemption,
    /// discard, trust clear).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn subscribe_invite_changes(&self) -> watch::Receiver<u64> {
        self.invite_changes.subscribe()
    }

    fn notify_invite_changed(&self) {
        self.invite_changes.send_modify(|epoch| {
            *epoch = epoch.wrapping_add(1);
        });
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

    /// Decodes and previews a user-supplied version 2 Invite without dialling
    /// any way, computing `reaches_here` against enrolled full-pin peers and
    /// preserving v1 vs future vs malformed error wording (ADR-0118, staged for
    /// cutover #1146).
    #[allow(dead_code)]
    pub(crate) fn preview_invite_v2(
        &self,
        invite: &str,
    ) -> std::result::Result<InvitePreview, PairingFailure> {
        let parsed = parse_user_invite_v2(invite).map_err(invite_decode_error_to_failure)?;
        let reaches_here = self.peer_by_pin(&parsed.serving_pin).is_some();
        Ok(parsed.preview(reaches_here))
    }

    /// Discards every outstanding Invite.
    pub(crate) fn discard_invites(&self) {
        self.invites
            .lock()
            .expect("PQ invite ledger lock is not poisoned")
            .discard_all();
        self.notify_invite_changed();
    }

    /// Clears all in-memory pairing trust on this Serving core (invites,
    /// enrolled peers, revocation tombstones, awaiting connections, every
    /// registered live connection, and remote records) in strict lock order,
    /// revoking any active peer connections — including connections registered
    /// between `connections.register()` and `bind_connection_revocation()`.
    pub(crate) fn clear_all_trust(&self) {
        let mut invites = self
            .invites
            .lock()
            .expect("PQ invite ledger lock is not poisoned");
        let mut peers = self.peers.write().expect("PQ peers lock is not poisoned");
        let mut revocations = self
            .revocations
            .write()
            .expect("PQ revocations lock is not poisoned");
        let mut awaiting = self
            .awaiting_revocation
            .lock()
            .expect("PQ awaiting revocation lock is not poisoned");
        if let Some(store) = &self.discovery_secret {
            let _ = store.invalidate_for_identity_replacement(Some(self.fingerprint()));
        }
        invites.discard_all();
        peers.clear();
        for revocation in revocations.values() {
            revocation.revoke();
        }
        revocations.clear();
        for waiting in awaiting.drain().flat_map(|(_, list)| list) {
            if let Some(conn) = waiting.upgrade() {
                conn.revoke();
            }
        }
        drop(awaiting);
        drop(revocations);
        drop(peers);
        drop(invites);
        self.connections.revoke_all();
        self.remotes.clear();
        self.notify_invite_changed();
    }

    #[cfg(test)]
    pub(crate) fn register_connection_for_test(&self) -> Arc<ConnectionRevocation> {
        self.connections.register()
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
    /// removes the peer record, cuts all live connections (both post-Commit and
    /// any pre-Commit connections awaiting revocation), retains a revocation
    /// tombstone so the peer receives HTTP 401 after fresh TLS proof, and
    /// retires any bound pair-back tokens.
    ///
    /// Keeps `invites` -> `peers` -> `revocations` -> `awaiting_revocation`
    /// locked together so no concurrent Commit can interleave between removing
    /// the peer record and installing the tombstone.
    pub(crate) fn revoke_peer(&self, pin: &Fingerprint) -> bool {
        let mut invites = self
            .invites
            .lock()
            .expect("PQ invite ledger lock is not poisoned");
        let mut peers = self.peers.write().expect("PQ peers lock is not poisoned");
        let will_remove = peers.iter().any(|peer| peer.fingerprint == *pin);
        let guard = will_remove
            .then(|| {
                self.discovery_secret.as_ref().map(|store| {
                    store.begin_membership_removal(
                        Some(self.fingerprint()),
                        InvalidationReason::PeerRemoved,
                    )
                })
            })
            .flatten();
        let before = peers.len();
        peers.retain(|peer| peer.fingerprint != *pin);
        let removed = peers.len() != before;
        let remaining_pins: Vec<Fingerprint> = peers.iter().map(|peer| peer.fingerprint).collect();
        if removed {
            let mut revocations = self
                .revocations
                .write()
                .expect("PQ revocations lock is not poisoned");
            let revocation = revocations.entry(*pin).or_default();
            revocation.revoke();
            let awaiting = self
                .awaiting_revocation
                .lock()
                .expect("PQ awaiting revocation lock is not poisoned")
                .remove(pin);
            for connection in awaiting.into_iter().flatten().filter_map(|c| c.upgrade()) {
                connection.revoke();
            }
            drop(revocations);
            invites.retire_bound_to(pin);
        }
        // Keep `peers` write lock held through `finish_membership_removal` so
        // no concurrent update or staged commit can read or authorize the
        // replacement secret for the removed peer.
        if let (Some(store), Some(guard)) = (&self.discovery_secret, guard) {
            store.finish_membership_removal(
                guard,
                Some(self.fingerprint()),
                &remaining_pins,
                removed,
            );
        }
        drop(peers);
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
        let mut invites = self
            .invites
            .lock()
            .expect("PQ invite ledger lock is not poisoned");
        let mut peers = self.peers.write().expect("PQ peers lock is not poisoned");
        let will_remove = peers.iter().any(|peer| peer.fingerprint == pin);
        if !will_remove {
            return Err(PairingFailure::new(
                SessionErrorCode::PairingAuthenticationFailed,
                "Peer is not enrolled",
            ));
        }
        let guard = self.discovery_secret.as_ref().map(|store| {
            store.begin_membership_removal(
                Some(self.fingerprint()),
                InvalidationReason::PeerWithdrawn,
            )
        });
        peers.retain(|peer| peer.fingerprint != pin);
        let remaining_pins: Vec<Fingerprint> = peers.iter().map(|peer| peer.fingerprint).collect();
        invites.retire_bound_to(&pin);
        // Keep `peers` write lock held through `finish_membership_removal` so
        // no concurrent update or staged commit can read or authorize the
        // replacement secret for the withdrawn peer.
        if let (Some(store), Some(guard)) = (&self.discovery_secret, guard) {
            store.finish_membership_removal(guard, Some(self.fingerprint()), &remaining_pins, true);
        }
        drop(peers);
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
        self.enroll_inner(conn, request).map(|(grant, _)| grant)
    }

    fn enroll_inner(
        &self,
        conn: &AuthenticatedPeerConnection,
        request: EnrollmentRequestV2,
    ) -> std::result::Result<
        (
            PeerGrant,
            Option<shaman_pairing::discovery::DiscoverySecret>,
        ),
        PairingFailure,
    > {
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
                    "Invite was superseded by a newer invite",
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
            return Ok((issued.grant.clone(), None));
        }

        // Atomic Commit: write/replace peer record and spend token under the ledger lock.
        let grant = issued.grant.clone();
        let peer_id_hex = peer_pin.to_hex();
        let now = SessionTimestamp::now();

        // Atomic Commit: hold `invites` -> `peers` -> `revocations` ->
        // `awaiting_revocation` so peer insertion, tombstone clearing, and
        // attaching pre-Commit connections are atomic with respect to
        // `revoke_peer`.
        let (held_before, discovery_secret) = {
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

            // Clear any prior revocation tombstone, ensure a live revocation
            // entry, and attach every pre-Commit connection awaiting revocation.
            let mut revocations = self
                .revocations
                .write()
                .expect("PQ revocations lock is not poisoned");
            let revocation = match revocations
                .get(&peer_pin)
                .filter(|revocation| revocation.is_live())
            {
                Some(revocation) => revocation.clone(),
                None => {
                    let fresh = Arc::new(ConnectionRevocation::default());
                    revocations.insert(peer_pin, fresh.clone());
                    fresh
                }
            };
            let awaiting = self
                .awaiting_revocation
                .lock()
                .expect("PQ awaiting revocation lock is not poisoned")
                .remove(&peer_pin);
            for connection in awaiting.into_iter().flatten().filter_map(|c| c.upgrade()) {
                revocation.revokes_with_it(&connection);
            }
            drop(revocations);
            // Authorize and capture the serving discovery secret while holding
            // the `peers` write lock so no concurrent removal/withdrawal can
            // interleave before `authorized_pins` is updated.
            let discovery_secret = self.discovery_secret.as_ref().and_then(|store| {
                store
                    .secret_for_enrolled_peer(peer_pin, self.fingerprint())
                    .map(|(_, secret)| secret)
            });

            (existing.map(|peer| peer.grant), discovery_secret)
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

        issued.state = TokenStateV2::Spent { by: peer_pin };
        drop(invites);
        self.notify_invite_changed();
        Ok((grant, discovery_secret))
    }

    /// Staged Phase 1 enrolment handler returning [`shaman_pairing::EnrollmentResponse`]:
    /// omits `discovery_secret` on `Prepare` and includes it only on successful
    /// `Commit` when discovery state is active (including paused grants).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn enroll_staged(
        &self,
        conn: &AuthenticatedPeerConnection,
        request: EnrollmentRequestV2,
    ) -> std::result::Result<shaman_pairing::EnrollmentResponse, PairingFailure> {
        let phase = request.phase;
        let (grant, secret) = self.enroll_inner(conn, request)?;
        match phase {
            EnrollmentPhase::Prepare => Ok(shaman_pairing::EnrollmentResponse::prepare(
                self.hostname.clone(),
                self.protocol.version,
                grant.into(),
            )),
            EnrollmentPhase::Commit => Ok(shaman_pairing::EnrollmentResponse::commit(
                self.hostname.clone(),
                self.protocol.version,
                grant.into(),
                secret,
            )),
        }
    }

    /// Builds a staged Phase 1 authenticated update snapshot for an enrolled
    /// Peer (including paused Peers), returning `None` if the caller is not
    /// currently enrolled.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn staged_pairing_update(
        &self,
        conn: &AuthenticatedPeerConnection,
    ) -> Option<shaman_pairing::PairingUpdate> {
        self.staged_pairing_update_for_pin(&conn.fingerprint())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn staged_pairing_update_for_pin(
        &self,
        pin: &Fingerprint,
    ) -> Option<shaman_pairing::PairingUpdate> {
        // Hold `peers` read lock across membership check and secret
        // authorization/read so a concurrent `revoke_peer` / `withdraw_peer` /
        // `clear_all_trust` (which holds `peers` write lock across rotation)
        // can never race and leak a replacement secret or stray pin.
        let peers = self.peers.read().expect("PQ peers lock is not poisoned");
        let peer = peers.iter().find(|peer| peer.fingerprint == *pin)?;
        let secret = self.discovery_secret.as_ref().and_then(|store| {
            store
                .secret_for_enrolled_peer(peer.fingerprint, self.fingerprint())
                .map(|(_, secret)| secret)
        });
        Some(shaman_pairing::PairingUpdate {
            direct: shaman_pairing::DirectListenerOffer::Closed,
            relays: Vec::new(),
            offer: None,
            grant: peer.grant.clone().into(),
            discovery_secret: secret,
            transport_support: shaman_pairing::TransportSupport::empty(),
            network_sharing: None,
        })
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
            return;
        }
        // Record under awaiting_revocation while holding `revocations` read
        // lock so no concurrent Commit can create a live revocation between
        // seeing none and recording this connection.
        let mut awaiting = self
            .awaiting_revocation
            .lock()
            .expect("PQ awaiting revocation lock is not poisoned");
        awaiting.retain(|_, connections| {
            connections.retain(|entry| entry.strong_count() > 0);
            !connections.is_empty()
        });
        awaiting
            .entry(*pin)
            .or_default()
            .push(Arc::downgrade(connection));
    }
}

/// Direct fresh-mTLS 1.3 + HTTP/2 Serving test harness exercising the full
/// Revocable established PQ mTLS stream that releases its serving handshake
/// admission slot upon establishment and drops its [`EstablishedGuard`] when
/// the HTTP/2 session ends.
struct RevocablePqStream {
    stream: tokio_rustls::server::TlsStream<CountingStream<Box<dyn ByteStream>>>,
    connection_revocation: Arc<ConnectionRevocation>,
    _established: EstablishedGuard,
}

impl tokio::io::AsyncRead for RevocablePqStream {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if self.connection_revocation.poll(cx) {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "Pairing connection was revoked",
            )));
        }
        std::pin::Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for RevocablePqStream {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if self.connection_revocation.poll(cx) {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "Pairing connection was revoked",
            )));
        }
        std::pin::Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if self.connection_revocation.poll(cx) {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "Pairing connection was revoked",
            )));
        }
        std::pin::Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// staged PQ stack (`PqServingCore` + `pq_server_config` + shared
/// `ServingHandshakeAdmission` + `axum` routes).
pub(crate) struct PqDirectServer {
    addr: SocketAddr,
    core: PqServingCore,
    verifier: Arc<PqClientVerifier>,
    admission: ServingHandshakeAdmission,
    multiplexer_shutdown: MultiplexerShutdownHandle,
    carried_inbox: BoundedArrivalInbox,
    quic_inbox: BoundedArrivalInbox,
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
        Self::start_with_admission(core, ServingAdmissionConfig::default(), None).await
    }

    pub(crate) async fn start_with_admission(
        core: PqServingCore,
        admission_config: ServingAdmissionConfig,
        wsl_listener: Option<Box<dyn WslListener>>,
    ) -> Result<Self> {
        let direct_tls = pq_server_config(
            core.signer(),
            core.eligibility(),
            vec![MULTIPLEXED.to_vec()],
            false,
        )
        .context("build PQ direct Serving TLS config")?;
        let carried_tls = pq_server_config(
            core.signer(),
            core.eligibility(),
            vec![MULTIPLEXED.to_vec()],
            true,
        )
        .context("build PQ carried Serving TLS config")?;
        let verifier = direct_tls.verifier.clone();
        let direct_acceptor = TlsAcceptor::from(direct_tls.config);
        let carried_acceptor = TlsAcceptor::from(carried_tls.config);

        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .context("bind PQ direct test listener")?;
        let addr = listener.local_addr().context("read bound local addr")?;

        let admission = ServingHandshakeAdmission::new(admission_config);
        let mut multiplexer =
            PqServingMultiplexer::start(admission.clone(), direct_acceptor, carried_acceptor, 128);
        multiplexer.attach_tcp_listener(listener, None);
        if let Some(wsl) = wsl_listener {
            multiplexer.attach_wsl_listener(wsl, None);
        }
        let multiplexer_shutdown = multiplexer.shutdown_handle();
        let carried_inbox = multiplexer.carried_inbox();
        let quic_inbox = multiplexer.quic_inbox();

        let router = Router::new()
            .route(ENROLL_PATH, post(pq_enroll_handler))
            .route("/health", get(pq_health_handler))
            .route(PAIRING_WITHDRAWAL_PATH, post(pq_withdraw_handler));
        #[cfg(test)]
        let router = router
            .route("/_test/staged-enroll", post(pq_staged_enroll_handler))
            .route("/_test/staged-update", get(pq_staged_update_handler));
        let router = router.with_state(core.clone());

        let serve_core = core.clone();
        let task = tokio::spawn(async move {
            while let Some(established) = multiplexer.next_established().await {
                let router = router.clone();
                let core = serve_core.clone();
                tokio::spawn(async move {
                    let conn = established.authenticated;
                    let connection_revocation = core.connections.register();
                    core.bind_connection_revocation(&conn.fingerprint(), &connection_revocation);
                    let _kind: ArrivalKind = established.kind;
                    let revocable = RevocablePqStream {
                        stream: established.stream,
                        connection_revocation,
                        _established: established._established,
                    };
                    let service =
                        TowerToHyperService::new(router.layer(axum::Extension(ConnectInfo(conn))));
                    let h2 = hyper::server::conn::http2::Builder::new(TokioExecutor::new());
                    let _ = h2.serve_connection(TokioIo::new(revocable), service).await;
                });
            }
            multiplexer.shutdown();
        });

        Ok(Self {
            addr,
            core,
            verifier,
            admission,
            multiplexer_shutdown,
            carried_inbox,
            quic_inbox,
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

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn admission(&self) -> &ServingHandshakeAdmission {
        &self.admission
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn carried_inbox(&self) -> BoundedArrivalInbox {
        self.carried_inbox.clone()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn quic_inbox(&self) -> BoundedArrivalInbox {
        self.quic_inbox.clone()
    }

    pub(crate) fn shutdown(&self) {
        self.multiplexer_shutdown.shutdown();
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
    match core.enroll_staged(&conn, request) {
        Ok(resp) => Json(resp).into_response(),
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
        transport_support: shaman_pairing::TransportSupport::empty(),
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
async fn pq_staged_enroll_handler(
    State(core): State<PqServingCore>,
    axum::Extension(ConnectInfo(conn)): axum::Extension<ConnectInfo<AuthenticatedPeerConnection>>,
    Json(request): Json<EnrollmentRequestV2>,
) -> Response {
    match core.enroll_staged(&conn, request) {
        Ok(staged) => Json(staged).into_response(),
        Err(failure) => failure_response(failure),
    }
}

#[cfg(test)]
async fn pq_staged_update_handler(
    State(core): State<PqServingCore>,
    axum::Extension(ConnectInfo(conn)): axum::Extension<ConnectInfo<AuthenticatedPeerConnection>>,
) -> Response {
    match core.staged_pairing_update(&conn) {
        Some(update) => Json(update).into_response(),
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

/// Maps a version 2 Invite decode error into a [`PairingFailure`], preserving
/// the exact old-machine vs local-update vs malformed message.
#[allow(dead_code)]
pub(crate) fn invite_decode_error_to_failure(error: InviteDecodeError) -> PairingFailure {
    let code = match error.kind() {
        InviteErrorKind::OlderVersion | InviteErrorKind::NewerVersion => {
            SessionErrorCode::UnsupportedInviteVersion
        }
        InviteErrorKind::Malformed => SessionErrorCode::InvalidInvite,
    };
    PairingFailure::new(code, error.message())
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
    async fn all_16_ordered_strategies_complete_prepare_commit_and_reconnect_carried_through_relay()
    {
        use shaman_pairing::{
            pq::{RELAY_TAKE_UPS_AT_ONCE, dial_health_carried, redeem_invite_v2_carried},
            relay::v2::{PqDialer, PqRelayPresence, PqRelayPresenceConfig, Stop},
        };
        use shaman_relay::{
            Admission, AdmissionRule, Identity as RelayIdentity, RelayConfig, ScriptedProvider,
        };

        let relay_dir = tempfile::tempdir().expect("relay tempdir");
        let provider = Arc::new(ScriptedProvider::new().standing_in_for("github"));
        let admission = Admission::by([provider.clone() as Arc<dyn AdmissionRule>]);
        let probe = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .expect("bind ephemeral port");
        let relay_socket = probe.local_addr().expect("relay local addr");
        drop(probe);
        let relay_addr = format!("http://{relay_socket}");
        let relay_cfg = RelayConfig::new(
            relay_socket,
            relay_dir.path().join("relay.db"),
            relay_addr.clone(),
        )
        .with_connection_log(std::io::sink())
        .with_admission(admission)
        .with_greeting_timeout(Duration::from_secs(5))
        .with_join_timeout(Duration::from_secs(5));
        let relay = shaman_relay::start(relay_cfg, provider.clone())
            .await
            .expect("start unstable-3 relay");

        let dialer = PqDialer::new();
        let stop = Arc::new(Stop::default());

        let log_in = |signer: IdentitySigner, label: String| {
            let dialer = dialer.clone();
            let relay_addr = relay_addr.clone();
            let provider = provider.clone();
            async move {
                let (mut conv, _) = dialer
                    .open(&relay_addr, &signer, Duration::from_secs(5))
                    .await
                    .expect("open unstable-3 relay for login");
                conv.say(&shaman_relay_protocol::v2::ServerMessage::BeginLogin { hostname: label })
                    .await
                    .expect("send BeginLogin");
                let shaman_relay_protocol::v2::RelayMessage::LoginStarted { user_code, .. } =
                    conv.hear().await.expect("expect LoginStarted")
                else {
                    panic!("expected LoginStarted");
                };
                assert!(provider.approve(
                    &user_code,
                    RelayIdentity {
                        subject: "matrix-16".to_owned(),
                        username: "matrix-user".to_owned(),
                    },
                ));
                assert!(matches!(
                    conv.hear().await,
                    Some(shaman_relay_protocol::v2::RelayMessage::LoginDone { .. })
                ));
                conv.close().await;
            }
        };

        for (si, server_kind) in IdentityKind::ALL.into_iter().enumerate() {
            let (server_signer, server_signs) =
                counting_signer(deterministic_signer(server_kind, [si as u8 + 101; 32]));
            log_in(server_signer.clone(), format!("carried-server-{si}")).await;

            let server = PqDirectServer::start(
                server_signer.clone(),
                format!("carried-server-{si}"),
                PairingProtocol::CURRENT,
            )
            .await
            .unwrap();

            let mut presence = PqRelayPresence::start(
                dialer.clone(),
                relay_addr.clone(),
                server_signer.clone(),
                server.carried_inbox(),
                Arc::clone(&stop),
                PqRelayPresenceConfig {
                    answer_timeout: Duration::from_secs(5),
                    handshake_timeout: Duration::from_secs(10),
                    retry_initial: Duration::from_millis(15),
                    retry_max: Duration::from_millis(100),
                    max_take_ups_at_once: RELAY_TAKE_UPS_AT_ONCE,
                    jitter_seed: Some(si as u64 + 1),
                },
            );
            assert!(
                tokio::time::timeout(Duration::from_secs(5), presence.wait_until_waiting())
                    .await
                    .expect("server relay presence waiting")
            );

            let ways = vec![Way::Relay(relay_addr.clone())];
            let expected_grant = PeerGrantPreset::Operate.grant();

            for (ci, client_kind) in IdentityKind::ALL.into_iter().enumerate() {
                let (client_signer, client_signs) =
                    counting_signer(deterministic_signer(client_kind, [ci as u8 + 140; 32]));
                log_in(client_signer.clone(), format!("carried-client-{si}-{ci}")).await;

                let server_signs_before = server_signs.load(Ordering::Acquire);
                let client_signs_before = client_signs.load(Ordering::Acquire);

                let (_invite, encoded) = ok_or_panic(server.core().issue_invite(
                    ways.clone(),
                    expected_grant.clone(),
                    DEFAULT_INVITE_TTL,
                ));
                let decoded = parse_invite_v2(&encoded).unwrap();
                assert_eq!(decoded.serving_pin, server_signer.fingerprint());

                // Full two-phase Prepare + Commit over two separate fresh carried connections.
                let outcome = redeem_invite_v2_carried(
                    &dialer,
                    &relay_addr,
                    &decoded,
                    &client_signer,
                    PairingProtocol::CURRENT,
                    Some(format!("carried-client-{ci}")),
                    None,
                    Duration::from_secs(5),
                    Arc::clone(&stop),
                )
                .await
                .unwrap_or_else(|err| {
                    panic!(
                        "({server_kind:?}, {client_kind:?}) carried enrolment failed: {}",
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
                    .expect("carried enrolled peer stored by full pin");
                assert_eq!(stored.strategy, client_signer.strategy());
                assert_eq!(stored.algorithm, client_signer.algorithm());
                assert_eq!(stored.grant, expected_grant);

                // Fresh non-enrolment carried reconnect to /health proves post-enrolment peer access.
                let (status, health, auth_srv) = dial_health_carried(
                    &dialer,
                    &relay_addr,
                    server_signer.fingerprint(),
                    &client_signer,
                    PairingProtocol::CURRENT,
                    Duration::from_secs(5),
                    Arc::clone(&stop),
                )
                .await
                .unwrap_or_else(|err| {
                    panic!("({server_kind:?}, {client_kind:?}) carried reconnect failed: {err}")
                });
                assert_eq!(status, StatusCode::OK);
                let health = health.expect("carried health response body");
                assert_eq!(
                    health.grant.grant_spoken_at(health.protocol_version),
                    Some(expected_grant.clone())
                );
                assert_eq!(auth_srv.identity(), server_signer.identity());

                // Each carried connection costs TWO fresh signatures per side (relay WS proof +
                // end-to-end PQ mTLS CertificateVerify): 3 connections = 6 fresh signatures each.
                assert_eq!(
                    client_signs.load(Ordering::Acquire) - client_signs_before,
                    6,
                    "({server_kind:?}, {client_kind:?}): client must prove afresh on relay join + mTLS for Prepare, Commit, and Health"
                );
                assert_eq!(
                    server_signs.load(Ordering::Acquire) - server_signs_before,
                    6,
                    "({server_kind:?}, {client_kind:?}): server must prove afresh on relay accept + mTLS for Prepare, Commit, and Health"
                );

                let remotes = PqRemoteStore::new();
                let saved_remote = remotes.upsert_authenticated(
                    &auth_srv,
                    outcome.commit.hostname.clone(),
                    ways.clone(),
                    expected_grant.clone(),
                );
                assert_eq!(saved_remote.strategy, server_signer.strategy());
                assert_eq!(saved_remote.algorithm, server_signer.algorithm());
            }

            presence.shutdown();
            server.shutdown();
        }

        relay.shutdown().await.expect("shutdown unstable-3 relay");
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
                .expect_err("replayed spent token must fail");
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
        let prepare_body = Bytes::from(
            serde_json::to_vec(&EnrollmentRequestV2 {
                protocol_version: PairingProtocol::CURRENT.version,
                phase: EnrollmentPhase::Prepare,
                hostname: None,
                offer: None,
                network_sharing: None,
                network_sharing_seq: None,
                acked_serving_share: None,
                offer_network_read: None,
                offer_network_sharing: None,
                network_sharing_reviewed: false,
                retained_identity: false,
            })
            .unwrap(),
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
                prepare_body,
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
                .expect_err("superseded invite must fail Prepare");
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
                .expect_err("invite2 must be superseded by short_invite");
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
        .expect_err("expired invite must fail Commit even after Prepare succeeded");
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
            network_sharing: None,
            network_sharing_seq: None,
            acked_serving_share: None,
            offer_network_read: None,
            offer_network_sharing: None,
            network_sharing_reviewed: false,
            retained_identity: false,
        })
        .unwrap();
        assert!(
            encoded_req.get("token").is_none(),
            "EnrollmentRequestV2 must never serialize an HTTP token field"
        );

        server.shutdown();
    }

    #[tokio::test]
    async fn revoke_peer_cuts_pre_commit_and_post_commit_live_connections_and_re_enrolment_clears_tombstone()
     {
        use http::{Method, Request, header};
        use http_body_util::{BodyExt, Full};
        use hyper::client::conn::http2;
        use shaman_pairing::{SERVING_IDENTITY_NAME, pq::dial_direct_pq_tls};

        let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [41; 32]);
        let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [42; 32]);
        let server = PqDirectServer::start(
            server_signer.clone(),
            "workstation",
            PairingProtocol::CURRENT,
        )
        .await
        .unwrap();
        let ways = vec![Way::Direct(server.addr())];
        let (invite1, _) = ok_or_panic(server.core().issue_invite(
            ways.clone(),
            PeerGrantPreset::Full.grant(),
            DEFAULT_INVITE_TTL,
        ));

        // 1. Open a live connection BEFORE Commit completes (during Prepare) and
        //    keep it open across Commit so it must be tracked via awaiting_revocation.
        let (pre_stream, _, _) = dial_direct_pq_tls(
            server.addr(),
            server_signer.fingerprint(),
            &peer,
            Some(&invite1.token),
        )
        .await
        .unwrap();
        let (mut pre_sender, pre_conn) =
            http2::handshake(TokioExecutor::new(), TokioIo::new(pre_stream))
                .await
                .unwrap();
        let pre_driver = tokio::spawn(pre_conn);

        let prepare_body = Bytes::from(
            serde_json::to_vec(&EnrollmentRequestV2 {
                protocol_version: PairingProtocol::CURRENT.version,
                phase: EnrollmentPhase::Prepare,
                hostname: None,
                offer: None,
                network_sharing: None,
                network_sharing_seq: None,
                acked_serving_share: None,
                offer_network_read: None,
                offer_network_sharing: None,
                network_sharing_reviewed: false,
                retained_identity: false,
            })
            .unwrap(),
        );
        let pre_resp = pre_sender
            .send_request(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("https://{SERVING_IDENTITY_NAME}{ENROLL_PATH}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Full::new(prepare_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pre_resp.status(), StatusCode::OK);
        let _ = pre_resp.into_body().collect().await.unwrap();

        // 2. Complete Commit on a separate fresh connection.
        ok_or_panic(
            dial_enroll_commit_direct(
                server.addr(),
                &invite1,
                &peer,
                PairingProtocol::CURRENT,
                Some("laptop".to_owned()),
                None,
            )
            .await,
        );

        // 3. Open a second live standing connection AFTER Commit.
        let (post_stream, _, _) =
            dial_direct_pq_tls(server.addr(), server_signer.fingerprint(), &peer, None)
                .await
                .unwrap();
        let (mut post_sender, post_conn) =
            http2::handshake(TokioExecutor::new(), TokioIo::new(post_stream))
                .await
                .unwrap();
        let post_driver = tokio::spawn(post_conn);

        // Confirm BOTH live connections (pre-Commit and post-Commit) serve /health 200 OK.
        for sender in [&mut pre_sender, &mut post_sender] {
            let resp = sender
                .send_request(
                    Request::builder()
                        .method(Method::GET)
                        .uri(format!("https://{SERVING_IDENTITY_NAME}/health"))
                        .body(Full::new(Bytes::new()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let _ = resp.into_body().collect().await.unwrap();
        }

        // 4. Revoke the peer: BOTH live connections must be cut immediately!
        assert!(server.core().revoke_peer(&peer.fingerprint()));
        assert!(server.core().is_revoked_pin(&peer.fingerprint()));

        tokio::time::timeout(Duration::from_secs(2), pre_driver)
            .await
            .expect("pre-Commit live connection must close promptly on revoke_peer")
            .ok();
        tokio::time::timeout(Duration::from_secs(2), post_driver)
            .await
            .expect("post-Commit live connection must close promptly on revoke_peer")
            .ok();

        assert!(
            pre_sender
                .send_request(
                    Request::builder()
                        .method(Method::GET)
                        .uri(format!("https://{SERVING_IDENTITY_NAME}/health"))
                        .body(Full::new(Bytes::new()))
                        .unwrap(),
                )
                .await
                .is_err(),
            "revoked pre-Commit connection must reject further requests"
        );
        assert!(
            post_sender
                .send_request(
                    Request::builder()
                        .method(Method::GET)
                        .uri(format!("https://{SERVING_IDENTITY_NAME}/health"))
                        .body(Full::new(Bytes::new()))
                        .unwrap(),
                )
                .await
                .is_err(),
            "revoked post-Commit connection must reject further requests"
        );

        // Fresh connection under tombstone receives HTTP 401.
        let (status, health, _) = dial_health_direct(
            server.addr(),
            server_signer.fingerprint(),
            &peer,
            PairingProtocol::CURRENT,
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(health.is_none());

        // 5. Post-revocation re-enrolment with a new invite clears the tombstone
        //    and restores peer access with the new grant.
        let new_grant = PeerGrantPreset::Operate.grant();
        let (invite2, _) = ok_or_panic(server.core().issue_invite(
            ways,
            new_grant.clone(),
            DEFAULT_INVITE_TTL,
        ));
        ok_or_panic(
            redeem_invite_v2_direct(
                server.addr(),
                &invite2,
                &peer,
                PairingProtocol::CURRENT,
                Some("laptop-repaired".to_owned()),
                None,
            )
            .await,
        );
        assert!(
            !server.core().is_revoked_pin(&peer.fingerprint()),
            "re-enrolment after revocation must clear the tombstone"
        );
        let (status, health, _) = dial_health_direct(
            server.addr(),
            server_signer.fingerprint(),
            &peer,
            PairingProtocol::CURRENT,
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            health
                .unwrap()
                .grant
                .grant_spoken_at(PairingProtocol::CURRENT.version),
            Some(new_grant)
        );

        server.shutdown();
    }

    #[tokio::test]
    async fn direct_tls_preserves_structured_auth_failures_and_enforces_answer_budget() {
        use rustls::sign::SingleCertAndKey;
        use shaman_identity::{CallbackSigner, DecodeError, VerifyError};
        use shaman_pairing::{
            PAIRING_ANSWER_BUDGET,
            pq::{
                LeafError, PqDialError, dial_direct_pq_tls, leaf::testing as leaf_testing,
                pq_server_config_with_resolver, tls::certified_custom_leaf,
            },
        };

        #[derive(Debug)]
        struct AllowAll;
        impl ClientEligibility for AllowAll {
            fn is_eligible(
                &self,
                _identity: &CanonicalIdentity,
                _enrollment_token: Option<&InviteToken>,
            ) -> bool {
                true
            }
        }

        async fn spawn_custom_tls_server(
            server_cfg: Arc<rustls::ServerConfig>,
            response_body: Vec<u8>,
        ) -> (SocketAddr, JoinHandle<()>) {
            let acceptor = TlsAcceptor::from(server_cfg);
            let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
                .await
                .unwrap();
            let addr = listener.local_addr().unwrap();
            let task = tokio::spawn(async move {
                while let Ok((tcp, _)) = listener.accept().await {
                    let acceptor = acceptor.clone();
                    let body = response_body.clone();
                    tokio::spawn(async move {
                        let Ok(stream) = acceptor.accept(tcp).await else {
                            return;
                        };
                        let router = Router::new().route(
                            "/oversize",
                            get(move || {
                                let body = body.clone();
                                async move { (StatusCode::OK, body) }
                            }),
                        );
                        let service = TowerToHyperService::new(router);
                        let h2 = hyper::server::conn::http2::Builder::new(TokioExecutor::new());
                        let _ = h2.serve_connection(TokioIo::new(stream), service).await;
                    });
                }
            });
            (addr, task)
        }

        let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [51; 32]);
        let other_signer = deterministic_signer(IdentityKind::HardwareMlDsa65, [52; 32]);
        let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [53; 32]);
        let token = InviteToken::from_bytes([0x55; InviteToken::LEN]);

        // 1. WrongPin preserved on direct dial and enrolment prepare
        let normal_server = PqDirectServer::start(
            server_signer.clone(),
            "workstation",
            PairingProtocol::CURRENT,
        )
        .await
        .unwrap();
        let err = dial_direct_pq_tls(
            normal_server.addr(),
            other_signer.fingerprint(),
            &client_signer,
            Some(&token),
        )
        .await
        .err()
        .expect("wrong pin must fail");
        assert_eq!(
            err.auth_failure(),
            Some(&PeerAuthFailure::WrongPin {
                expected: other_signer.fingerprint(),
                actual: server_signer.fingerprint(),
            })
        );
        let wrong_pin_invite = InviteV2 {
            serving_pin: other_signer.fingerprint(),
            token: token.clone(),
            hostname: "workstation".to_owned(),
            ways: vec![Way::Direct(normal_server.addr())],
        };
        let prepare_err = dial_enroll_prepare_direct(
            normal_server.addr(),
            &wrong_pin_invite,
            &client_signer,
            PairingProtocol::CURRENT,
        )
        .await
        .expect_err("wrong pin must fail prepare");
        assert_eq!(
            prepare_err.code,
            SessionErrorCode::PairingAuthenticationFailed
        );
        assert!(prepare_err.message.contains("pin"));
        normal_server.shutdown();

        // 2. Unsupported identity preserved as PeerAuthFailure::Unsupported and PairingPeerBehind
        let future_leaf = leaf_testing::custom_unsigned_leaf(
            0x02,
            0x01,
            server_signer.identity().spki_der(),
            None,
        );
        let future_cfg = pq_server_config_with_resolver(
            Arc::new(SingleCertAndKey::from(certified_custom_leaf(
                future_leaf,
                &server_signer,
            ))),
            Arc::new(AllowAll),
            vec![MULTIPLEXED.to_vec()],
        )
        .unwrap();
        let (future_addr, future_task) =
            spawn_custom_tls_server(future_cfg.config, Vec::new()).await;
        let err = dial_direct_pq_tls(
            future_addr,
            server_signer.fingerprint(),
            &client_signer,
            Some(&token),
        )
        .await
        .err()
        .expect("unsupported format must fail");
        assert_eq!(
            err.auth_failure(),
            Some(&PeerAuthFailure::Unsupported(
                DecodeError::UnsupportedFormat(0x02)
            ))
        );
        let future_invite = InviteV2 {
            serving_pin: server_signer.fingerprint(),
            token: token.clone(),
            hostname: "workstation".to_owned(),
            ways: vec![Way::Direct(future_addr)],
        };
        let prepare_err = dial_enroll_prepare_direct(
            future_addr,
            &future_invite,
            &client_signer,
            PairingProtocol::CURRENT,
        )
        .await
        .expect_err("unsupported format must fail prepare");
        assert_eq!(prepare_err.code, SessionErrorCode::PairingPeerBehind);
        assert_eq!(
            prepare_err.message,
            "Update Shaman on this machine to recognise this identity."
        );
        future_task.abort();

        // 3. Damaged leaf (non-empty signatureValue) preserved as PeerAuthFailure::Damaged
        let valid_ext = leaf_testing::raw_extension_tlv(
            &shaman_pairing::pq::SHAMAN_IDENTITY_EXT_OID_BYTES,
            Some(&[0x01, 0x01, 0xff]),
            &[0x04, 0x02, 0x01, 0x01],
        );
        let exts = leaf_testing::wrap_extensions_field(&[&valid_ext]);
        let damaged_leaf = leaf_testing::raw_leaf_with_parts(
            server_signer.identity().spki_der(),
            &leaf_testing::UNSIGNED_ISSUER_NAME,
            &leaf_testing::EMPTY_NAME,
            &leaf_testing::UNSIGNED_ALG_ID,
            &leaf_testing::UNSIGNED_ALG_ID,
            &[0x03, 0x02, 0x00, 0xAA],
            Some(&exts),
        );
        let damaged_cfg = pq_server_config_with_resolver(
            Arc::new(SingleCertAndKey::from(certified_custom_leaf(
                damaged_leaf,
                &server_signer,
            ))),
            Arc::new(AllowAll),
            vec![MULTIPLEXED.to_vec()],
        )
        .unwrap();
        let (damaged_addr, damaged_task) =
            spawn_custom_tls_server(damaged_cfg.config, Vec::new()).await;
        let err = dial_direct_pq_tls(
            damaged_addr,
            server_signer.fingerprint(),
            &client_signer,
            Some(&token),
        )
        .await
        .err()
        .expect("damaged leaf must fail");
        assert!(matches!(
            err.auth_failure(),
            Some(PeerAuthFailure::Damaged(LeafError::NotUnsigned(_)))
        ));
        damaged_task.abort();

        // 4. FailedProof (corrupted server CertificateVerify signature) preserved
        let base_signer = server_signer.clone();
        let bad_proof_signer = IdentitySigner::new(CallbackSigner::new(
            server_signer.identity().clone(),
            move |msg| {
                let mut sig = base_signer.sign(msg)?;
                sig[0] ^= 0x01;
                Ok(sig)
            },
        ));
        let bad_proof_cfg = pq_server_config(
            &bad_proof_signer,
            Arc::new(AllowAll),
            vec![MULTIPLEXED.to_vec()],
            false,
        )
        .unwrap();
        let (bad_proof_addr, bad_proof_task) =
            spawn_custom_tls_server(bad_proof_cfg.config, Vec::new()).await;
        let err = dial_direct_pq_tls(
            bad_proof_addr,
            server_signer.fingerprint(),
            &client_signer,
            Some(&token),
        )
        .await
        .err()
        .expect("failed proof must fail");
        assert_eq!(
            err.auth_failure(),
            Some(&PeerAuthFailure::FailedProof(
                VerifyError::SignatureVerificationFailed
            ))
        );
        bad_proof_task.abort();

        // 5. Response body exceeding PAIRING_ANSWER_BUDGET rejected before buffering
        let budget_cfg = pq_server_config(
            &server_signer,
            Arc::new(AllowAll),
            vec![MULTIPLEXED.to_vec()],
            false,
        )
        .unwrap();
        let (budget_addr, budget_task) =
            spawn_custom_tls_server(budget_cfg.config, vec![b'x'; PAIRING_ANSWER_BUDGET + 1]).await;
        let err = send_fresh_direct_request(
            PqDirectTarget {
                addr: budget_addr,
                expected_pin: server_signer.fingerprint(),
                signer: &client_signer,
                enrollment_token: None,
            },
            PairingProtocol::CURRENT,
            Method::GET,
            "/oversize",
            Bytes::new(),
        )
        .await
        .err()
        .expect("response body exceeding PAIRING_ANSWER_BUDGET must be rejected");
        assert!(matches!(err, PqDialError::Transport(_)));
        assert!(err.auth_failure().is_none());
        budget_task.abort();
    }

    #[test]
    fn preview_invite_v2_exposes_full_pin_sanitised_host_reaches_here_and_version_errors() {
        use shaman_pairing::invite_v2::{
            NEWER_INVITE_VERSION_MESSAGE, NEWER_INVITE_WAYS_MESSAGE, OLD_INVITE_MESSAGE,
        };

        let server_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [1; 32]);
        let peer_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [2; 32]);
        let server_core = PqServingCore::new(
            server_signer.clone(),
            "office-workstation",
            PairingProtocol::CURRENT,
        );
        let peer_core = PqServingCore::new(peer_signer, "laptop", PairingProtocol::CURRENT);

        // Issue an ordinary full invite independently of interactive pairing.
        let ways = vec![
            Way::Direct("192.168.1.20:7777".parse().unwrap()),
            Way::Relay("https://relay.example.com".to_owned()),
        ];
        let (_invite, encoded) = ok_or_panic(server_core.issue_invite(
            ways.clone(),
            PeerGrantPreset::Operate.grant(),
            DEFAULT_INVITE_TTL,
        ));

        // Surrounding whitespace is trimmed on user input; full 64-hex pin and
        // ways come back verbatim before any peer is enrolled.
        let preview = ok_or_panic(peer_core.preview_invite_v2(&format!("  {}\n", encoded.0)));
        assert_eq!(preview.hostname, "office-workstation");
        assert_eq!(preview.fingerprint, server_signer.fingerprint().to_hex());
        assert_eq!(preview.fingerprint.len(), 64);
        assert_eq!(preview.ways, ways);
        assert!(!preview.reaches_here);

        // Once the serving server's full pin is enrolled as a peer on `peer_core`,
        // `reaches_here` reflects it.
        let now = SessionTimestamp::now();
        peer_core.peers.write().unwrap().push(PqStoredPeer {
            fingerprint: server_signer.fingerprint(),
            canonical_identity: server_signer.identity().as_bytes().to_vec(),
            strategy: server_signer.identity().strategy(),
            algorithm: server_signer.identity().algorithm(),
            name: "office-workstation".to_owned(),
            offer: None,
            arrived_via_wsl: false,
            grant: PeerGrantPreset::Operate.grant(),
            paired_at: now,
            last_seen_at: now,
            grant_edits: 0,
        });
        let preview_again = ok_or_panic(peer_core.preview_invite_v2(&encoded.0));
        assert!(preview_again.reaches_here);

        // Old v1 invite asks to update the other machine.
        let old = peer_core
            .preview_invite_v2("shaman-v1-eyJ3IjpbXX0")
            .expect_err("v1 invite must fail");
        assert_eq!(old.code, SessionErrorCode::UnsupportedInviteVersion);
        assert_eq!(old.message, OLD_INVITE_MESSAGE);

        // Future version asks to update here.
        let newer = peer_core
            .preview_invite_v2("shaman-v3-AAAA")
            .expect_err("v3 invite must fail");
        assert_eq!(newer.code, SessionErrorCode::UnsupportedInviteVersion);
        assert_eq!(newer.message, NEWER_INVITE_VERSION_MESSAGE);

        // Unknown-only ways (types 16 and 200) also ask to update here.
        let unknown_only = "shaman-v2-GMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZUIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRALMZ2XI5LSMUWW63TMPEIAGAICAPEAO4LVNFRS25RS";
        let unknown_err = peer_core
            .preview_invite_v2(unknown_only)
            .expect_err("unknown-only-ways v2 invite must fail");
        assert_eq!(unknown_err.code, SessionErrorCode::UnsupportedInviteVersion);
        assert_eq!(unknown_err.message, NEWER_INVITE_WAYS_MESSAGE);

        // Malformed and oversize invites map to InvalidInvite.
        let malformed = peer_core
            .preview_invite_v2("shaman-v2-INVALID!")
            .expect_err("malformed invite must fail");
        assert_eq!(malformed.code, SessionErrorCode::InvalidInvite);
        let oversize = peer_core
            .preview_invite_v2(&format!("shaman-v2-{}", "A".repeat(40_000)))
            .expect_err("oversize invite must fail");
        assert_eq!(oversize.code, SessionErrorCode::InvalidInvite);
        assert!(oversize.message.contains("32 KiB"), "{}", oversize.message);
    }

    #[tokio::test]
    async fn pq_direct_server_bounds_shared_handshakes_keeps_established_http2_responsive_and_recovers()
     {
        use shaman_identity::FakeSigningClock;
        use shaman_pairing::pq::{SERVING_HANDSHAKE_TIMEOUT, dial_direct_pq_tls};

        let clock = FakeSigningClock::new();
        let server_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x51; 32]);
        let peer_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x52; 32]);
        let core = PqServingCore::new(
            server_signer.clone(),
            "admission-host",
            PairingProtocol::CURRENT,
        );
        // Keep the REAL 10-second `SERVING_HANDSHAKE_TIMEOUT` driven by
        // `FakeSigningClock` so silent handshakes expire deterministically with
        // zero wall-clock sleep.
        let admission_cfg = ServingAdmissionConfig::default()
            .with_max_handshakes(4)
            .with_clock(clock.clone())
            .with_dialled_queue_capacity(1)
            .with_carried_queue_capacity(2);
        let server = PqDirectServer::start_with_admission(core.clone(), admission_cfg, None)
            .await
            .expect("start admission-bounded PQ server");

        // Enroll peer cleanly first.
        let (invite, _encoded) = ok_or_panic(core.issue_invite(
            vec![Way::Direct(server.addr())],
            PeerGrantPreset::Operate.grant(),
            DEFAULT_INVITE_TTL,
        ));
        let _ = ok_or_panic(
            redeem_invite_v2_direct(
                server.addr(),
                &invite,
                &peer_signer,
                PairingProtocol::CURRENT,
                Some("peer-box".to_owned()),
                None,
            )
            .await,
        );
        assert_eq!(core.peers.read().unwrap().len(), 1);

        // Open one persistent established HTTP/2 connection to /health BEFORE overload.
        let (live_tls, _auth, _) = dial_direct_pq_tls(
            server.addr(),
            server_signer.fingerprint(),
            &peer_signer,
            None,
        )
        .await
        .expect("open persistent PQ mTLS connection");
        let (mut sender, h2_conn) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(live_tls))
                .await
                .expect("HTTP/2 handshake");
        let h2_driver = tokio::spawn(async move {
            let _ = h2_conn.await;
        });

        // Wait for the persistent connection's server-side TLS handshake to
        // release its admission slot before saturating the 4 shared slots.
        let idle_deadline = tokio::time::Instant::now() + Duration::from_millis(1000);
        while server.admission().metrics_snapshot().active_handshakes != 0 {
            assert!(
                tokio::time::Instant::now() < idle_deadline,
                "persistent connection should release its handshake slot: {:?}",
                server.admission().metrics_snapshot()
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }

        // Saturate all 4 shared handshake slots using silent Direct + Carried + QUIC arrivals.
        // Wait for each direct TCP arrival to be admitted before opening the next so the
        // 1-slot dialled arrival channel (`DIALLED_ARRIVALS_QUEUED = 1`) does not shed the
        // second connect before the dispatcher drains the first.
        let mut silent = Vec::new();
        for expected in 1..=2 {
            let tcp = tokio::net::TcpStream::connect(server.addr())
                .await
                .expect("silent tcp");
            silent.push(Box::new(tcp) as Box<dyn ByteStream>);
            let step_deadline = tokio::time::Instant::now() + Duration::from_millis(1000);
            while server.admission().metrics_snapshot().active_handshakes < expected {
                assert!(
                    tokio::time::Instant::now() < step_deadline,
                    "silent direct arrival {expected} admitted into shared budget"
                );
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        let carried_inbox = server.carried_inbox();
        let (carried_client, carried_server) = tokio::io::duplex(1024);
        assert!(carried_inbox.try_submit(carried_server, None, None).is_ok());
        silent.push(Box::new(carried_client));
        let quic_inbox = server.quic_inbox();
        let (quic_client, quic_server) = tokio::io::duplex(1024);
        assert!(quic_inbox.try_submit(quic_server, None, None).is_ok());
        silent.push(Box::new(quic_client));

        let deadline = tokio::time::Instant::now() + Duration::from_millis(1000);
        while server.admission().metrics_snapshot().active_handshakes < 4 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "4 silent arrivals fill shared budget: {:?}",
                server.admission().metrics_snapshot()
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        // Established connection must remain responsive while all 4 handshake slots are full!
        for _ in 0..5 {
            let mut req = axum::http::Request::builder()
                .method(axum::http::Method::GET)
                .uri(format!(
                    "https://{}/health",
                    shaman_pairing::SERVING_IDENTITY_NAME
                ))
                .body(http_body_util::Full::new(bytes::Bytes::new()))
                .unwrap();
            for (k, v) in PairingProtocol::CURRENT.stated() {
                if let Some(k) = k {
                    req.headers_mut().insert(k, v);
                }
            }
            let resp = sender
                .send_request(req)
                .await
                .expect("established HTTP/2 request succeeds during handshake saturation");
            assert_eq!(resp.status(), StatusCode::OK);
        }

        // Advance the injected clock by the real 10-second `SERVING_HANDSHAKE_TIMEOUT`
        // so silent handshakes expire deterministically with zero wall-clock sleep.
        clock.advance(SERVING_HANDSHAKE_TIMEOUT);
        drop(silent);
        let recover_deadline = tokio::time::Instant::now() + Duration::from_millis(1000);
        while server.admission().available_slots() < 4 {
            assert!(
                tokio::time::Instant::now() < recover_deadline,
                "slots must recover after silent clients expire"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(
            server.admission().metrics_snapshot().peak_active_handshakes,
            4,
            "shared 4-slot cap never exceeded"
        );
        // Peer trust is completely preserved and a brand-new health probe succeeds!
        assert_eq!(core.peers.read().unwrap().len(), 1);
        let (health_status, _health_body, _server_auth) = dial_health_direct(
            server.addr(),
            server_signer.fingerprint(),
            &peer_signer,
            PairingProtocol::CURRENT,
        )
        .await
        .expect("fresh PQ health probe succeeds after stress recovery");
        assert_eq!(health_status, StatusCode::OK);

        h2_driver.abort();
        server.shutdown();
    }

    #[tokio::test]
    async fn staged_discovery_secret_included_only_on_commit_and_updates_and_rotates_on_revoke_withdraw_clear()
     {
        use shaman_pairing::{EnrollmentResponse, PairingUpdate};

        use crate::protocol::PeerCapability;
        use crate::serving::{SERVING_DISCOVERY_SECRET_FILE, ServingDiscoveryStore};

        let dir = tempfile::tempdir().unwrap();
        let server_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x41; 32]);
        let peer_a = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x42; 32]);
        let peer_b = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x43; 32]);
        let store =
            ServingDiscoveryStore::load_or_init(dir.path(), Some(server_signer.fingerprint()), &[]);
        let core = PqServingCore::new(server_signer.clone(), "pq-srv", PairingProtocol::CURRENT)
            .with_discovery_store(store.clone());
        let server = PqDirectServer::start_with_core(core.clone()).await.unwrap();

        let active_grant = PeerGrant::new(vec![PeerCapability::SessionsRead], PostureCeiling::Ask);
        let paused_grant = PeerGrant::new(Vec::<PeerCapability>::new(), PostureCeiling::Ask);

        // Exercise `PqServingCore::enroll_staged` directly over real PQ mTLS 1.3:
        // 1. Prepare MUST omit `discovery_secret`.
        // 2. Commit MUST include `discovery_secret` for enrolled active and paused peers.
        let (inv_a, _) = ok_or_panic(core.issue_invite(
            vec![Way::Direct(server.addr())],
            active_grant,
            DEFAULT_INVITE_TTL,
        ));
        let prepare_body = Bytes::from(
            serde_json::to_vec(&EnrollmentRequestV2 {
                protocol_version: PairingProtocol::CURRENT.version,
                phase: EnrollmentPhase::Prepare,
                hostname: None,
                offer: None,
                network_sharing: None,
                network_sharing_seq: None,
                acked_serving_share: None,
                offer_network_read: None,
                offer_network_sharing: None,
                network_sharing_reviewed: false,
                retained_identity: false,
            })
            .unwrap(),
        );
        let prep_a_resp = send_fresh_direct_request(
            PqDirectTarget {
                addr: server.addr(),
                expected_pin: server_signer.fingerprint(),
                signer: &peer_a,
                enrollment_token: Some(&inv_a.token),
            },
            PairingProtocol::CURRENT,
            Method::POST,
            "/_test/staged-enroll",
            prepare_body.clone(),
        )
        .await
        .expect("staged Prepare succeeds over real direct PQ mTLS");
        assert_eq!(prep_a_resp.status, StatusCode::OK);
        let prep_a_raw = std::str::from_utf8(&prep_a_resp.body).unwrap();
        assert!(
            !prep_a_raw.contains("discovery_secret"),
            "staged Prepare JSON must omit discovery_secret"
        );
        let prep_a: EnrollmentResponse = prep_a_resp.json().unwrap();
        assert!(prep_a.discovery_secret.is_none());

        let commit_a_body = Bytes::from(
            serde_json::to_vec(&EnrollmentRequestV2 {
                protocol_version: PairingProtocol::CURRENT.version,
                phase: EnrollmentPhase::Commit,
                hostname: Some("peer-a".to_owned()),
                offer: None,
                network_sharing: None,
                network_sharing_seq: None,
                acked_serving_share: None,
                offer_network_read: None,
                offer_network_sharing: None,
                network_sharing_reviewed: false,
                retained_identity: false,
            })
            .unwrap(),
        );
        let commit_a_resp = send_fresh_direct_request(
            PqDirectTarget {
                addr: server.addr(),
                expected_pin: server_signer.fingerprint(),
                signer: &peer_a,
                enrollment_token: Some(&inv_a.token),
            },
            PairingProtocol::CURRENT,
            Method::POST,
            "/_test/staged-enroll",
            commit_a_body,
        )
        .await
        .expect("staged Commit succeeds over real direct PQ mTLS");
        assert_eq!(commit_a_resp.status, StatusCode::OK);
        let commit_a: EnrollmentResponse = commit_a_resp.json().unwrap();
        let s1 = commit_a
            .discovery_secret
            .expect("staged Commit includes serving discovery secret");
        assert_eq!(store.publication().secret(), Some(&s1));

        // Authenticated staged update returns S1 for Peer A.
        let upd_a_resp = send_fresh_direct_request(
            PqDirectTarget {
                addr: server.addr(),
                expected_pin: server_signer.fingerprint(),
                signer: &peer_a,
                enrollment_token: None,
            },
            PairingProtocol::CURRENT,
            Method::GET,
            "/_test/staged-update",
            Bytes::new(),
        )
        .await
        .expect("staged update succeeds for Peer A");
        assert_eq!(upd_a_resp.status, StatusCode::OK);
        let upd_a: PairingUpdate = upd_a_resp.json().unwrap();
        assert_eq!(upd_a.discovery_secret, Some(s1.clone()));

        // Health response over real PQ mTLS NEVER exposes the discovery secret!
        let (health_status, health_body, _) = dial_health_direct(
            server.addr(),
            server_signer.fingerprint(),
            &peer_a,
            PairingProtocol::CURRENT,
        )
        .await
        .expect("health succeeds");
        assert_eq!(health_status, StatusCode::OK);
        let health_json = serde_json::to_string(&health_body).unwrap();
        assert!(!health_json.contains("discovery_secret"));
        assert!(!health_json.contains(&s1.to_base64url()));

        // Redeem PAUSED Peer B (empty capabilities) via staged Prepare + Commit -> receives S1.
        let (inv_b, _) = ok_or_panic(core.issue_invite(
            vec![Way::Direct(server.addr())],
            paused_grant,
            DEFAULT_INVITE_TTL,
        ));
        let prep_b_resp = send_fresh_direct_request(
            PqDirectTarget {
                addr: server.addr(),
                expected_pin: server_signer.fingerprint(),
                signer: &peer_b,
                enrollment_token: Some(&inv_b.token),
            },
            PairingProtocol::CURRENT,
            Method::POST,
            "/_test/staged-enroll",
            prepare_body,
        )
        .await
        .expect("staged Prepare succeeds for paused Peer B");
        assert_eq!(prep_b_resp.status, StatusCode::OK);
        assert!(
            prep_b_resp
                .json::<EnrollmentResponse>()
                .unwrap()
                .discovery_secret
                .is_none()
        );
        let commit_b_resp = send_fresh_direct_request(
            PqDirectTarget {
                addr: server.addr(),
                expected_pin: server_signer.fingerprint(),
                signer: &peer_b,
                enrollment_token: Some(&inv_b.token),
            },
            PairingProtocol::CURRENT,
            Method::POST,
            "/_test/staged-enroll",
            Bytes::from(
                serde_json::to_vec(&EnrollmentRequestV2 {
                    protocol_version: PairingProtocol::CURRENT.version,
                    phase: EnrollmentPhase::Commit,
                    hostname: Some("peer-b".to_owned()),
                    offer: None,
                    network_sharing: None,
                    network_sharing_seq: None,
                    acked_serving_share: None,
                    offer_network_read: None,
                    offer_network_sharing: None,
                    network_sharing_reviewed: false,
                    retained_identity: false,
                })
                .unwrap(),
            ),
        )
        .await
        .expect("staged Commit succeeds for paused Peer B");
        assert_eq!(commit_b_resp.status, StatusCode::OK);
        assert_eq!(
            commit_b_resp
                .json::<EnrollmentResponse>()
                .unwrap()
                .discovery_secret,
            Some(s1.clone())
        );

        // Concurrent/interleaved `revoke_peer(A)` vs `staged_pairing_update_for_pin(A)`:
        // pause `revoke_peer` midway through Step A invalidation while holding `peers` write
        // lock so a concurrent update reader for Peer A must wait and observe Peer A removed.
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let entered_tx = Arc::new(StdMutex::new(Some(entered_tx)));
        let release_rx = Arc::new(StdMutex::new(release_rx));
        store.set_hooks(
            Arc::new(move |path, bytes| {
                let raw = std::str::from_utf8(bytes).unwrap_or("");
                if raw.contains("\"invalidated\"")
                    && let Some(tx) = entered_tx.lock().unwrap().take()
                {
                    let _ = tx.send(());
                    let _ = release_rx.lock().unwrap().recv();
                }
                shaman_private_files::replace_private_file(path, bytes)
            }),
            None,
        );
        let core_revoke = core.clone();
        let peer_a_fp = peer_a.fingerprint();
        let revoke_thread = std::thread::spawn(move || core_revoke.revoke_peer(&peer_a_fp));
        entered_rx.recv().unwrap();
        let core_reader = core.clone();
        let reader_thread =
            std::thread::spawn(move || core_reader.staged_pairing_update_for_pin(&peer_a_fp));
        release_tx.send(()).unwrap();
        assert!(revoke_thread.join().unwrap());
        assert!(
            reader_thread.join().unwrap().is_none(),
            "concurrent update for revoked peer must return None and never leak replacement secret"
        );

        // Verify replacement secret S2 is active, persisted ONLY for paused Peer B (never A!),
        // and delivered to paused Peer B over `/_test/staged-update` while Peer A gets 401.
        let s2 = store.publication().secret().unwrap().clone();
        assert_ne!(s2, s1);
        let persisted =
            std::fs::read_to_string(dir.path().join(SERVING_DISCOVERY_SECRET_FILE)).unwrap();
        assert!(!persisted.contains(&peer_a.fingerprint().to_hex()));
        assert!(persisted.contains(&peer_b.fingerprint().to_hex()));

        let revoked_upd_a = send_fresh_direct_request(
            PqDirectTarget {
                addr: server.addr(),
                expected_pin: server_signer.fingerprint(),
                signer: &peer_a,
                enrollment_token: None,
            },
            PairingProtocol::CURRENT,
            Method::GET,
            "/_test/staged-update",
            Bytes::new(),
        )
        .await
        .expect("revoked peer still reaches HTTP 401 tombstone");
        assert_eq!(revoked_upd_a.status, StatusCode::UNAUTHORIZED);

        let upd_b_resp = send_fresh_direct_request(
            PqDirectTarget {
                addr: server.addr(),
                expected_pin: server_signer.fingerprint(),
                signer: &peer_b,
                enrollment_token: None,
            },
            PairingProtocol::CURRENT,
            Method::GET,
            "/_test/staged-update",
            Bytes::new(),
        )
        .await
        .expect("paused Peer B receives rotated secret S2");
        assert_eq!(upd_b_resp.status, StatusCode::OK);
        assert_eq!(
            upd_b_resp.json::<PairingUpdate>().unwrap().discovery_secret,
            Some(s2.clone())
        );

        // Accepted withdrawal by Peer B over real PQ mTLS -> rotates to distinct S3; B gets None.
        let (withdraw_status, _) = dial_withdrawal_direct(
            server.addr(),
            server_signer.fingerprint(),
            &peer_b,
            PairingProtocol::CURRENT,
        )
        .await
        .expect("Peer B withdraws over real direct PQ mTLS");
        assert_eq!(withdraw_status, StatusCode::NO_CONTENT);
        let s3 = store.publication().secret().unwrap().clone();
        assert_ne!(s3, s2);
        assert!(
            core.staged_pairing_update_for_pin(&peer_b.fingerprint())
                .is_none()
        );

        // Clear all trust (identity replacement) -> suppresses discovery.
        core.clear_all_trust();
        assert!(store.publication().is_suppressed());

        server.shutdown();
    }
}
