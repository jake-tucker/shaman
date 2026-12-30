//! The Serving side of Pairing: the opt-in Server-to-Server listener, the
//! Peers it admits, and the Invites it issues.
//!
//! Local callers use the small [`ServingController`] interface. Peer
//! records, Invites, the listener and the Serving side of the pinned-key TLS
//! transport remain private to this module. Its acceptor takes the
//! connections dialled to its listener and those a Relay carries to it alike
//! (ADR-0045), and over either kind everything a Peer asks travels together
//! as HTTP/2, so a Peer in view costs one connection by the way that carries
//! it. The redeeming side — the Remotes this Server redeemed Invites of — is
//! the [`Redeemer`] in [`crate::pairing`], which this is built beside.
//!
//! A Serving Server tells each Peer, over the Pairing, which Relays it Serves
//! through — as the Peer connects, and again as that changes while it is
//! connected — so the Peer's Remote keeps its Relay ways up with what it is
//! told.
//!
//! The ceremony that forms one Pairing may offer the opposite one, by a record
//! kept on each side's own record of the Pairing ([`pair_back`], ADR-0066),
//! which attaches to the redeemer by its hooks.

use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex, RwLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context as TaskContext, Poll},
};

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{ConnectInfo, Path as AxumPath, State},
    http::{HeaderMap, Method, Request, StatusCode, header, uri::PathAndQuery},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

use crate::route_table::Routes;
use futures_util::{
    FutureExt as _, Stream, StreamExt, future::BoxFuture, stream, task::AtomicWaker,
};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use rustls::ServerConfig;
use serde::{Deserialize, Serialize};
use shaman_identity::{
    CanonicalIdentity, Fingerprint, IdentityAlgorithm, IdentityStrategy, SignContext,
};
use shaman_pairing::{
    DirectAddressPolicy, MAX_DIRECT_ADDRESSES,
    invite_v2::InviteToken,
    pq::{
        ArrivalKind, AuthenticatedPeerConnection, ClientEligibility, HandshakeFailureKind,
        ServingAdmissionConfig, ServingHandshakeAdmission,
        interactive::{CanonicalRelayAddress, DesktopInteractiveCoordinator, INTERACTIVE_ALPN},
        pq_server_config, pq_tls_accept_with_context, pq_tls_finish_handshake_with_context,
    },
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpListener,
    sync::{Mutex, broadcast, mpsc, watch},
    task::JoinHandle,
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};

use crate::{
    pairing::{
        Behind, ByteStream, CONNECTION_WINDOW, Carried, EnrollmentPhase, EnrollmentRequest,
        FORWARDED_AUTHOR_PROOF_HEADER, FORWARDED_PEER_HEADER, ForwardedPeer, GivenRelays,
        IdentityMaterial, Keepalive, Liveness, MAX_PEER_NAME_CHARS, MULTIPLEXED,
        NetworkSharingSyncRequest, NetworkSharingSyncResponse, PAIRING_ANSWER_BUDGET,
        PAIRING_NETWORK_SHARING_PATH, PAIRING_PROTOCOL_HEADER, PAIRING_UPDATES_PATH,
        PAIRING_WITHDRAWAL_PATH, PEER_API_PREFIX, PairingFailure, PairingHealth,
        PairingNetworkSharing, PairingProtocol, ParsedInvite, Preface, Redeemer, RelayWays,
        STREAM_WINDOW, STREAMS_IN_ALL, VmId, WslListener, WslTransport, author_header, compression,
        internal_pairing_failure, machine_hostname, new_token, parse_invite, passed_on,
        platform_wsl_transport, read_records, remove_hop_by_hop_headers, shown_peer_name,
        undelivered_or_lost, ways_are_unique_and_nonempty, write_private_json,
    },
    protocol::{
        ACT_HEADER, AUTHOR_HEADER, ActId, Author, FOR_AGENT_HEADER, IdentityAlgorithmTag,
        IdentityStrategyTag, InvitePreview, InviteStanding, InviteState, IssueInviteRequest,
        IssuedInvite, ListenerState, Peer, PeerCapability, PeerGrant, PeerGrantPreset,
        PeersRemoved, PostureCeiling, SavedIdentityDetails, ServingSettings, ServingUdpPort,
        SessionError, SessionErrorCode, SessionTimestamp, StatedGrant, UpdatePeerRequest, Way,
    },
};

/// How many Peers whose Pairing ended are held for whoever lets go of what
/// is held for them, before the oldest is passed over.
const GONE_PEERS_HELD: usize = 64;

/// How many Peers whose Posture Ceiling was lowered are held for whoever
/// brings down to it what they run, before the oldest is passed over.
const LOWERED_CEILINGS_HELD: usize = 64;

#[cfg(test)]
mod client_command_routes;
pub(crate) mod direct_addresses;
pub(crate) mod discovery_secret;
mod hardware;
mod identity;
pub(crate) mod identity_custody;
pub(crate) mod identity_marker;
pub(crate) mod identity_policy;
pub(crate) mod identity_selection;
pub(crate) mod legacy_migration;
// Windows and Linux read a TPM's raw coordinates and scalars; macOS's
// Secure Enclave answers with DER already.
#[cfg(any(windows, target_os = "linux", test))]
mod p256_der;
mod pair_back;
mod pairing_updates;
mod peer_access;
mod peer_activity;
#[allow(dead_code)]
mod pq_enrolment;
pub(crate) mod pq_interactive;
pub(crate) mod pq_replacement;
mod probes;
#[cfg(test)]
mod session_resumption;
#[cfg(test)]
mod udp_tests;
pub(crate) mod wsl;

pub use direct_addresses::{
    DEFAULT_DIRECT_ADDRESS_REFRESH_INTERVAL, InterfaceAddress, InterfaceScanner,
};
pub(crate) use direct_addresses::{
    DirectAddressMonitor, DirectAddressSnapshot, DirectScanFailure, OpenTcpListener,
    OsInterfaceScanner,
};
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use discovery_secret::{
    InvalidationReason, SERVING_DISCOVERY_SECRET_FILE, ServingDiscoveryPublication,
    ServingDiscoveryStore, ServingSecretGenerator, invalidate_serving_discovery_file,
};
use pair_back::{OFFER_PATH, PairBack, StoredHeldOffer, take_offer_word};
use peer_access::{PeerAccess, PeerRouteClass, lacking, peer_route_class, takes_an_author};
use peer_activity::PeerActivity;
pub(crate) use peer_activity::PeerListing;
pub(crate) use wsl::{WslListenerState, WslPortScope, WslServingState};

use crate::shown_text::{fingerprint_prefixes, folded, short_fingerprint, shown};
#[cfg(test)]
pub(crate) use hardware::{
    FakePqBackend, HardwareCause, HardwareError, PermanentLossReason, assert_lowercase_domain_terms,
};
pub(crate) use hardware::{
    HardwareProbe, IDENTITY_SIGN_TIMEOUT, PlatformLegacyExternalKeyDeleter,
    SoftwareOnlyIdentityBackend, platform_hardware,
};
pub(crate) use identity::{
    IDENTITY_STORE_TIMEOUT, IdentityBacking, IdentityKeeping, IdentityKey, IdentityKeyUnavailable,
};
pub(crate) use identity_policy::{IdentityPolicy, SoftwareFallbackTier};
pub(crate) use identity_selection::Selection;

const PEERS_FILE: &str = "peers.json";
const REVOKED_PEERS_FILE: &str = "revoked-peers.json";
/// How many connections may be finishing their TLS handshakes with the
/// Serving side at once; past it, no more are taken until one finishes.
#[cfg(test)]
const SERVING_HANDSHAKES_AT_ONCE: usize = 64;
/// How many connections Relays carried may wait for the Serving side's
/// acceptor to take them; past it, more are dropped until it does.
const CARRIED_ARRIVALS_QUEUED: usize = 16;
/// How many connections dialled to the Serving listener may wait for the
/// acceptor to take them: as few as may be, so that past it the listener
/// takes no more and the rest wait in its backlog.
const DIALLED_ARRIVALS_QUEUED: usize = 1;
// Where the Session API takes an Attachment's upload, whose body it reads
// further than any other route's.
use crate::protocol::ATTACHMENTS_PATH;

/// Where the connections Relays carry go during one stretch of Serving: into
/// that stretch's acceptor.
struct CarriedTo {
    stretch: u64,
    arrivals: mpsc::Sender<Arrival>,
}

/// Whether the Server is Serving, and which stretch of Serving it is in:
/// each time Serving starts again after it stopped, another stretch begins,
/// so what was begun in one is told apart from what is begun in the next.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ServingStretch {
    pub(crate) serving: bool,
    pub(crate) number: u64,
}

type WakeInvalidationHook = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub(crate) struct ServingController {
    replies: Arc<EnrollmentReplies>,
    data_dir: PathBuf,
    /// The Session API Peers' requests are carried on to: none for a Server
    /// at rest, which Serves nobody.
    local_api: Option<LocalApi>,
    /// Whether this Server has begun stopping.
    stopping: Arc<watch::Sender<bool>>,
    /// How long, once this Server is stopping, a Peer's request has to arrive
    /// whole before it is given up.
    arrival_grace: tokio::time::Duration,
    active: Arc<Mutex<Option<ActiveServing>>>,
    /// The Serving Settings last adopted, where they ask for Serving and it
    /// could not start — its identity key's store not answering, say: what
    /// the next use of Serving starts it under. Changed only while `active`
    /// is held.
    unstarted: Arc<StdMutex<Option<ServingSettings>>>,
    /// How the listener stands, as the Server tells its Clients.
    listening: watch::Sender<ListenerState>,
    /// How the Serving UDP listener stands alongside TCP (ADR-0121, ADR-0124,
    /// #1189).
    udp_listening: Arc<watch::Sender<UdpListenerState>>,
    /// Explicit gate controlling whether opened UDP ports are emitted in live
    /// invites, `PairingUpdate`s, and LAN DNS-SD TXT `q=<port>` records.
    /// Defaults to `true` in Phase 2 (#1190); tests simulating TCP-only
    /// servers can disable it via `set_advertise_direct_quic(false)`.
    advertise_direct_quic: Arc<watch::Sender<bool>>,
    /// Shared serving handshake admission budget (64 slots across direct TCP,
    /// WSL, carried Relays, and direct QUIC; Spec #1168, #1189).
    handshake_admission: ServingHandshakeAdmission,
    /// Optional transport-agnostic hook attaching a direct QUIC / HTTP/3 server
    /// to the bound UDP socket opened by [`ServingController`].
    packet_endpoint: Arc<StdMutex<Option<PacketEndpoint>>>,
    direct_quic_hook: Arc<StdMutex<Option<Arc<dyn DirectQuicServerHook>>>>,
    /// Optional callback invoked alongside incoming measurement invalidation on
    /// wake or network roam (used to invalidate passive Tailscale status; `#1288`).
    wake_invalidation_hook: Arc<StdMutex<Option<WakeInvalidationHook>>>,
    /// Single injectable live source of the Serving TCP listener's direct
    /// addresses, shared by `/serve`, CLI issuance, pair-back, and staged
    /// Phase 1 consumers.
    direct_addresses: Arc<DirectAddressMonitor>,
    /// Injectable OS interface scanner used when building `direct_addresses`.
    direct_address_scanner: Arc<dyn InterfaceScanner>,
    /// Injectable periodic refresh interval for wildcard listeners.
    direct_address_refresh_interval: tokio::time::Duration,
    /// Eligibility policy for manual and previewed direct ways (matches the
    /// redeemer's policy; production always uses [`DirectAddressPolicy::STANDARD`]).
    direct_address_policy: DirectAddressPolicy,
    /// How the host-only WSL (AF_HYPERV / AF_VSOCK) listener stands.
    wsl_listening: watch::Sender<WslListenerState>,
    /// Channel-local persisted WSL serving enablement and vsock port.
    wsl_state: Arc<StdMutex<WslServingState>>,
    /// Hyper-V / vsock transport seam (injectable in cross-platform tests).
    wsl_transport: Arc<dyn WslTransport>,
    /// Full 32-byte identity pins of Peers that have connected over `ArrivedFrom::Wsl`.
    wsl_peers: Arc<StdMutex<HashSet<Fingerprint>>>,
    /// Whether the Server is Serving — accepting paired Servers at all, by
    /// whichever ways it is reached — and so whether it waits at the Relays
    /// it Serves through, and the stretch of Serving it is in.
    serving: watch::Sender<ServingStretch>,
    /// Where a connection a Relay carried to this Server goes while it is
    /// Serving: into the Serving side's acceptor, beside those dialled to its
    /// listener, for the stretch of Serving it is numbered with.
    carried: Arc<StdMutex<Option<CarriedTo>>>,
    invite_ttl: tokio::time::Duration,
    /// How long a connection to the Serving listener, or one a Relay carried,
    /// may take to finish its TLS handshake before it is dropped.
    handshake_timeout: tokio::time::Duration,
    /// How the Serving side makes sure the Peer on a Pairing's connection
    /// still answers.
    keepalive: Keepalive,
    invites: Arc<StdMutex<InviteLedger>>,
    /// Optional live experimental interactive pairing coordinator receiving
    /// `shaman-interactive/1` ALPN connections carried over Relays.
    interactive: Arc<StdMutex<Option<DesktopInteractiveCoordinator>>>,
    protocol: PairingProtocol,
    identity: IdentityKey,
    peers: PeerRecords,
    /// Private per-identity LAN discovery secret store, rotated on single/bulk
    /// removal, accepted withdrawal, and identity replacement (ADR-0120, #1173).
    discovery_secret: ServingDiscoveryStore,
    /// The redeeming side, beside which this Serves: the Remotes this Server
    /// is paired with.
    redeemer: Redeemer,
    revocations: Arc<RwLock<HashMap<String, Arc<ConnectionRevocation>>>>,
    awaiting_revocation: AwaitingRevocation,
    /// Connections bound through the transport-agnostic serving seam, revoked
    /// whenever Serving stops alongside `ActiveServing::connections`.
    external_connections: Arc<RevocableConnections>,
    /// What the Serving listener proves it named an act's author with; see
    /// [`FORWARDED_AUTHOR_PROOF_HEADER`].
    forwarded_author_proof: Arc<str>,
    /// This Server's Relays, which an Invite may offer, once they are given:
    /// the redeemer's own.
    relays: GivenRelays,
    /// The addresses of the Relays this Server's user has chosen it Serve
    /// through and it has logged in at, as its Relays last said, which it
    /// tells its Peers of.
    offered_relays: Arc<watch::Sender<Vec<String>>>,
    /// Persistent configured hostnames (`serving.hostnames` / `/serve`,
    /// ADR-0119, #506/#507/#1176/#1177) advertised independently of automatic IP
    /// scans in `PairingUpdate` and pair-back offers.
    configured_hostnames: Arc<watch::Sender<Vec<shaman_pairing::HostnameSpec>>>,
    /// Independent transport feature support set advertised on `PairingUpdate`
    /// and `/health` (always empty in Phase 1 production, separate from grants;
    /// Spec #1168).
    transport_support: Arc<watch::Sender<shaman_pairing::TransportSupport>>,
    /// Live `serving.discovery` flag controlling LAN advertisement (ADR-0120).
    discovery_enabled: Arc<watch::Sender<bool>>,
    /// Running desktop LAN advertiser + independent browser coordinator.
    lan_discovery: Arc<Mutex<Option<crate::lan_discovery::LiveLanDiscovery>>>,
    /// The offer to pair back: what is under way of the offers this Server
    /// holds and has made, beside the records of them on its Peers and
    /// Remotes, attached to the redeemer by its hooks.
    pair_back: Arc<PairBack>,
    /// Policy applied to automatically offered direct listener addresses
    /// (`STANDARD` in production; `ALLOWING_LOOPBACK` only in test harnesses
    /// that opt into offering loopback binds).
    offered_direct_address_policy: DirectAddressPolicy,
    /// The Server's Channel (e.g. `"release"`, `"dev"`), reported to Peers on
    /// health probes.
    channel: Option<String>,
    /// The user-set description of this machine (`server.description`),
    /// reported to Peers on health probes when non-empty.
    description: Arc<StdMutex<String>>,
    /// Immediate local opt-in gate for experimental interactive pairing
    /// (`interactive_pairing`, ADR-0118). Turning it off notifies and aborts
    /// any pending interactive verification exchanges without disturbing
    /// ordinary Invites or Pairings; turning it on opens nothing by itself.
    interactive_pairing: watch::Sender<bool>,
    /// Tells the fingerprint of each Peer whose Pairing ended here — revoked
    /// by this Server's user, or withdrawn by the Peer — or that may have
    /// Agents act here no longer, so what this Server holds for it is let go
    /// (ADR-0095).
    gone_peers: broadcast::Sender<String>,
    /// Tells the fingerprint of each Peer whose Posture Ceiling was lowered,
    /// so what its Agents run here is brought down to it (ADR-0107).
    lowered_ceilings: broadcast::Sender<String>,
}

/// The Peers' records, kept in `peers.json`: the one way they are written
/// once the Server runs is [`PeerRecords::change`].
#[derive(Clone)]
struct PeerRecords {
    file: PathBuf,
    records: Arc<RwLock<Vec<StoredPeer>>>,
    /// Held by the one change under way, from what it reads to what it leaves.
    changing: Arc<StdMutex<()>>,
    /// The Peers, by id, that last asked as older than this Server still
    /// speaks with and were refused for it: known only while the Server
    /// runs, and told again by the Peer's next request after it starts.
    behind: Arc<StdMutex<HashSet<String>>>,
    activity: PeerActivity,
    /// Moves on with every change stored to the records, and as a Peer is
    /// found behind or no longer so, or comes or goes.
    changes: Arc<watch::Sender<u64>>,
    ceilings: HeldCeilings,
}

/// Each enrolled Peer's Posture Ceiling, by its fingerprint, as the records
/// last stored hold it. Apart from them since those are locked while they are
/// written to disk, and the Session store, which reads this under a lock of
/// its own, may wait on no disk.
#[derive(Clone, Default)]
pub(crate) struct HeldCeilings(Arc<RwLock<HashMap<String, PeerGrant>>>);

impl HeldCeilings {
    fn take_up(&self, peers: &[StoredPeer]) {
        *self
            .0
            .write()
            .expect("Posture Ceilings lock is not poisoned") = peers
            .iter()
            .map(|peer| (peer.id.clone(), peer.grant()))
            .collect();
    }

    fn held(&self, peer: &str) -> Option<PeerGrant> {
        self.0
            .read()
            .expect("Posture Ceilings lock is not poisoned")
            .get(peer)
            .cloned()
    }
}

impl crate::sessions::PeerCeilings for HeldCeilings {
    fn posture_ceiling(&self, peer: &str) -> Option<PostureCeiling> {
        self.held(peer).map(|grant| grant.posture_ceiling())
    }

    fn allows(&self, peer: &str, capability: PeerCapability) -> bool {
        self.held(peer)
            .is_some_and(|grant| grant.allows(capability))
    }
}

impl PeerRecords {
    /// The Peer enrolled with `pin`, by its key fingerprint, the name
    /// it is known by and what it may do, where one is: compared in constant time.
    fn enrolled(&self, pin: Fingerprint) -> Option<ForwardedPeer> {
        self.find(pin, |peer| ForwardedPeer {
            fingerprint: peer.id.clone(),
            name: peer.name(),
            grant: peer.grant(),
        })
    }

    fn find<T>(&self, pin: Fingerprint, read: impl FnOnce(&StoredPeer) -> T) -> Option<T> {
        self.read().iter().find(|peer| peer.pin == pin).map(read)
    }

    /// What resolves once the Peer enrolled with `pin` no longer holds
    /// each of `capabilities`, or is enrolled no longer.
    fn disallowed(
        &self,
        pin: Fingerprint,
        capabilities: Vec<PeerCapability>,
    ) -> impl Future<Output = ()> + Send + 'static {
        let peers = self.clone();
        // Listening from before it is first judged, so no change is missed.
        let mut changes = self.changes.subscribe();
        async move {
            while peers.find(pin, |peer| {
                let grant = peer.grant();
                capabilities
                    .iter()
                    .all(|capability| grant.allows(*capability))
            }) == Some(true)
            {
                if changes.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        }
    }

    /// What resolves once the Peer enrolled with `pin` comes to hold
    /// `capability` where it did not now, or no longer holds it where it did,
    /// or is enrolled no longer: so a stream told by it is ended either way,
    /// and read again as the Peer now stands.
    fn turned(
        &self,
        pin: Fingerprint,
        capability: PeerCapability,
    ) -> impl Future<Output = ()> + Send + 'static {
        let peers = self.clone();
        let mut changes = self.changes.subscribe();
        let held = move |peers: &Self| peers.find(pin, |peer| peer.grant().allows(capability));
        let opened = held(&peers);
        async move {
            while opened.is_some() && held(&peers) == opened {
                if changes.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Vec<StoredPeer>> {
        self.records
            .read()
            .expect("Peer record lock is not poisoned")
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Vec<StoredPeer>> {
        self.records
            .write()
            .expect("Peer record lock is not poisoned")
    }

    /// Notes whether the Peer `id` last asked as older than this Server
    /// still speaks with.
    fn note_behind(&self, id: &str, behind: bool) {
        let moved = {
            let mut noted = self
                .behind
                .lock()
                .expect("behind Peer lock is not poisoned");
            if behind {
                noted.insert(id.to_owned())
            } else {
                noted.remove(id)
            }
        };
        if moved {
            self.tell();
        }
    }

    /// Tells whoever follows the Peers that they moved.
    fn tell(&self) {
        self.changes
            .send_modify(|changes| *changes = changes.wrapping_add(1));
    }

    /// `peer` as this Server's own Clients are told of it now.
    fn listed(&self, peer: &StoredPeer) -> Peer {
        let active_paths = self.active_paths(&peer.id);
        Peer {
            last_seen_at: self.last_seen(peer),
            active_paths,
            ..peer.listed(self.is_behind(&peer.id), self.is_connected(&peer.id))
        }
    }

    /// Whether the Peer `id` last asked as older than this Server still
    /// speaks with.
    fn is_behind(&self, id: &str) -> bool {
        self.behind
            .lock()
            .expect("behind Peer lock is not poisoned")
            .contains(id)
    }

    /// Changes the records as `change` says: left as they were where it
    /// refuses or they cannot be stored, and otherwise stored where it changed
    /// anything, answering whether it did along with what `change` answered.
    /// When each Peer was last seen is stored with them: where that alone
    /// moved, nothing is said to have changed and nobody is told.
    ///
    /// Every request a Peer makes reads them, so they are held from no reader
    /// while they are stored: until they are, they stand as they did.
    fn change<T>(
        &self,
        change: impl FnOnce(&mut Vec<StoredPeer>) -> std::result::Result<T, PairingFailure>,
    ) -> std::result::Result<(T, bool), PairingFailure> {
        self.change_coordinated(None, || Ok(()), || {}, change)
    }

    /// Like [`Self::change`], but when the mutation removes at least one
    /// enrolled Peer, stops LAN discovery publication and durably invalidates
    /// the old serving discovery secret BEFORE persisting `peers.json`, then
    /// mints and persists a replacement secret for remaining Peers afterward
    /// (ADR-0120, #1173). Discovery persistence failure suppresses discovery
    /// and never prevents Peer removal.
    fn change_with_discovery_rotation<T>(
        &self,
        discovery: &ServingDiscoveryStore,
        serving_pin: Option<Fingerprint>,
        reason: InvalidationReason,
        change: impl FnOnce(&mut Vec<StoredPeer>) -> std::result::Result<T, PairingFailure>,
    ) -> std::result::Result<(T, bool), PairingFailure> {
        self.change_coordinated(
            Some((discovery, serving_pin, reason)),
            || Ok(()),
            || {},
            change,
        )
    }

    /// Single synchronized mutation path holding `self.changing` across an
    /// optional fallible `before_store` hook (e.g. identity-replacement
    /// discovery invalidation), optional discovery invalidation/rotation on
    /// membership removal, `peers.json` persistence, in-memory
    /// `records`/`ceilings`/`behind` updates, and an optional `after_commit`
    /// hook (e.g. authorizing a newly committed Peer's discovery secret before
    /// releasing the membership lock).
    fn change_coordinated<T>(
        &self,
        rotation: Option<(
            &ServingDiscoveryStore,
            Option<Fingerprint>,
            InvalidationReason,
        )>,
        before_store: impl FnOnce() -> std::result::Result<(), PairingFailure>,
        after_commit: impl FnOnce(),
        change: impl FnOnce(&mut Vec<StoredPeer>) -> std::result::Result<T, PairingFailure>,
    ) -> std::result::Result<(T, bool), PairingFailure> {
        let _changing = self
            .changing
            .lock()
            .expect("Peer change lock is not poisoned");
        before_store()?;
        let before = self.read().clone();
        let mut changed = before.clone();
        let answer = change(&mut changed)?;
        let moved = changed != before;
        let removed_any = before
            .iter()
            .any(|peer| !changed.iter().any(|kept| kept.pin == peer.pin));
        self.take_last_seen(&mut changed);
        if changed == before {
            return Ok((answer, false));
        }

        let guard = rotation
            .filter(|_| removed_any)
            .map(|(discovery, serving_pin, reason)| {
                (
                    discovery,
                    serving_pin,
                    discovery.begin_membership_removal(serving_pin, reason),
                )
            });

        if let Err(error) = write_private_json(&self.file, &changed) {
            self.last_seen_not_stored();
            if let Some((discovery, serving_pin, guard)) = guard {
                let before_pins: Vec<Fingerprint> = before.iter().map(|peer| peer.pin).collect();
                discovery.finish_membership_removal(guard, serving_pin, &before_pins, false);
            }
            return Err(internal_pairing_failure(error));
        }
        let remaining_pins: Vec<Fingerprint> = changed.iter().map(|peer| peer.pin).collect();
        let mut held = self.write();
        *held = changed;
        if moved {
            // Ahead of anyone being told, so whoever acts on the telling finds
            // each Peer judged by what it holds now.
            self.ceilings.take_up(&held);
            // A Peer removed, withdrawn or enrolled anew is behind no longer:
            // what it is told next of is what it next asks as.
            self.behind
                .lock()
                .expect("behind Peer lock is not poisoned")
                .retain(|id| {
                    before.iter().any(|peer| &peer.id == id)
                        && held.iter().any(|peer| &peer.id == id)
                });
            self.tell();
        }
        drop(held);

        if let Some((discovery, serving_pin, guard)) = guard {
            discovery.finish_membership_removal(guard, serving_pin, &remaining_pins, true);
        }
        after_commit();

        Ok((answer, moved))
    }
}

#[derive(Clone)]
struct LocalApi {
    base_url: String,
    token: String,
    http: reqwest::Client,
}

/// Serving while it is on: its acceptor, taking the connections every way it
/// is reached hands it, and the listener among those ways.
struct ActiveServing {
    h3: Option<shaman_quic::H3PairingServerHandle>,
    /// The Serving Settings last adopted.
    settings: ServingSettings,
    /// The listener, while the listener Setting has it on and it could be
    /// opened where the Settings ask.
    listener: Option<ServingListener>,
    /// The host-only WSL (AF_HYPERV / AF_VSOCK) listener, while channel-local
    /// WSL serving is enabled and bound.
    wsl_listener: Option<WslServingListener>,
    /// Where the listener hands each connection dialled to it: into the
    /// acceptor, whichever listener is open.
    dialled: mpsc::Sender<Dialled>,
    task: JoinHandle<()>,
    connections: Arc<RevocableConnections>,
}

/// The host-only WSL Serving listener (AF_HYPERV on Windows, AF_VSOCK inside
/// WSL2): feeds incoming byte streams into the same `ActiveServing` acceptor
/// as the TCP listener and Relays, and closes all connections it took when
/// stopped or re-bound to a new `VmId`.
struct WslServingListener {
    port: u32,
    vm_id: Option<VmId>,
    task: JoinHandle<()>,
    waiting: Arc<StdMutex<Vec<Dialled>>>,
    connections: Arc<ConnectionRevocation>,
}

impl WslServingListener {
    fn open(
        listener: Box<dyn WslListener>,
        dialled: mpsc::Sender<Dialled>,
        wsl_listening: watch::Sender<WslListenerState>,
    ) -> Self {
        let port = listener.port();
        let vm_id = listener.vm_id();
        let connections = Arc::new(ConnectionRevocation::default());
        let waiting = Arc::default();
        let listened = listen_wsl(listener, dialled, Arc::clone(&waiting), connections.clone());
        let task = tokio::spawn(async move {
            let _ = std::panic::AssertUnwindSafe(listened).catch_unwind().await;
            tracing::error!(port, "WSL Serving listener stopped on its own");
            wsl_listening.send_if_modified(|state| {
                let listened_here = *state == WslListenerState::Open { port, vm_id };
                if listened_here {
                    *state = WslListenerState::Failed {
                        port,
                        reason: "it stopped on its own".to_owned(),
                    };
                }
                listened_here
            });
        });
        Self {
            port,
            vm_id,
            task,
            waiting,
            connections,
        }
    }

    fn listens_as(&self, port: u32, vm_id: Option<VmId>) -> bool {
        self.port == port && self.vm_id == vm_id && !self.task.is_finished()
    }
}

/// The Serving listener: the task taking each connection dialled to it into
/// the acceptor, and the revocation closing every one it took as it stops.
/// Opening and closing it leaves the acceptor, the Relays the Server waits
/// at and what they carry as they are.
struct ServingListener {
    /// Where the Settings asked it to listen.
    requested: SocketAddr,
    /// Actual bound TCP listener metadata (address and dual-stack coverage).
    open_tcp: OpenTcpListener,
    /// Where it listens: where it was asked to, its port chosen by the
    /// operating system where the Settings ask for none in particular.
    address: SocketAddr,
    /// The `serving.udpPort` setting last applied to this listener.
    requested_udp: ServingUdpPort,
    /// Active direct UDP socket or attached QUIC server guard, released before
    /// any rebind or shutdown.
    udp_handle: Option<UdpListenerHandle>,
    task: JoinHandle<()>,
    /// The connections it has handed the acceptor that the acceptor has yet
    /// to take, closed as it stops however long the acceptor would take to
    /// come to them.
    waiting: Arc<StdMutex<Vec<Dialled>>>,
    /// Revoked as the listener stops, and every connection dialled to it
    /// with it.
    connections: Arc<ConnectionRevocation>,
}

/// Active direct UDP listener ownership held by [`ServingListener`].
struct UdpListenerHandle {
    open: OpenUdpListener,
    /// Revoked immediately when the direct UDP listener stops or rebinds,
    /// cutting direct QUIC connections without affecting independent Relays.
    connections: Arc<ConnectionRevocation>,
    owner: UdpSocketOwner,
}

enum UdpSocketOwner {
    /// Shipping default: holds the bound OS UDP socket directly until close or
    /// rebind.
    Socket(Option<std::net::UdpSocket>),
    /// Release-candidate / test hook: handed the bound OS UDP socket and shut
    /// down cleanly before releasing or rebinding the port.
    Hook(Box<dyn DirectQuicListenerGuard>),
}

/// Actual bound direct UDP listener state and covered interface families
/// (ADR-0121, ADR-0124, #1189).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OpenUdpListener {
    /// Actual bound local UDP socket address.
    pub address: SocketAddr,
    /// For an IPv6 wildcard bind (`[::]:port`), whether the UDP socket accepts
    /// IPv4 datagrams too (`!IPV6_V6ONLY`).
    pub dual_stack: bool,
    /// Whether this UDP port came from an explicit fixed `serving.udpPort`.
    pub explicit: bool,
    /// Whether automatic UDP port selection fell back to an OS-assigned port
    /// because the bound TCP port was unavailable on UDP.
    pub os_assigned_fallback: bool,
}

impl OpenUdpListener {
    /// Nonzero bound local UDP port.
    pub fn port(self) -> Option<std::num::NonZeroU16> {
        std::num::NonZeroU16::new(self.address.port())
    }

    /// Whether this bound UDP socket covers traffic arriving on `ip`
    /// (normalizing IPv4-mapped IPv6 addresses first).
    pub fn covers_address(self, ip: std::net::IpAddr) -> bool {
        let canonical = ip.to_canonical();
        match self.address.ip().to_canonical() {
            std::net::IpAddr::V4(bind) if bind.is_unspecified() => canonical.is_ipv4(),
            std::net::IpAddr::V6(bind) if bind.is_unspecified() => {
                canonical.is_ipv6() || self.dual_stack
            }
            specific => specific == canonical,
        }
    }
}

/// Live status of the Serving direct UDP listener bound alongside TCP.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum UdpListenerState {
    /// Direct listener is off or Serving is disabled.
    #[default]
    Off,
    /// Direct UDP listener opened on the reported address and families.
    Open(OpenUdpListener),
    /// Direct UDP bind failed while TCP stayed open; no QUIC port is offered.
    Failed {
        /// Fixed port requested via `serving.udpPort`, or `None` for automatic.
        requested_port: Option<std::num::NonZeroU16>,
        /// Plain explanation of the bind failure.
        reason: String,
    },
}

impl UdpListenerState {
    /// Returns the open UDP listener metadata when bound.
    pub const fn open(&self) -> Option<OpenUdpListener> {
        match self {
            Self::Open(open) => Some(*open),
            Self::Off | Self::Failed { .. } => None,
        }
    }

    /// Returns the nonzero bound UDP port when open.
    pub fn open_port(&self) -> Option<std::num::NonZeroU16> {
        self.open().and_then(OpenUdpListener::port)
    }
}

/// Advisory warning about port forwarding and explicit external ports
/// (ADR-0124, #1189). Shaman never changes router settings automatically.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ForwardingWarning {
    /// An explicit external TCP port has no explicit external UDP port; TCP
    /// forwarding never implies UDP forwarding.
    ExternalTcpWithoutUdp { endpoint: String },
    /// Automatic UDP port selection is active alongside explicit forwarding or
    /// fell back to an OS-assigned UDP port; pin `serving.udpPort` for stable
    /// manual router forwarding.
    UnfixedLocalUdpPort {
        tcp_port: u16,
        udp_port: u16,
        os_assigned_fallback: bool,
    },
    /// Fixed `serving.udpPort` failed to bind; TCP stays open and no alternate
    /// UDP port is bound or advertised.
    ExplicitUdpBindFailed {
        requested_port: std::num::NonZeroU16,
        reason: String,
    },
}

impl std::fmt::Display for ForwardingWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExternalTcpWithoutUdp { endpoint } => write!(
                f,
                "{endpoint} specifies an explicit external TCP port without an external UDP port; \
                 clients will use TCP unless UDP forwarding is configured and supplied explicitly"
            ),
            Self::UnfixedLocalUdpPort {
                tcp_port,
                udp_port,
                os_assigned_fallback: true,
            } => write!(
                f,
                "UDP fell back to OS-assigned port {udp_port} (TCP is {tcp_port}); set \
                 serving.udpPort if you forward a fixed UDP port on your router"
            ),
            Self::UnfixedLocalUdpPort {
                tcp_port,
                udp_port,
                os_assigned_fallback: false,
            } => write!(
                f,
                "UDP is using automatic port {udp_port} (matching TCP {tcp_port}); set \
                 serving.udpPort if router forwarding requires a fixed local UDP port"
            ),
            Self::ExplicitUdpBindFailed {
                requested_port,
                reason,
            } => write!(
                f,
                "fixed serving.udpPort {requested_port} could not bind ({reason}); TCP remains \
                 open with no QUIC port advertised"
            ),
        }
    }
}

/// Lifecycle guard returned by [`DirectQuicServerHook::attach_udp`] and shut
/// down cleanly before the Serving listener releases or rebinds its UDP port.
pub trait DirectQuicListenerGuard: Send + Sync {
    fn shutdown(self: Box<Self>) -> BoxFuture<'static, ()>;
}

/// Production direct QUIC / HTTP/3 server hook adopting the OS UDP socket
/// bound by [`ServingController`] into [`shaman_quic::H3PairingServer`] over
/// Shaman's shared Axum pairing application, 64-slot admission budget, and
/// live connection revocation lifecycle (Spec #1168 Phase 2, ADR-0121, #1190).
struct DirectH3ServerHook;

pub struct DirectH3Binder {
    seam: ServingTransportSeam,
    listener_cut: Arc<StdMutex<ServingConnectionCut>>,
}

#[derive(Clone)]
struct PacketEndpoint {
    routes: shaman_quic::packet::PacketRoutes,
    listener_cut: Arc<StdMutex<ServingConnectionCut>>,
}

impl shaman_quic::H3PairingBinder for DirectH3Binder {
    type Service =
        shaman_quic::MapRequestBody<Router, fn(shaman_quic::H3RequestBody) -> axum::body::Body>;
    type ResBody = axum::body::Body;

    fn bind_peer(
        &self,
        facts: shaman_quic::CompletedQuicPeerFacts,
    ) -> shaman_quic::H3BoundPeerService<Self::Service> {
        self.bind_peer_inner(facts, None, None)
    }

    fn bind_peer_with_addrs(
        &self,
        facts: shaman_quic::CompletedQuicPeerFacts,
        remote_addr: std::net::SocketAddr,
        local_ip: Option<std::net::IpAddr>,
    ) -> shaman_quic::H3BoundPeerService<Self::Service> {
        let addr = (!remote_addr.ip().is_unspecified()).then_some(remote_addr);
        let local = local_ip.filter(|ip| !ip.is_unspecified());
        self.bind_peer_inner(facts, addr, local)
    }

    fn bind_multipath_peer(
        &self,
        facts: shaman_quic::CompletedQuicPeerFacts,
        owner: shaman_quic::RouteOwner,
        paths: shaman_quic::ServerMultipathHandle,
    ) -> shaman_quic::H3BoundPeerService<Self::Service> {
        self.bind_multipath_peer_inner(facts, owner, paths, None, None)
    }

    fn bind_multipath_peer_with_addrs(
        &self,
        facts: shaman_quic::CompletedQuicPeerFacts,
        owner: shaman_quic::RouteOwner,
        paths: shaman_quic::ServerMultipathHandle,
        remote_addr: std::net::SocketAddr,
        local_ip: Option<std::net::IpAddr>,
    ) -> shaman_quic::H3BoundPeerService<Self::Service> {
        let addr = (!remote_addr.ip().is_unspecified()
            && (!owner.is_relay() || !remote_addr.ip().is_loopback()))
        .then_some(remote_addr);
        let local =
            local_ip.filter(|ip| !ip.is_unspecified() && (!owner.is_relay() || !ip.is_loopback()));
        self.bind_multipath_peer_inner(facts, owner, paths, addr, local)
    }
}

type DirectH3BoundService = shaman_quic::H3BoundPeerService<
    shaman_quic::MapRequestBody<Router, fn(shaman_quic::H3RequestBody) -> axum::body::Body>,
>;

impl DirectH3Binder {
    fn bind_peer_inner(
        &self,
        facts: shaman_quic::CompletedQuicPeerFacts,
        remote_addr: Option<std::net::SocketAddr>,
        local_ip: Option<std::net::IpAddr>,
    ) -> DirectH3BoundService {
        let verified = VerifiedPeerFacts::new(
            facts.peer_identity().clone(),
            facts.enrollment_token().cloned(),
            facts.arrived_via_wsl(),
        )
        .with_correlation_id(facts.correlation_id().map(str::to_owned));
        let (router, cut, activity) = self
            .seam
            .bind_direct_connection_on_sockets(
                verified,
                self.listener_cut.lock().unwrap().clone(),
                crate::protocol::ServingPathKind::DirectQuic,
                remote_addr,
                local_ip,
            )
            .into_parts();
        let handle = activity._activity.handle();
        shaman_quic::H3BoundPeerService::new(
            shaman_quic::MapRequestBody::new(router, axum::body::Body::new),
            Box::pin(async move {
                cut.revoked().await;
                handle.mark_draining();
            }),
            Box::new(activity),
        )
    }

    fn bind_multipath_peer_inner(
        &self,
        facts: shaman_quic::CompletedQuicPeerFacts,
        owner: shaman_quic::RouteOwner,
        paths: shaman_quic::ServerMultipathHandle,
        initial_remote_addr: Option<std::net::SocketAddr>,
        initial_local_ip: Option<std::net::IpAddr>,
    ) -> DirectH3BoundService {
        let verified = VerifiedPeerFacts::new(
            facts.peer_identity().clone(),
            facts.enrollment_token().cloned(),
            false,
        )
        .with_correlation_id(facts.correlation_id().map(str::to_owned));
        let client = facts.peer_identity().fingerprint().short_hex();
        let path_kind = |owner: shaman_quic::RouteOwner| {
            if owner.is_relay() {
                crate::protocol::ServingPathKind::RelayQuic
            } else {
                crate::protocol::ServingPathKind::DirectQuic
            }
        };
        let (router, cut, activity) = self
            .seam
            .bind_connection_with_cut_and_sockets(
                verified,
                None,
                path_kind(owner),
                initial_remote_addr,
                initial_local_ip,
            )
            .into_parts();
        {
            let perf_paths = paths.clone();
            let reset_paths = paths.clone();
            activity._activity.attach_perf_reader(
                Arc::new(move |route_id| perf_paths.path_performance(route_id)),
                Arc::new(move |route_id| match route_id {
                    Some(rid) => reset_paths.reset_path_measurements(Some(rid)),
                    None => reset_paths.reset_all_path_measurements(),
                }),
            );
        }
        let direct = self.listener_cut.lock().unwrap().clone();
        let router = router.layer(axum::Extension(paths.clone()));
        let mut observed_paths = paths.observed_paths();
        let guard = Arc::new(StdMutex::new(activity));
        let observing = guard.clone();
        let draining_guard = guard.clone();
        shaman_quic::H3BoundPeerService::new(
            shaman_quic::MapRequestBody::new(router, axum::body::Body::new),
            Box::pin(async move {
                let direct_cut = async {
                    direct.revoked().await;
                    if paths
                        .apply_policy_cut(shaman_quic::PolicyCut::DisableDirect)
                        .await
                        .is_ok_and(|cut| cut.fresh_recovery.is_none())
                    {
                        std::future::pending::<()>().await;
                    }
                };
                let follow_path = async {
                    loop {
                        let snap = observed_paths.borrow_and_update().clone();
                        let Some((route_id, owner)) = snap.primary else {
                            if observed_paths.changed().await.is_err() {
                                return;
                            }
                            continue;
                        };
                        let mut udp = paths.relay_udp(owner);
                        loop {
                            let local = udp.as_mut().map(|rx| *rx.borrow_and_update());
                            let mut backups = Vec::with_capacity(snap.validated_backups.len());
                            let mut backup_evidence = crate::protocol::BackupEvidence::Complete;
                            for &(b_route, b_owner) in &snap.validated_backups {
                                let b_kind = path_kind(b_owner);
                                if b_owner.is_relay() {
                                    // Require a live proven relay leg on this server before
                                    // reporting a relay backup as ready; if unobserved, withhold
                                    // it and mark backup evidence incomplete rather than Complete.
                                    if let Some(rx) = paths.relay_udp(b_owner) {
                                        let b_carrier = if *rx.borrow() {
                                            crate::protocol::RelayLegCarrier::Udp
                                        } else {
                                            crate::protocol::RelayLegCarrier::WebSocket
                                        };
                                        backups.push(peer_activity::IncomingBackupPath {
                                            route_instance: b_route.0,
                                            kind: b_kind,
                                            this_device_carrier: Some(b_carrier),
                                        });
                                    } else {
                                        backup_evidence =
                                            crate::protocol::BackupEvidence::Incomplete;
                                    }
                                } else {
                                    backups.push(peer_activity::IncomingBackupPath {
                                        route_instance: b_route.0,
                                        kind: b_kind,
                                        this_device_carrier: None,
                                    });
                                }
                            }
                            shaman_pairing::traversal_event!(
                                "server active client={client} primary={owner:?} route={} relay_udp={local:?}",
                                route_id.0
                            );
                            let active_remote_addr =
                                paths.path_remote_address(Some(route_id.0), owner.is_relay());
                            let active_local_ip =
                                paths.path_local_ip(Some(route_id.0), owner.is_relay());
                            observing
                                .lock()
                                .unwrap()
                                ._activity
                                .update_paths_with_sockets(
                                    snap.seq,
                                    path_kind(owner),
                                    local,
                                    Some(route_id.0),
                                    backups,
                                    backup_evidence,
                                    active_remote_addr,
                                    active_local_ip,
                                );
                            tokio::select! {
                                changed = observed_paths.changed() => if changed.is_err() {return;} else {break;},
                                changed = async {udp.as_mut().unwrap().changed().await}, if udp.is_some() => {
                                    if changed.is_err() {udp=None;}
                                }
                            }
                        }
                    }
                };
                tokio::select! {
                    biased;
                    () = cut.revoked() => {
                        draining_guard.lock().unwrap()._activity.mark_draining();
                    }
                    () = direct_cut => {
                        draining_guard.lock().unwrap()._activity.mark_draining();
                    }
                    () = follow_path => {},
                }
            }),
            Box::new(guard),
        )
    }
}

impl ServingController {
    fn start_packet_endpoint(
        &self,
        signer: &shaman_identity::IdentitySigner,
    ) -> Result<shaman_quic::H3PairingServerHandle> {
        let seam = self.transport_seam();
        let tls = shaman_quic::QuicTlsServerConfig::new(
            signer,
            seam.client_eligibility(),
            shaman_quic::QuicCipherSuitePolicy::Standard,
        )
        .map_err(|error| anyhow::anyhow!("build QUIC TLS config: {error}"))?;
        let (endpoint, routes) = shaman_quic::packet::PacketRoutes::websocket(Some(
            tls.clone().into_noq_server_config(),
        ))?;
        let (binder, disable_direct) = seam.multipath_h3_binder();
        disable_direct();
        let listener_cut = binder.listener_cut.clone();
        let handle = shaman_quic::H3PairingServer::start(
            endpoint,
            tls,
            self.handshake_admission.clone(),
            Arc::new(binder),
            shaman_quic::H3PairingServerConfig::default().with_packet_routes(routes.clone()),
        )?;
        *self.packet_endpoint.lock().unwrap() = Some(PacketEndpoint {
            routes,
            listener_cut,
        });
        Ok(handle)
    }

    pub(crate) fn packet_routes(&self) -> Option<shaman_quic::packet::PacketRoutes> {
        self.packet_endpoint
            .lock()
            .unwrap()
            .as_ref()
            .map(|endpoint| endpoint.routes.clone())
    }
}

struct DirectH3Guard(shaman_quic::packet::PacketRoutes);

impl DirectQuicListenerGuard for DirectH3Guard {
    fn shutdown(self: Box<Self>) -> BoxFuture<'static, ()> {
        Box::pin(async move { self.0.detach_listener() })
    }
}

impl DirectQuicServerHook for DirectH3ServerHook {
    fn attach_udp(
        &self,
        seam: ServingTransportSeam,
        socket: std::net::UdpSocket,
        _open: OpenUdpListener,
        listener_cut: ServingConnectionCut,
    ) -> BoxFuture<'static, std::result::Result<Box<dyn DirectQuicListenerGuard>, String>> {
        Box::pin(async move {
            let endpoint = seam
                .controller
                .packet_endpoint
                .lock()
                .unwrap()
                .clone()
                .ok_or("HTTP/3 serving unavailable")?;
            *endpoint.listener_cut.lock().unwrap() = listener_cut;
            endpoint
                .routes
                .attach_listener(socket)
                .map_err(|err| err.to_string())?;
            Ok(Box::new(DirectH3Guard(endpoint.routes)) as Box<dyn DirectQuicListenerGuard>)
        })
    }
}

/// Transport-agnostic hook allowing a direct QUIC / HTTP/3 server to adopt the
/// bound OS UDP socket opened by [`ServingController`].
pub trait DirectQuicServerHook: Send + Sync + 'static {
    fn attach_udp(
        &self,
        seam: ServingTransportSeam,
        socket: std::net::UdpSocket,
        open: OpenUdpListener,
        listener_cut: ServingConnectionCut,
    ) -> BoxFuture<'static, std::result::Result<Box<dyn DirectQuicListenerGuard>, String>>;
}

/// A connection the listener took, waiting for the acceptor to take it in
/// turn — and closed there and then as the listener stops, which the
/// acceptor, taking no connection while it has as many handshakes under way
/// as it takes, may not come to for a while.
#[derive(Clone)]
struct Dialled(Arc<StdMutex<Option<Arrival>>>);

impl Dialled {
    fn new(arrival: Arrival) -> Self {
        Self(Arc::new(StdMutex::new(Some(arrival))))
    }

    /// The connection, for the acceptor to take, where its listener has not
    /// closed it.
    fn take(&self) -> Option<Arrival> {
        self.0
            .lock()
            .expect("dialled connection lock is not poisoned")
            .take()
    }

    /// Whether the acceptor has yet to take it, and its listener to close it.
    fn waiting(&self) -> bool {
        self.0
            .lock()
            .expect("dialled connection lock is not poisoned")
            .is_some()
    }
}

impl ServingListener {
    /// Listens on `listener`, opened at `address` as `requested`, handing
    /// each connection dialled to it to the acceptor through `dialled`, and
    /// telling `listening` should it stop on its own.
    #[allow(clippy::too_many_arguments)]
    fn open(
        listener: TcpListener,
        requested: SocketAddr,
        open_tcp: OpenTcpListener,
        requested_udp: ServingUdpPort,
        udp_handle: Option<UdpListenerHandle>,
        dialled: mpsc::Sender<Dialled>,
        listening: watch::Sender<ListenerState>,
        udp_watch: UdpTransportWatch,
        direct_addresses: Arc<DirectAddressMonitor>,
        direct_generation: u64,
    ) -> Self {
        let address = open_tcp.address;
        let connections = Arc::new(ConnectionRevocation::default());
        let waiting = Arc::default();
        let listened = listen(listener, dialled, Arc::clone(&waiting), connections.clone());
        let task = tokio::spawn(async move {
            let _ = std::panic::AssertUnwindSafe(listened).catch_unwind().await;
            // Closing the listener ends this before it gets here, so it gets
            // here only by stopping on its own: failing, or finding nothing
            // to hand on to.
            tracing::error!("Serving listener stopped on its own");
            direct_addresses.listener_closed_if_generation(direct_generation);
            udp_watch.tell(UdpListenerState::Off);
            listening.send_if_modified(|state| {
                let listened_here = *state == ListenerState::Open { address };
                if listened_here {
                    *state = ListenerState::Failed {
                        reason: "it stopped on its own".to_owned(),
                    };
                }
                listened_here
            });
        });
        Self {
            requested,
            open_tcp,
            address,
            requested_udp,
            udp_handle,
            task,
            waiting,
            connections,
        }
    }

    /// Whether it listens where `requested` asks — where it was asked to
    /// before, or where it came to listen — and has not stopped on its own.
    fn listens_as(&self, requested: SocketAddr) -> bool {
        (requested == self.requested || requested == self.address) && !self.task.is_finished()
    }

    fn udp_matches(&self, requested_udp: ServingUdpPort) -> bool {
        self.requested_udp == requested_udp
    }
}

struct InviteLedger {
    issued: Vec<IssuedToken>,
    /// How the latest Invite issued to be shown stands. One bound to one key
    /// never moves it.
    standing: Arc<watch::Sender<InviteStanding>>,
    /// Bumped whenever the ledger's live invite set changes (for interactive
    /// pairing invite liveness watches).
    changes: Arc<watch::Sender<u64>>,
}

impl Default for InviteLedger {
    fn default() -> Self {
        Self {
            issued: Vec::new(),
            standing: Arc::new(watch::Sender::new(InviteStanding::default())),
            changes: Arc::new(watch::Sender::new(0)),
        }
    }
}

impl InviteLedger {
    fn notify_changed(&self) {
        self.changes.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Takes that an Invite to be shown is issued, lasting until `expires_at`,
    /// answering which it is within this server run.
    fn issuing(
        &self,
        expires_at: tokio::time::Instant,
        ledger: std::sync::Weak<StdMutex<Self>>,
        live: crate::protocol::LiveInvite,
    ) -> u64 {
        let since_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let serial = since_epoch.max(self.standing.borrow().serial + 1);
        let bound = self.standing.borrow().bound.clone();
        self.standing.send_replace(InviteStanding {
            bound,
            serial,
            state: InviteState::Standing,
            redeemed_by: None,
            live: Some(Box::new(live)),
        });
        self.notify_changed();
        tokio::spawn(async move {
            tokio::time::sleep_until(expires_at).await;
            if let Some(ledger) = ledger.upgrade() {
                let ledger = ledger.lock().expect("Invite ledger lock is not poisoned");
                if ledger.standing.borrow().serial == serial {
                    ledger.expire_due();
                }
            }
        });
        serial
    }

    // A timer may be late. Serialize expiry with commit, cancellation and spend.
    fn expire_due(&self) {
        if self.standing.borrow().is_standing()
            && self.issued.iter().any(|i| {
                i.bound_to.is_none()
                    && matches!(i.state, TokenState::Outstanding)
                    && i.expires_at <= tokio::time::Instant::now()
            })
        {
            self.ended(InviteState::Expired);
        }
    }

    /// Takes that the latest Invite ended as `state` says, where it stood,
    /// answering whether it did.
    fn ended(&self, state: InviteState) -> bool {
        let ended = self.end(state, None);
        self.notify_changed();
        ended
    }

    /// Takes that `peer` redeemed the latest Invite, where it stood.
    fn redeemed(&self, peer: Peer) {
        self.end(InviteState::Spent, Some(peer));
        self.notify_changed();
    }

    fn end(&self, state: InviteState, redeemed_by: Option<Peer>) -> bool {
        self.standing.send_if_modified(|standing| {
            let news = standing.is_standing();
            if news {
                standing.state = state;
                standing.live = None;
                standing.redeemed_by = redeemed_by;
            }
            news
        })
    }
}

/// Network sharing policy recorded when an Invite is issued (#1274, #1292).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct InviteSharingPolicy {
    /// Whether this invite was created through a reviewed UI flow.
    pub(super) reviewed: bool,
    /// Serving-side reviewed sharing preference (`None` when unreviewed).
    pub(super) local_share: Option<bool>,
    /// Whether the serving user explicitly toggled sharing during review.
    pub(super) network_sharing_explicit: bool,
    /// Whether the serving user explicitly changed `network:read` during review.
    pub(super) network_read_explicit: bool,
}

/// Resolved enrollment result for `Prepare` or `Commit` (#1274, #1292).
#[derive(Clone, Debug)]
pub(crate) struct EnrollmentOutcome {
    pub(crate) grant: PeerGrant,
    pub(crate) serving_share: bool,
    pub(crate) server_retained_identity: bool,
    pub(crate) committed_sharing: Option<shaman_pairing::PairingNetworkSharing>,
}

struct IssuedToken {
    token: InviteToken,
    expires_at: tokio::time::Instant,
    state: TokenState,
    /// The one full 32-byte identity pin that may redeem it, where it is issued
    /// for an offer to pair back: shown nowhere, so it stands outside
    /// superseding altogether (ADR-0066).
    bound_to: Option<Fingerprint>,
    /// What whoever redeems it may do here.
    grant: PeerGrant,
    /// Network sharing review policy recorded when this invite was issued.
    sharing: InviteSharingPolicy,
}

impl IssuedToken {
    /// Whether `pin` may redeem this token: any that holds it, unless it is
    /// bound to another.
    fn admits(&self, pin: Fingerprint) -> bool {
        self.bound_to.is_none_or(|bound_to| bound_to == pin)
    }

    /// Whether `pin` may finish its TLS handshake on this token alone: one
    /// that may redeem it, or comes too late and is to be told why. The pin
    /// that spent it has had what the token gives, so it is let in as a Peer
    /// or not at all.
    fn admits_to_handshake(&self, pin: Fingerprint) -> bool {
        let spent_it = matches!(self.state, TokenState::Spent { by } if by == pin);
        self.admits(pin) && !spent_it
    }
}

enum TokenState {
    Outstanding,
    Superseded,
    /// Redeemed, by the identity pin `by`.
    Spent {
        by: Fingerprint,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredPeer {
    #[serde(default)]
    grant_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved_grant: Option<PeerGrant>,
    id: String,
    #[serde(with = "shaman_relay_protocol::v2::fingerprint_hex")]
    pin: Fingerprint,
    /// The name the Peer gave itself when it redeemed its Invite.
    #[serde(default)]
    name: String,
    /// The offer to pair back the Peer made at the end of the ceremony that
    /// formed this Pairing, until it is answered. Made nowhere else, and held
    /// here, so a Peer holds one at most and it goes with the Pairing.
    #[serde(skip_serializing_if = "Option::is_none")]
    offer: Option<StoredHeldOffer>,
    /// Whether this Peer enrolled or connected over `ArrivedFrom::Wsl`, so
    /// `Offer to pair back` automatically includes `Way::Wsl` for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    arrived_via_wsl: bool,
    /// The Capabilities it holds here, named one by one and never as all there
    /// are, so one added later is held by no Peer until it is given. A Peer
    /// enrolled before there were any held everything, so it holds the ones
    /// there were then.
    #[serde(default = "capabilities_before_grants")]
    capabilities: Vec<PeerCapability>,
    /// How far its work here may run on its own.
    #[serde(default = "ceiling_before_grants")]
    posture_ceiling: PostureCeiling,
    /// When it last enrolled; none for one enrolled before this was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    paired_at: Option<SessionTimestamp>,
    /// When it was last heard from, as of these records last being stored:
    /// [`PeerRecords::last_seen`] says when it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_seen_at: Option<SessionTimestamp>,
    /// Declared strategy and algorithm saved from successful authentication at
    /// pairing for offline details (ADR-0115, #1123).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<crate::protocol::SavedIdentityDetails>,
    /// Per-directed-pairing network sharing consent state for this incoming
    /// pairing (Spec #1276 Phase 3, #1291).
    #[serde(
        default,
        skip_serializing_if = "crate::protocol::NetworkSharingState::is_default"
    )]
    network_sharing: crate::protocol::NetworkSharingState,
    /// How many times its Grant was edited since this Server started, so it is
    /// told each time, however soon after another that leaves it as it was.
    #[serde(skip)]
    grant_edits: u64,
}

/// What a Peer enrolled before Grants holds: written out, as what
/// [`PeerGrantPreset::Full`](crate::protocol::PeerGrantPreset::Full) gives may
/// grow.
fn capabilities_before_grants() -> Vec<PeerCapability> {
    vec![
        PeerCapability::SessionsRead,
        PeerCapability::SessionsOperate,
        PeerCapability::FilesystemRead,
        PeerCapability::UsageRead,
        PeerCapability::AgentsRemote,
    ]
}

fn ceiling_before_grants() -> PostureCeiling {
    PostureCeiling::Unrestricted
}

/// The Peers' records in `file`, each enrolled before Grants given its own,
/// stored there and then rather than whenever they next change.
fn read_peers(file: &std::path::Path) -> Result<Vec<StoredPeer>> {
    let stored: Vec<serde_json::Value> = read_records(file)?;
    let before_grants = stored
        .iter()
        .any(|peer| peer.get("capabilities").is_none() || peer.get("posture_ceiling").is_none());
    let peers: Vec<StoredPeer> = serde_json::from_value(stored.into())
        .with_context(|| format!("read Pairing records {file:?}"))?;
    if before_grants {
        write_private_json(file, &peers)?;
    }
    Ok(peers)
}

fn new_grant_revision() -> u64 {
    uuid::Uuid::new_v4().as_u64_pair().0
}

impl StoredPeer {
    /// What it may do here.
    fn grant(&self) -> PeerGrant {
        PeerGrant::new(self.capabilities.iter().copied(), self.posture_ceiling)
    }

    /// Has it hold `grant` from now on.
    fn hold(&mut self, grant: &PeerGrant) {
        if self.grant() != *grant {
            self.grant_edits += 1;
            self.grant_revision = crate::serving::new_grant_revision();
            self.saved_grant =
                (grant.is_paused() && !self.capabilities.is_empty()).then(|| self.grant());
        }
        self.capabilities = grant.capabilities().to_vec();
        self.posture_ceiling = grant.posture_ceiling();
    }

    /// The Peer as this Server's own Clients are told of it, `behind` as it
    /// was last found and `connected` as it is.
    fn listed(&self, behind: bool, connected: bool) -> Peer {
        Peer {
            id: self.id.clone(),
            fingerprint: self.id.clone(),
            name: self.name(),
            behind,
            connected,
            saved_grant: self.saved_grant.clone(),
            grant_revision: self.grant_revision,
            active_paths: Vec::new(),
            paired_at: self.paired_at,
            last_seen_at: self.last_seen_at,
            grant: self.grant().into(),
            identity: self.identity,
            network_sharing: self.network_sharing.clone(),
        }
    }

    /// The name the Peer is known by here: the one it was given at
    /// enrollment (see [`peer_name`]), or one of its fingerprint where it was
    /// given none.
    fn name(&self) -> String {
        if self.name.is_empty() {
            format!("peer {}", short_fingerprint(&self.id))
        } else {
            self.name.clone()
        }
    }
}

/// The name the Peer whose key fingerprint is `id` is known by here, from the
/// `hostname` it gave itself redeeming its Invite: that name as a Peer goes by
/// it ([`shown_peer_name`]), where a reader can be shown it as one; otherwise
/// the Peer is named by its fingerprint. Where one of `others`, the names the
/// other enrolled Peers go by, is already that name as a reader tells names
/// apart — by Unicode case folding — its fingerprint is added to tell the two
/// apart, more of it where that is not yet enough, the name giving way for it
/// so it never runs past the longest name. So no two Peers are known by one
/// name, and what a Sidekick on each sends is attributed to it alone.
fn peer_name<'a>(
    hostname: Option<&str>,
    id: &str,
    others: impl Iterator<Item = &'a str>,
) -> String {
    let others = others.map(folded).collect::<Vec<_>>();
    let name = hostname
        .and_then(|hostname| shown_peer_name(hostname).ok())
        .unwrap_or_else(|| format!("peer {}", short_fingerprint(id)));
    if !others.contains(&folded(&name)) {
        return name;
    }
    let mut told_apart = String::new();
    for prefix in fingerprint_prefixes(id) {
        let suffix = format!(" ({prefix})");
        let room = MAX_PEER_NAME_CHARS.saturating_sub(suffix.chars().count());
        let kept = name.chars().take(room).collect::<String>();
        told_apart = format!("{}{suffix}", kept.trim_end());
        if !others.contains(&folded(&told_apart)) {
            break;
        }
    }
    told_apart
}

/// Serving held still while the identity it proves is replaced or let go
/// of; see [`ServingController::pause_for_identity`].
pub(crate) struct IdentityPause {
    active: tokio::sync::OwnedMutexGuard<Option<ActiveServing>>,
    controller: ServingController,
}

/// How many Pairings ending them all ended.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct EndedPairings {
    /// With the Peers this Server admitted.
    pub(crate) peers: usize,
    /// With the Remotes this Server redeemed Invites of, as a reader is told
    /// of them.
    pub(crate) remotes: usize,
}

impl IdentityPause {
    /// Stops Serving and ends every Pairing, asking nothing of anyone, as a
    /// Server giving up its identity does: every connection a Peer holds is
    /// cut, every Invite and short code discarded, and the Peers' records,
    /// their tombstones and the Remotes' records cleared, each stored whole
    /// or not at all. The Relays are not this to touch.
    pub(crate) async fn end_every_pairing(&mut self) -> Result<EndedPairings> {
        let controller = &self.controller;
        *controller.unstarted() = None;
        controller.stop_carrying();
        controller.discard_invites();
        stop_active(
            &mut self.active,
            &controller.listening,
            &controller.udp_transport_watch(),
            &controller.direct_addresses,
            &controller.wsl_listening,
            &controller.external_connections,
        )
        .await;
        let revoked = std::mem::take(
            &mut *controller
                .revocations
                .write()
                .expect("Peer revocation lock is not poisoned"),
        );
        let tombstones = revoked
            .iter()
            .filter(|(_, revocation)| !revocation.is_live())
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for revocation in revoked.values() {
            revocation.revoke();
        }
        controller
            .awaiting_revocation
            .lock()
            .expect("awaiting revocation lock is not poisoned")
            .clear();
        // Stop publication, durably invalidate the serving discovery secret,
        // and clear peer records atomically under `peers.changing` BEFORE
        // changing the identity marker so no concurrent update/commit can
        // observe the old membership after invalidation.
        let peers = match controller.clear_peers_for_identity_replacement() {
            Ok(peers) => peers,
            Err(error) => {
                // The records stand, so their revocations stand again: each
                // Peer still enrolled may connect afresh, and each tombstone
                // stays one.
                controller.restore_revocations(&tombstones);
                return Err(error);
            }
        };
        // A Pairing that ends takes with it the remote brokered Subagents its
        // Peer owns on this Server (ADR-0095): each Peer's is told as gone,
        // as a revocation tells it, so they are stopped and deleted.
        for peer in &peers {
            let _ = controller.gone_peers.send(peer.id.clone());
        }
        let peers = peers.len();
        controller
            .persist_revoked_peer_ids()
            .context("clear the peers' tombstones")?;
        let remotes = controller
            .redeemer
            .forget_every_remote()
            .map_err(|failure| {
                anyhow::anyhow!("clear the remotes' records: {}", failure.message)
            })?;
        Ok(EndedPairings { peers, remotes })
    }

    /// Lets Serving go on, starting it under `settings` where they ask for
    /// it and it is not running, proving the identity as it now stands.
    pub(crate) async fn resume(mut self, settings: Option<ServingSettings>) -> Result<()> {
        self.controller.reconcile_discovery_identity();
        match settings {
            Some(settings) if settings.enabled && self.active.is_none() => {
                self.controller.adopt_held(&mut self.active, settings).await
            }
            _ => Ok(()),
        }
    }

    /// Lets Serving go on stopped, to start at its next use where `settings`
    /// ask for it, as it does with no identity key to prove.
    pub(crate) fn leave_unstarted(self, settings: Option<ServingSettings>) {
        if let Some(settings) = settings.filter(|settings| settings.enabled) {
            *self.controller.unstarted() = Some(settings);
        }
    }
}

#[derive(Clone)]
struct ServingState {
    controller: ServingController,
    hostname: String,
    protocol: PairingProtocol,
}

#[derive(Clone, Debug)]
struct ServingConnectionInfo {
    peer_pin: Option<Fingerprint>,
    peer_identity: Option<CanonicalIdentity>,
    enrollment_token: Option<InviteToken>,
    arrived_via_wsl: bool,
}

impl ServingController {
    /// The Serving side of a Server proving itself as `identity`, and the
    /// redeeming side beside it, which `redeemer` makes to prove that very
    /// identity — so the two never prove different keys — and beside whose
    /// records under its directory its own are kept. It answers Peers by
    /// carrying their requests to the local Session API at `local_base_url`
    /// with `local_token`, and its offer to pair back attaches to the
    /// redeemer.
    pub(crate) fn new(
        identity: IdentityKey,
        redeemer: impl FnOnce(Arc<dyn crate::pairing::Identity>) -> Result<Redeemer>,
        invite_ttl: tokio::time::Duration,
        local_base_url: String,
        local_token: String,
    ) -> Result<Self> {
        Self::carrying_to(
            identity,
            redeemer,
            invite_ttl,
            Some(LocalApi {
                base_url: local_base_url,
                token: local_token,
                http: crate::runtime::loopback_http_client(),
            }),
        )
    }

    /// The Serving side of a Server at rest, which no Server runs over and
    /// so Serves nobody, beside its redeeming side, as [`Self::new`] makes
    /// them: what records their Pairings, and nothing that answers a Peer.
    pub(crate) fn at_rest(
        identity: IdentityKey,
        redeemer: impl FnOnce(Arc<dyn crate::pairing::Identity>) -> Result<Redeemer>,
    ) -> Result<Self> {
        let defaults = crate::server::ServerTimings::default();
        Self::carrying_to(identity, redeemer, defaults.invite_ttl, None)
    }

    /// The Serving side, as [`Self::new`] makes it, carrying Peers' requests
    /// on to `local_api` where there is one.
    fn carrying_to(
        identity: IdentityKey,
        redeemer: impl FnOnce(Arc<dyn crate::pairing::Identity>) -> Result<Redeemer>,
        invite_ttl: tokio::time::Duration,
        local_api: Option<LocalApi>,
    ) -> Result<Self> {
        let redeemer = redeemer(Arc::new(identity.clone()))?;
        let data_dir = redeemer.data_dir().to_path_buf();
        let mut peers = read_peers(&data_dir.join(PEERS_FILE))?;
        pair_back::recover_offers(&data_dir, &mut peers, &redeemer)?;
        // Drop any provisional uncommitted remote (and any provisional
        // pair-back offer attached to it) left on disk if the Server stopped
        // mid-Commit, preserving every committed Pairing.
        redeemer.drop_uncommitted();
        let mut revocations = peers
            .iter()
            .map(|peer| (peer.id.clone(), Arc::new(ConnectionRevocation::default())))
            .collect::<HashMap<_, _>>();
        for id in read_records::<Vec<String>>(&data_dir.join(REVOKED_PEERS_FILE))? {
            let revocation = Arc::new(ConnectionRevocation::default());
            revocation.revoke();
            revocations.insert(id, revocation);
        }
        let defaults = crate::server::ServerTimings::default();
        let invites = Arc::new(StdMutex::new(InviteLedger::default()));
        let listening = watch::Sender::new(ListenerState::Off);
        let direct_address_scanner: Arc<dyn InterfaceScanner> = Arc::new(OsInterfaceScanner);
        let direct_address_refresh_interval = DEFAULT_DIRECT_ADDRESS_REFRESH_INTERVAL;
        let direct_address_policy = redeemer.direct_address_policy();
        let offered_direct_address_policy = DirectAddressPolicy::STANDARD;
        let direct_addresses = DirectAddressMonitor::new(
            Arc::clone(&direct_address_scanner),
            direct_address_refresh_interval,
            offered_direct_address_policy,
        );
        let wsl_listening = watch::Sender::new(WslListenerState::Off);
        let wsl_state = Arc::new(StdMutex::new(wsl::read_wsl_serving_state(&data_dir)?));
        let wsl_transport = platform_wsl_transport();
        let wsl_peers = Arc::new(StdMutex::new(
            peers
                .iter()
                .filter(|peer| peer.arrived_via_wsl)
                .map(|peer| peer.pin)
                .collect::<HashSet<_>>(),
        ));
        let serving = watch::channel(ServingStretch::default()).0;
        let offered_relays = Arc::new(watch::channel(Vec::new()).0);
        let ceilings = HeldCeilings::default();
        ceilings.take_up(&peers);
        let initial_serving_pin = identity
            .fingerprint()
            .ok()
            .flatten()
            .and_then(|hex| Fingerprint::from_hex(&hex).ok());
        let initial_peer_pins: Vec<Fingerprint> = peers.iter().map(|peer| peer.pin).collect();
        let discovery_secret =
            ServingDiscoveryStore::load_or_init(&data_dir, initial_serving_pin, &initial_peer_pins);
        let peers = PeerRecords {
            file: data_dir.join(PEERS_FILE),
            records: Arc::new(RwLock::new(peers)),
            changing: Arc::default(),
            behind: Arc::default(),
            activity: PeerActivity::with_history(
                redeemer.shared_connectivity_history(),
                redeemer.shared_history_clock(),
            ),
            changes: Arc::new(watch::channel(0).0),
            ceilings,
        };
        let relays = redeemer.relays();
        let configured_hostnames = Arc::new(watch::channel(Vec::new()).0);
        let udp_listening = Arc::new(watch::channel(UdpListenerState::Off).0);
        let advertise_direct_quic = Arc::new(watch::channel(true).0);
        let handshake_admission = ServingHandshakeAdmission::new(
            ServingAdmissionConfig::default()
                .with_handshake_timeout(defaults.serving_handshake_timeout),
        );
        let offering = pair_back::Offering {
            invites: invites.clone(),
            peers: peers.clone(),
            identity: identity.clone(),
            listening: listening.clone(),
            udp_listening: udp_listening.clone(),
            advertise_direct_quic: advertise_direct_quic.clone(),
            direct_addresses: direct_addresses.clone(),
            direct_address_policy,
            configured_hostnames: configured_hostnames.clone(),
            wsl_listening: wsl_listening.clone(),
            wsl_peers: wsl_peers.clone(),
            serving: serving.clone(),
            offered_relays: offered_relays.clone(),
            relays: relays.clone(),
            protocol: redeemer.protocol(),
        };
        let pair_back = PairBack::new(
            defaults.pair_back_invite_ttl,
            defaults.pair_back_retry_interval,
            offering,
        );
        let controller = Self {
            replies: Arc::default(),
            local_api,
            stopping: Arc::new(watch::Sender::new(false)),
            arrival_grace: defaults.peer_request_arrival_grace,
            active: Arc::new(Mutex::new(None)),
            unstarted: Arc::default(),
            listening,
            udp_listening,
            advertise_direct_quic,
            handshake_admission,
            packet_endpoint: Arc::default(),
            direct_quic_hook: Arc::new(StdMutex::new(Some(
                Arc::new(DirectH3ServerHook) as Arc<dyn DirectQuicServerHook>
            ))),
            wake_invalidation_hook: Arc::default(),
            direct_addresses,
            direct_address_scanner,
            direct_address_refresh_interval,
            direct_address_policy,
            wsl_listening,
            wsl_state,
            wsl_transport,
            wsl_peers,
            serving,
            carried: Arc::default(),
            invite_ttl,
            handshake_timeout: defaults.serving_handshake_timeout,
            keepalive: Keepalive {
                interval: defaults.pairing_keepalive_interval,
                timeout: defaults.pairing_keepalive_timeout,
            },
            invites,
            interactive: Arc::default(),
            protocol: redeemer.protocol(),
            identity,
            peers,
            discovery_secret,
            relays,
            redeemer,
            revocations: Arc::new(RwLock::new(revocations)),
            awaiting_revocation: Arc::default(),
            external_connections: Arc::default(),
            forwarded_author_proof: URL_SAFE_NO_PAD.encode(new_token().as_bytes()).into(),
            offered_relays,
            configured_hostnames,
            transport_support: Arc::new(
                watch::channel(shaman_pairing::TransportSupport::empty()).0,
            ),
            discovery_enabled: Arc::new(watch::channel(true).0),
            lan_discovery: Arc::new(Mutex::new(None)),
            pair_back,
            offered_direct_address_policy,
            channel: None,
            description: Arc::new(StdMutex::new(String::new())),
            interactive_pairing: watch::channel(false).0,
            data_dir,
            gone_peers: broadcast::channel(GONE_PEERS_HELD).0,
            lowered_ceilings: broadcast::channel(LOWERED_CEILINGS_HELD).0,
        };
        controller.attach_pair_back();
        Ok(controller)
    }

    /// The Serving side of a Server under `data_dir` as a test makes one,
    /// proving itself as `identity`, with the redeemer beside it made as a
    /// Server makes its own but for its timings, which are the defaults.
    #[cfg(test)]
    pub(crate) fn for_tests(
        data_dir: &std::path::Path,
        identity: IdentityKey,
        local_base_url: impl Into<String>,
    ) -> Self {
        Self::for_tests_with_protocol(data_dir, identity, local_base_url, PairingProtocol::CURRENT)
    }

    #[cfg(test)]
    fn for_tests_with_protocol(
        data_dir: &std::path::Path,
        identity: IdentityKey,
        local_base_url: impl Into<String>,
        protocol: PairingProtocol,
    ) -> Self {
        Self::new(
            identity,
            |identity| {
                Redeemer::new(
                    data_dir,
                    protocol,
                    identity,
                    crate::pairing::RedeemerTimings {
                        direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
                        ..crate::pairing::RedeemerTimings::default()
                    },
                )
                .map(|r| {
                    r.with_direct_quic_dialer(Arc::new(shaman_quic::DirectH3Dialer::default()))
                })
            },
            tokio::time::Duration::from_secs(60),
            local_base_url.into(),
            "token".to_owned(),
        )
        .expect("read the Pairings' records")
    }

    /// Sets the Server's Channel, reported to Peers on health probes.
    pub(crate) fn with_channel(mut self, channel: impl Into<String>) -> Self {
        let channel = channel.into();
        self.channel = (!channel.trim().is_empty()).then_some(channel);
        self
    }

    /// Updates the user-set description of this machine (`server.description`),
    /// reported to Peers on health probes when non-empty.
    pub(crate) fn set_description(&self, description: String) {
        *self
            .description
            .lock()
            .expect("serving description lock is never poisoned") = description;
    }

    /// Updates the immediate local `interactive_pairing` gate (ADR-0118).
    /// Turning it off wakes subscribers immediately so any pending interactive
    /// exchange aborts without affecting ordinary Invites or Pairings; turning
    /// it on opens no attempt by itself.
    pub(crate) fn set_interactive_pairing(&self, enabled: bool) {
        let _ = self.interactive_pairing.send_if_modified(|current| {
            if *current == enabled {
                false
            } else {
                *current = enabled;
                true
            }
        });
    }

    /// Whether experimental interactive pairing is currently opted in locally.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn interactive_pairing_enabled(&self) -> bool {
        *self.interactive_pairing.borrow()
    }

    /// Subscribes to live changes of the local `interactive_pairing` gate.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn subscribe_interactive_pairing(&self) -> watch::Receiver<bool> {
        self.interactive_pairing.subscribe()
    }

    /// Machine and build metadata for this Serving Server, shared with
    /// authenticated Peers on `GET /health`.
    fn host_info(&self) -> crate::protocol::RemoteHostInfo {
        let description = self
            .description
            .lock()
            .expect("serving description lock is never poisoned")
            .clone();
        local_host_info(self.channel.as_deref(), &description)
    }

    /// Bounds how long a token issued for an offer to pair back lives, and how
    /// soon a try that came to nothing is made again.
    pub(crate) fn with_pair_back_timings(
        mut self,
        invite_ttl: tokio::time::Duration,
        retry_interval: tokio::time::Duration,
    ) -> Self {
        self.pair_back = PairBack::new(invite_ttl, retry_interval, self.offering());
        self.attach_pair_back();
        self
    }

    /// Attaches the offer to pair back to the redeemer, telling the offers as
    /// records now stand.
    fn attach_pair_back(&self) {
        self.redeemer.attach(self.pair_back.clone());
        self.pair_back.offers_changed(&self.redeemer);
    }

    /// Has a listener bound to a loopback address count as a way to offer, for
    /// the tests whose machines are one machine.
    pub(crate) fn offering_loopback(mut self, loopback: bool) -> Self {
        self.offered_direct_address_policy = if loopback {
            DirectAddressPolicy::ALLOWING_LOOPBACK
        } else {
            DirectAddressPolicy::STANDARD
        };
        self.rebuild_direct_addresses();
        let (invite_ttl, retry_interval) = self.pair_back.timings();
        self.with_pair_back_timings(invite_ttl, retry_interval)
    }

    /// Injects the OS interface scanner used by the live direct-address
    /// monitor.
    pub(crate) fn with_direct_address_scanner(
        mut self,
        scanner: Arc<dyn InterfaceScanner>,
    ) -> Self {
        self.direct_address_scanner = scanner;
        self.rebuild_direct_addresses();
        let (invite_ttl, retry_interval) = self.pair_back.timings();
        self.with_pair_back_timings(invite_ttl, retry_interval)
    }

    /// Injects the periodic refresh interval used while a wildcard Serving TCP
    /// listener is open (defaults to 5 seconds).
    pub(crate) fn with_direct_address_refresh_interval(
        mut self,
        interval: tokio::time::Duration,
    ) -> Self {
        self.direct_address_refresh_interval = interval;
        self.rebuild_direct_addresses();
        let (invite_ttl, retry_interval) = self.pair_back.timings();
        self.with_pair_back_timings(invite_ttl, retry_interval)
    }

    fn rebuild_direct_addresses(&mut self) {
        self.direct_addresses = DirectAddressMonitor::new(
            Arc::clone(&self.direct_address_scanner),
            self.direct_address_refresh_interval,
            self.offered_direct_address_policy,
        );
    }

    /// Policy applied to automatically offered direct listener addresses
    /// (`STANDARD` in production; `ALLOWING_LOOPBACK` only in test opt-in).
    pub(crate) fn offered_direct_address_policy(&self) -> DirectAddressPolicy {
        self.offered_direct_address_policy
    }

    /// Current live snapshot of the Serving TCP listener's direct addresses
    /// (staged for Phase 1 live updates #507 and LAN discovery #1174).
    #[allow(dead_code)]
    pub(crate) fn direct_addresses_snapshot(&self) -> DirectAddressSnapshot {
        self.direct_addresses.snapshot()
    }

    /// Subscribes to live direct-address snapshot changes for read-only
    /// loopback client pushes (`serving_direct_addresses`) and staged Phase 1
    /// consumers (`#507` live updates, `#1174` LAN discovery).
    pub(crate) fn subscribe_direct_addresses(&self) -> watch::Receiver<DirectAddressSnapshot> {
        self.direct_addresses.subscribe()
    }

    /// Triggers an immediate direct-address refresh when the TCP listener is
    /// open (no-op with zero polling while closed).
    pub(crate) async fn refresh_direct_addresses(&self) -> DirectAddressSnapshot {
        self.direct_addresses.refresh().await
    }

    /// Active pre-cutover direct ways from the single live listener source,
    /// shared consistently across `/serve`, CLI `shaman serve invite`, and
    /// pair-back.
    pub(crate) fn offered_direct_ways(&self) -> std::result::Result<Vec<Way>, DirectScanFailure> {
        self.direct_addresses.active_offered_ways()
    }

    /// What the offer to pair back holds of the Serving side.
    fn offering(&self) -> pair_back::Offering {
        pair_back::Offering {
            invites: self.invites.clone(),
            peers: self.peers.clone(),
            identity: self.identity.clone(),
            listening: self.listening.clone(),
            udp_listening: self.udp_listening.clone(),
            advertise_direct_quic: self.advertise_direct_quic.clone(),
            direct_addresses: self.direct_addresses.clone(),
            direct_address_policy: self.direct_address_policy,
            wsl_listening: self.wsl_listening.clone(),
            wsl_peers: self.wsl_peers.clone(),
            serving: self.serving.clone(),
            offered_relays: self.offered_relays.clone(),
            configured_hostnames: self.configured_hostnames.clone(),
            relays: self.relays.clone(),
            protocol: self.protocol,
        }
    }

    /// Injects a [`WslTransport`] for the Serving side's host-only WSL listener.
    pub(crate) fn with_wsl_transport(mut self, transport: Arc<dyn WslTransport>) -> Self {
        self.wsl_transport = transport;
        self
    }

    /// The [`WslTransport`] used for the Serving side's host-only WSL listener.
    #[cfg(test)]
    pub(crate) fn wsl_transport(&self) -> &Arc<dyn WslTransport> {
        &self.wsl_transport
    }

    /// Channel-local WSL serving state persisted in `data_dir/wsl-serving.json`.
    pub(crate) fn wsl_serving_state(&self) -> WslServingState {
        self.wsl_state
            .lock()
            .expect("WSL serving state lock is not poisoned")
            .clone()
    }

    /// Whether host-only WSL serving is enabled in channel-local state.
    pub(crate) fn wsl_serving_enabled(&self) -> bool {
        self.wsl_serving_state().enabled
    }

    /// How the host-only WSL listener stands, moving on as that changes.
    pub(crate) fn wsl_listener(&self) -> watch::Receiver<WslListenerState> {
        self.wsl_listening.subscribe()
    }

    /// The open `Way::Wsl` this Server can offer right now, if any.
    pub(crate) fn wsl_way(&self) -> Option<Way> {
        self.wsl_listening.borrow().open_way()
    }

    /// Enables host-only WSL serving in channel-local `data_dir` state,
    /// allocating and persisting a deterministic collision-free vsock port if
    /// none is assigned yet (leaving `serving.listener` and `serving.relays`
    /// untouched). Starts the WSL listener immediately when Serving is active.
    pub(crate) async fn enable_wsl_serving(&self, scope: WslPortScope<'_>) -> Result<u32> {
        let current = self.wsl_serving_state();
        let port = match current.port {
            Some(existing) if scope.contains(existing) => existing,
            _ => {
                let used = wsl::known_wsl_remote_ports(&self.redeemer);
                let vm_id = self.wsl_transport.current_vm_id();
                wsl::allocate_wsl_port(scope, &used, |candidate| {
                    match self.wsl_transport.bind(vm_id, candidate) {
                        Ok(listener) => {
                            drop(listener);
                            Ok(())
                        }
                        // On Windows when no WSL2 VM is running yet (`vm_id == None`),
                        // live AF_HYPERV bind requires a VmId; skip the live probe and
                        // still avoid collisions against known local WSL Remotes.
                        Err(error)
                            if vm_id.is_none()
                                && error.kind() == std::io::ErrorKind::InvalidInput =>
                        {
                            Ok(())
                        }
                        Err(error) => Err(error),
                    }
                })
                .context("allocate WSL vsock port")?
            }
        };
        let next = WslServingState {
            enabled: true,
            port: Some(port),
        };
        wsl::write_wsl_serving_state(&self.data_dir, &next)?;
        *self
            .wsl_state
            .lock()
            .expect("WSL serving state lock is not poisoned") = next;
        let mut active = self.active.lock().await;
        if let Some(running) = active.as_mut() {
            self.adopt_wsl_listener(running).await?;
        }
        Ok(port)
    }

    /// Disables host-only WSL serving in channel-local `data_dir` state while
    /// preserving the allocated port for future re-enabling.
    #[allow(dead_code)]
    pub(crate) async fn disable_wsl_serving(&self) -> Result<()> {
        let mut next = self.wsl_serving_state();
        next.enabled = false;
        wsl::write_wsl_serving_state(&self.data_dir, &next)?;
        *self
            .wsl_state
            .lock()
            .expect("WSL serving state lock is not poisoned") = next;
        let mut active = self.active.lock().await;
        if let Some(running) = active.as_mut() {
            self.adopt_wsl_listener(running).await?;
        }
        Ok(())
    }

    /// Updates the Windows host's active WSL2 `VmId` and re-binds the
    /// `AF_HYPERV` listener when WSL serving is active (ADR-0103).
    pub(crate) async fn rebind_wsl_vm_id(&self, vm_id: Option<VmId>) -> Result<()> {
        self.wsl_transport.set_vm_id(vm_id);
        let mut active = self.active.lock().await;
        if let Some(running) = active.as_mut() {
            self.adopt_wsl_listener(running).await?;
        }
        Ok(())
    }

    /// The redeeming side this Serves beside.
    pub(crate) fn redeemer(&self) -> &Redeemer {
        &self.redeemer
    }

    pub(crate) fn live_incoming_connections(&self) -> Vec<crate::protocol::LiveConnectionRecord> {
        self.peers.live_connections()
    }

    pub(crate) fn live_incoming_connections_with_sockets(
        &self,
    ) -> Vec<crate::protocol::LiveConnectionWithSocket> {
        self.peers.live_connections_with_sockets()
    }

    /// Withdraws current measurements across live incoming connections on
    /// system wake or network roam (`#1252`, `#1282`), and notifies any
    /// registered wake invalidation hook (such as passive Tailscale status,
    /// `#1288`).
    pub(crate) fn invalidate_incoming_measurements(&self) {
        self.peers.invalidate_measurements();
        let hook = self
            .wake_invalidation_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    pub(crate) fn set_wake_invalidation_hook(&self, hook: Option<WakeInvalidationHook>) {
        *self
            .wake_invalidation_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    pub(crate) fn incoming_connectivity_changes(&self) -> watch::Receiver<u64> {
        self.peers.connectivity_changes()
    }

    pub(crate) fn incoming_peer_history_snapshots(
        &self,
    ) -> Vec<crate::protocol::IncomingPeerHistorySnapshot> {
        self.peers.incoming_peer_history_snapshots()
    }

    /// This Server's shared Relays handle.
    pub(crate) fn relays(&self) -> GivenRelays {
        self.relays.clone()
    }

    /// Bounds how long a Peer's request has to arrive whole once this Server
    /// is stopping.
    pub(crate) fn with_arrival_grace(mut self, grace: tokio::time::Duration) -> Self {
        self.arrival_grace = grace;
        self
    }

    /// Has each request a Peer is still sending given up unless the rest of it
    /// arrives shortly, as this Server is stopping and its stop waits on the
    /// requests it has begun.
    pub(crate) fn stop_awaiting_requests(&self) {
        self.stopping.send_replace(true);
    }

    /// Resolves once a request asked now has had as long to arrive as it is
    /// given while this Server stops: never, unless it does.
    fn arrival_overdue(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut stopping = self.stopping.subscribe();
        let grace = self.arrival_grace;
        async move {
            if stopping.wait_for(|stopping| *stopping).await.is_err() {
                std::future::pending::<()>().await;
            }
            tokio::time::sleep(grace).await;
        }
    }

    /// Bounds how long a connection of a Pairing may take to finish its TLS
    /// handshake before it is dropped.
    pub(crate) fn with_handshake_timeout(mut self, timeout: tokio::time::Duration) -> Self {
        self.handshake_timeout = timeout;
        self.handshake_admission = ServingHandshakeAdmission::new(
            ServingAdmissionConfig::default().with_handshake_timeout(timeout),
        );
        self
    }

    /// Installs or clears the optional transport-agnostic direct QUIC server
    /// hook that adopts the bound UDP socket opened by [`ServingController`].
    pub(crate) fn set_direct_quic_hook(&self, hook: Option<Arc<dyn DirectQuicServerHook>>) {
        *self
            .direct_quic_hook
            .lock()
            .expect("direct QUIC hook lock is not poisoned") = hook;
    }

    /// Returns the live direct UDP listener state bound alongside TCP.
    pub(crate) fn udp_listener_state(&self) -> UdpListenerState {
        self.udp_listening.borrow().clone()
    }

    /// Subscribes to live direct UDP listener state transitions.
    pub(crate) fn subscribe_udp_listening(&self) -> watch::Receiver<UdpListenerState> {
        self.udp_listening.subscribe()
    }

    fn udp_transport_watch(&self) -> UdpTransportWatch {
        UdpTransportWatch {
            udp_listening: Arc::clone(&self.udp_listening),
            advertise_direct_quic: Arc::clone(&self.advertise_direct_quic),
            transport_support: Arc::clone(&self.transport_support),
        }
    }

    /// Gate for emitting opened direct UDP ports in invites, `PairingUpdate`s,
    /// and LAN DNS-SD TXT `q=<port>` records (default `true` in Phase 2,
    /// #1190; can be disabled in tests simulating Phase 1 TCP-only servers).
    pub(crate) fn set_advertise_direct_quic(&self, enabled: bool) {
        self.advertise_direct_quic.send_if_modified(|current| {
            if *current == enabled {
                false
            } else {
                *current = enabled;
                true
            }
        });
        self.udp_transport_watch().sync_transport_support();
    }

    /// Whether direct UDP/QUIC advertisement is currently enabled.
    pub(crate) fn advertise_direct_quic(&self) -> bool {
        *self.advertise_direct_quic.borrow()
    }

    /// Subscribes to changes in the direct QUIC advertisement opt-in gate.
    pub(crate) fn subscribe_advertise_direct_quic(&self) -> watch::Receiver<bool> {
        self.advertise_direct_quic.subscribe()
    }

    /// Returns the opened UDP listener iff direct QUIC advertisement is opted
    /// in AND the local UDP listener is currently open.
    pub(crate) fn advertised_udp_listener(&self) -> Option<OpenUdpListener> {
        self.advertise_direct_quic()
            .then(|| self.udp_listening.borrow().open())
            .flatten()
    }

    /// Projects the live direct UDP bind state into the loopback
    /// administration [`crate::protocol::UdpBindStatus`] representation.
    pub(crate) fn udp_bind_status(&self) -> crate::protocol::UdpBindStatus {
        let tcp_port = match &*self.listening.borrow() {
            ListenerState::Open { address } => address.port(),
            ListenerState::Off | ListenerState::Failed { .. } => 0,
        };
        match self.udp_listener_state() {
            UdpListenerState::Off => crate::protocol::UdpBindStatus::Off,
            UdpListenerState::Open(open) => crate::protocol::UdpBindStatus::Open {
                address: open.address,
                tcp_port,
                explicit: open.explicit,
                os_assigned_fallback: open.os_assigned_fallback,
            },
            UdpListenerState::Failed {
                requested_port,
                reason,
            } => crate::protocol::UdpBindStatus::Failed {
                requested_port: requested_port.map(std::num::NonZeroU16::get),
                reason,
            },
        }
    }

    /// Projects advisory forwarding warnings into loopback administration
    /// [`crate::protocol::ServingForwardingWarning`] values.
    pub(crate) fn protocol_forwarding_warnings(
        &self,
    ) -> Vec<crate::protocol::ServingForwardingWarning> {
        self.forwarding_warnings()
            .into_iter()
            .map(|warning| match warning {
                ForwardingWarning::ExternalTcpWithoutUdp { endpoint } => {
                    crate::protocol::ServingForwardingWarning::ExternalTcpWithoutUdp { endpoint }
                }
                ForwardingWarning::UnfixedLocalUdpPort {
                    tcp_port,
                    udp_port,
                    os_assigned_fallback,
                } => crate::protocol::ServingForwardingWarning::UnfixedLocalUdpPort {
                    tcp_port,
                    udp_port,
                    os_assigned_fallback,
                },
                ForwardingWarning::ExplicitUdpBindFailed {
                    requested_port,
                    reason,
                } => crate::protocol::ServingForwardingWarning::ExplicitUdpBindFailed {
                    requested_port: requested_port.get(),
                    reason,
                },
            })
            .collect()
    }

    /// Computes advisory port-forwarding warnings for the current listener and
    /// configured hostnames (ADR-0124, #1189). Never alters router settings.
    pub(crate) fn forwarding_warnings(&self) -> Vec<ForwardingWarning> {
        let tcp_port = match &*self.listening.borrow() {
            ListenerState::Open { address } => Some(address.port()),
            ListenerState::Off | ListenerState::Failed { .. } => None,
        };
        let udp_state = self.udp_listening.borrow().clone();
        let configured = self.configured_hostnames.borrow().clone();
        compute_forwarding_warnings(tcp_port, &udp_state, &configured)
    }

    /// Attaches the live experimental interactive pairing coordinator so
    /// Relay-carried `shaman-interactive/1` ALPN connections are routed onto
    /// the isolated verification channel.
    pub(crate) fn attach_interactive(&self, coordinator: DesktopInteractiveCoordinator) {
        *self
            .interactive
            .lock()
            .expect("interactive pairing coordinator lock is not poisoned") = Some(coordinator);
    }

    /// Returns the expiry instant if `token` is an outstanding (not spent, not
    /// superseded, not expired) ordinary Invite on this Server.
    pub(crate) fn outstanding_invite_expiry(
        &self,
        token: &InviteToken,
        now: std::time::Instant,
    ) -> Option<std::time::Instant> {
        let invites = self
            .invites
            .lock()
            .expect("Invite ledger lock is not poisoned");
        let tokio_now = tokio::time::Instant::now();
        invites.issued.iter().find_map(|issued| {
            if issued.token == *token
                && issued.bound_to.is_none()
                && matches!(issued.state, TokenState::Outstanding)
                && issued.expires_at > tokio_now
            {
                let remaining = issued.expires_at.saturating_duration_since(tokio_now);
                Some(now + remaining)
            } else {
                None
            }
        })
    }

    /// Subscribes to invite ledger changes (issue, spend, supersede, discard, expire).
    pub(crate) fn subscribe_invite_changes(&self) -> watch::Receiver<u64> {
        self.invites
            .lock()
            .expect("Invite ledger lock is not poisoned")
            .changes
            .subscribe()
    }

    /// Sets how this Server makes sure the other on a Pairing's connection
    /// still answers.
    pub(crate) fn with_keepalive(mut self, keepalive: Keepalive) -> Self {
        self.keepalive = keepalive;
        self
    }

    /// Whether Serving has started, whatever becomes of its listener: its Setting
    /// being on says nothing of this where it could not start.
    pub(crate) fn is_serving(&self) -> bool {
        self.serving.borrow().serving
    }

    /// How long an Invite this Server issues lasts.
    pub(crate) fn invite_ttl(&self) -> tokio::time::Duration {
        self.invite_ttl
    }

    /// Where the listener listens, if anywhere.
    pub(crate) fn address(&self) -> Option<SocketAddr> {
        match *self.listening.borrow() {
            ListenerState::Open { address } => Some(address),
            ListenerState::Off | ListenerState::Failed { .. } => None,
        }
    }

    /// How the listener stands, moving on as that changes.
    pub(crate) fn listener(&self) -> watch::Receiver<ListenerState> {
        self.listening.subscribe()
    }

    pub(crate) async fn issue_invite(
        &self,
        request: IssueInviteRequest,
    ) -> std::result::Result<IssuedInvite, PairingFailure> {
        Ok(self.issue_invite_granting(request).await?.0)
    }

    // Re-read only the selected sources at the point we replace the live token.
    fn check_invite_sources(
        &self,
        request: &IssueInviteRequest,
    ) -> std::result::Result<(), PairingFailure> {
        let listener = self.listening.borrow().clone();
        let host = self.wsl_listening.borrow().clone();
        let changed = |what: &str| {
            PairingFailure::new(
                SessionErrorCode::InvalidInviteWays,
                format!("{what} changed. Review the ways and create the invite again."),
            )
        };
        for way in &request.ways {
            if matches!(way, Way::Relay(_) | Way::Wsl { .. })
                && self.offered(way, &listener, &host).ok().flatten().is_none()
            {
                return Err(changed(&way.to_string()));
            }
        }
        let Some(review) = &request.reviewed_network else {
            return Ok(());
        };
        if !listener.reachable_by_others()
            || listener
                != (ListenerState::Open {
                    address: review.listener,
                })
            || self
                .advertised_udp_listener()
                .map(|u| crate::protocol::InviteUdp {
                    address: u.address,
                    dual_stack: u.dual_stack,
                })
                != review.udp
        {
            return Err(changed("Network listener or ports"));
        }
        if review.automatic {
            let snapshot = self.direct_addresses.snapshot();
            if let DirectAddressSnapshot::Open {
                last_error: Some(reason @ DirectScanFailure::Overflow { .. }),
                ..
            }
            | DirectAddressSnapshot::OpenUnavailable {
                reason: reason @ DirectScanFailure::Overflow { .. },
                ..
            } = &snapshot
            {
                return Err(PairingFailure::new(
                    SessionErrorCode::InvalidInviteWays,
                    reason.to_string(),
                ));
            }
            let mut actual = snapshot.active_direct_addresses();
            let mut selected = request
                .ways
                .iter()
                .filter_map(|w| {
                    if let Way::Direct(a) = w {
                        Some(*a)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>();
            actual.sort_unstable();
            selected.sort_unstable();
            if actual != selected
                || selected
                    .iter()
                    .any(|a| self.direct_address_policy.normalize_socket_addr(*a).ok() != Some(*a))
            {
                return Err(changed("Network addresses"));
            }
            let mut names = self
                .configured_hostnames
                .borrow()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            let mut selected_names = request.configured_hostnames.clone();
            names.sort();
            selected_names.sort();
            if names != selected_names {
                return Err(changed("Configured hostnames"));
            }
        }
        Ok(())
    }

    /// Issues an Invite as [`Self::issue_invite`] does, answering what it
    /// grants too.
    pub(crate) async fn issue_invite_granting(
        &self,
        request: IssueInviteRequest,
    ) -> std::result::Result<(IssuedInvite, PeerGrant), PairingFailure> {
        if request.reviewed_invite.is_some() && !self.is_serving() {
            return Err(PairingFailure::new(
                SessionErrorCode::ServingListenerFailed,
                "Turn on serving before creating an invite",
            ));
        }
        let default_grant = if request.network_sharing_reviewed {
            PeerGrantPreset::Operate.grant()
        } else {
            PeerGrantPreset::Operate.unreviewed_grant()
        };
        let grant = granted(default_grant, &request.grant)?;
        let sharing = InviteSharingPolicy {
            reviewed: request.network_sharing_reviewed,
            local_share: request
                .network_sharing_reviewed
                .then(|| request.network_sharing.unwrap_or(true)),
            network_sharing_explicit: request.network_sharing_explicit,
            network_read_explicit: request.network_read_explicit,
        };
        {
            let mut active = self.active.lock().await;
            if active.is_none() && request.reviewed_invite.is_none() {
                // Serving its Settings ask for that could not start as they
                // were adopted is started at this use of it instead.
                let Some(settings) = self.unstarted().clone() else {
                    return Err(PairingFailure::new(
                        SessionErrorCode::ServingListenerFailed,
                        "Serving is disabled",
                    ));
                };
                if let Err(error) = self.adopt_held(&mut active, settings).await
                    && active.is_none()
                {
                    return Err(identity_failure(error));
                }
            }
        }
        if (request.ways.iter().any(|w| matches!(w, Way::Direct(_)))
            || request
                .reviewed_network
                .as_ref()
                .is_some_and(|r| r.automatic))
            && matches!(*self.listening.borrow(), ListenerState::Open { .. })
        {
            let _ = self.direct_addresses.refresh().await;
        }
        let listening = self.listening.borrow().clone();
        let wsl_listening = self.wsl_listening.borrow().clone();
        if request.reviewed_network.is_some() {
            self.check_invite_sources(&request)?;
        }
        let has_structured_extras = !request.configured_hostnames.is_empty()
            || !request.invite_only_hostnames.is_empty()
            || !request.manual_addresses.is_empty();
        if has_structured_extras {
            let mut automatic_ips = Vec::new();
            let mut relays = Vec::new();
            let mut wsl_port = None;
            for way in &request.ways {
                if let Some(offered) = self.offered(way, &listening, &wsl_listening)? {
                    match offered {
                        Way::Direct(addr) => automatic_ips.push(addr),
                        Way::Relay(relay) => relays.push(relay),
                        Way::Wsl { port } => wsl_port = Some(port),
                        Way::Hostname { .. } | Way::Unknown => {}
                    }
                }
            }
            let advertised_udp = self.advertised_udp_listener();
            let listener_ports = match &listening {
                ListenerState::Open { address, .. } => std::num::NonZeroU16::new(address.port())
                    .map(|tcp| shaman_pairing::DirectPorts {
                        tcp,
                        udp: advertised_udp.and_then(OpenUdpListener::port),
                    }),
                ListenerState::Off => {
                    return Err(PairingFailure::new(
                        SessionErrorCode::InvalidInviteWays,
                        "the serving listener is off, so an invite offers no direct hostnames \
                         or manual addresses; offer the relays it serves through, or turn the \
                         listener on",
                    ));
                }
                ListenerState::Failed { reason } => {
                    return Err(PairingFailure::new(
                        SessionErrorCode::InvalidInviteWays,
                        format!(
                            "the serving listener is not listening ({reason}), so an invite \
                             offers no direct hostnames or manual addresses; offer the relays it \
                             serves through"
                        ),
                    ));
                }
            };
            let parse_hostnames = |raw: &[String]| -> std::result::Result<
                Vec<shaman_pairing::HostnameSpec>,
                PairingFailure,
            > {
                raw.iter()
                    .map(|entry| {
                        shaman_pairing::HostnameSpec::parse(entry).map_err(|err| {
                            PairingFailure::new(
                                SessionErrorCode::InvalidInviteWays,
                                format!("invalid hostname `{entry}`: {err}"),
                            )
                        })
                    })
                    .collect()
            };
            let mut persistent_hostnames = parse_hostnames(&request.configured_hostnames)?;
            let mut invite_only_hostnames = parse_hostnames(&request.invite_only_hostnames)?;
            let mut manual_ips = request
                .manual_addresses
                .iter()
                .map(|entry| {
                    shaman_pairing::ManualIpEndpoint::parse(entry, self.direct_address_policy)
                        .map_err(|err| {
                            PairingFailure::new(
                                SessionErrorCode::InvalidInviteWays,
                                format!("invalid direct address `{entry}`: {err}"),
                            )
                        })
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            if advertised_udp.is_none() {
                strip_explicit_udp_from_hostnames(&mut persistent_hostnames);
                strip_explicit_udp_from_hostnames(&mut invite_only_hostnames);
                for ip in &mut manual_ips {
                    ip.ports = shaman_pairing::DirectPorts::tcp_only(ip.ports.tcp);
                }
            }
            let offer = shaman_pairing::StagedOffer::build(&shaman_pairing::StagedOfferInput {
                listener_ports,
                automatic_ips,
                persistent_hostnames,
                omit_automatic_direct: false,
                invite_only_hostnames,
                manual_ips,
                relays,
                wsl_port,
                policy: self.direct_address_policy,
            })
            .map_err(|err| {
                PairingFailure::new(SessionErrorCode::InvalidInviteWays, err.to_string())
            })?;
            let offer = filter_offer_udp_coverage(offer, advertised_udp);
            return self
                .issue_invite_offer(&offer, grant, sharing, &request)
                .await;
        }

        let mut ways = Vec::with_capacity(request.ways.len());
        for way in &request.ways {
            if let Some(offered) = self.offered(way, &listening, &wsl_listening)? {
                ways.push(offered);
            }
        }
        let direct_count = ways
            .iter()
            .filter(|way| matches!(way, Way::Direct(_)))
            .count();
        if direct_count > MAX_DIRECT_ADDRESSES {
            return Err(PairingFailure::new(
                SessionErrorCode::InvalidInviteWays,
                format!(
                    "an invite may offer at most {MAX_DIRECT_ADDRESSES} direct addresses \
                     (requested {direct_count}); bind serving.bindAddress to a specific address \
                     or omit automatic addresses with --no-addresses"
                ),
            ));
        }
        if !ways_are_unique_and_nonempty(&ways) {
            return Err(PairingFailure::new(
                SessionErrorCode::InvalidInviteWays,
                "an Invite needs at least one unique address",
            ));
        }

        let identity = self.identity().await.map_err(identity_failure)?;
        let token = new_token();
        let active_automatic: HashSet<SocketAddr> = self
            .direct_addresses
            .snapshot()
            .active_direct_addresses()
            .into_iter()
            .collect();
        let advertised_udp = self.advertised_udp_listener();
        let mut staged_ways = Vec::with_capacity(ways.len());
        for way in &ways {
            match way {
                Way::Direct(addr) => {
                    // Picker addresses (`request.ways`) are automatic direct
                    // ways (ADR-0119): never reclassify a vanished non-loopback
                    // picker address as manual, or later pairing updates would
                    // fail to prune it. Only explicit `request.manual_addresses`
                    // carry manual provenance in production; loopback addresses
                    // outside the live listener snapshot (single-machine test
                    // harnesses) are preserved as manual only when loopback is
                    // explicitly permitted by policy.
                    let provenance = if addr.ip().is_loopback() && !active_automatic.contains(addr)
                    {
                        shaman_pairing::IpProvenance::Manual
                    } else {
                        shaman_pairing::IpProvenance::Automatic
                    };
                    let is_listener_self = matches!(
                        listening,
                        ListenerState::Open { address } if address == *addr
                    );
                    let udp_port = (active_automatic.contains(addr) || is_listener_self)
                        .then_some(advertised_udp)
                        .flatten()
                        .filter(|open_udp| open_udp.covers_address(addr.ip()))
                        .and_then(OpenUdpListener::port);
                    let ep = shaman_pairing::DirectIpEndpoint::new(
                        *addr,
                        udp_port,
                        provenance,
                        self.direct_address_policy,
                    )
                    .map_err(|err| {
                        PairingFailure::new(SessionErrorCode::InvalidInviteWays, err.to_string())
                    })?;
                    staged_ways.push(shaman_pairing::StagedWay::Direct(
                        shaman_pairing::StagedDirectWay::Ip(ep),
                    ));
                }
                Way::Hostname { host, port } => {
                    let parsed = shaman_pairing::DirectHostname::parse(host).map_err(|err| {
                        PairingFailure::new(SessionErrorCode::InvalidInviteWays, err.to_string())
                    })?;
                    let tcp = std::num::NonZeroU16::new(*port).ok_or_else(|| {
                        PairingFailure::new(
                            SessionErrorCode::InvalidInviteWays,
                            "direct hostname port must be non-zero",
                        )
                    })?;
                    staged_ways.push(shaman_pairing::StagedWay::Direct(
                        shaman_pairing::StagedDirectWay::Hostname(
                            shaman_pairing::DirectHostnameEndpoint {
                                host: parsed,
                                ports: shaman_pairing::DirectPorts::tcp_only(tcp),
                                provenance: shaman_pairing::HostnameProvenance::InviteOnly,
                                follows_listener: false,
                            },
                        ),
                    ));
                }
                Way::Relay(relay) => {
                    staged_ways.push(shaman_pairing::StagedWay::Relay(relay.clone()))
                }
                Way::Wsl { port } => {
                    staged_ways.push(shaman_pairing::StagedWay::Wsl { port: *port });
                }
                Way::Unknown => {}
            }
        }
        let staged_invite = shaman_pairing::invite_v2::StagedInviteV2 {
            serving_pin: identity.fingerprint(),
            token: token.clone(),
            hostname: machine_hostname(),
            ways: staged_ways,
        };
        let invite = encode_invite_for_udp_policy(
            &staged_invite,
            advertised_udp.is_some(),
            self.direct_address_policy,
        )?;
        self.commit_invite(&request, token, invite, &staged_invite.ways, grant, sharing)
            .await
    }

    /// Issues an Invite encoding a validated Phase 1 [`shaman_pairing::StagedOffer`]
    /// (up to 64 IPs, 16 hostnames, 16 Relays, 1 WSL way, TCP-only types `1..=9`,
    /// 32 KiB bound) with `grant`.
    async fn issue_invite_offer(
        &self,
        offer: &shaman_pairing::StagedOffer,
        grant: PeerGrant,
        sharing: InviteSharingPolicy,
        request: &IssueInviteRequest,
    ) -> std::result::Result<(IssuedInvite, PeerGrant), PairingFailure> {
        {
            let mut active = self.active.lock().await;
            if active.is_none() && request.reviewed_invite.is_none() {
                let Some(settings) = self.unstarted().clone() else {
                    return Err(PairingFailure::new(
                        SessionErrorCode::ServingListenerFailed,
                        "Serving is disabled",
                    ));
                };
                if let Err(error) = self.adopt_held(&mut active, settings).await
                    && active.is_none()
                {
                    return Err(identity_failure(error));
                }
            }
        }
        let identity = self.identity().await.map_err(identity_failure)?;
        let token = new_token();
        let staged_invite = shaman_pairing::invite_v2::StagedInviteV2 {
            serving_pin: identity.fingerprint(),
            token: token.clone(),
            hostname: machine_hostname(),
            ways: offer.ways.clone(),
        };
        let invite = encode_invite_for_udp_policy(
            &staged_invite,
            self.advertised_udp_listener().is_some(),
            self.direct_address_policy,
        )?;
        self.commit_invite(request, token, invite, &offer.ways, grant, sharing)
            .await
    }

    async fn commit_invite(
        &self,
        request: &IssueInviteRequest,
        token: InviteToken,
        invite: crate::protocol::InviteText,
        ways: &[shaman_pairing::StagedWay],
        grant: PeerGrant,
        sharing: InviteSharingPolicy,
    ) -> std::result::Result<(IssuedInvite, PeerGrant), PairingFailure> {
        // Hold activation through the ledger write. A concurrent stop or restart
        // requires review again and must never restart serving implicitly.
        let _active = if request.reviewed_invite.is_some() {
            let guard = self.active.lock().await;
            if guard.is_none() {
                return Err(PairingFailure::new(
                    SessionErrorCode::ServingListenerFailed,
                    "Serving changed. Review the invite again.",
                ));
            }
            Some(guard)
        } else {
            None
        };
        let expires_at = tokio::time::Instant::now() + self.invite_ttl;
        let expiry = std::time::SystemTime::now() + self.invite_ttl;
        let projected = shaman_pairing::invite_v2::project_staged_ways(ways);
        let serial = {
            let mut invites = self
                .invites
                .lock()
                .expect("Invite ledger lock is not poisoned");
            self.check_invite_sources(request)?;
            invites.expire_due();
            if let Some(expected) = request.reviewed_invite {
                let standing = invites.standing.borrow();
                let live = if standing.is_standing() {
                    standing.serial
                } else {
                    0
                };
                if !self.is_serving() || live != expected {
                    return Err(PairingFailure::new(
                        SessionErrorCode::InvalidInviteWays,
                        "Serving or the current invite changed. Review before creating an invite.",
                    ));
                }
            }
            for issued in &mut invites.issued {
                if matches!(issued.state, TokenState::Outstanding) && issued.bound_to.is_none() {
                    issued.state = TokenState::Superseded;
                }
            }
            invites.issued.push(IssuedToken {
                token,
                expires_at,
                state: TokenState::Outstanding,
                bound_to: None,
                grant: grant.clone(),
                sharing,
            });
            invites.issuing(
                expires_at,
                Arc::downgrade(&self.invites),
                crate::protocol::LiveInvite {
                    expires_at: expiry,
                    grant: grant.clone(),
                    ways: projected.clone(),
                    network: request.reviewed_network.clone(),
                    configured_hostnames: request.configured_hostnames.clone(),
                    automatic_addresses: request
                        .ways
                        .iter()
                        .filter_map(|w| match w {
                            Way::Direct(a) => Some(*a),
                            _ => None,
                        })
                        .collect(),
                },
            )
        };
        Ok((
            IssuedInvite {
                expires_at: expiry,
                invite,
                serial,
                ways: projected,
                direct: ways
                    .iter()
                    .filter_map(|way| match way {
                        shaman_pairing::StagedWay::Direct(endpoint) => Some(endpoint.clone()),
                        _ => None,
                    })
                    .collect(),
            },
            grant,
        ))
    }

    /// How this Server's latest Invite to be shown stands, moving on as that
    /// changes.
    pub(crate) fn invite_standing(&self) -> watch::Receiver<InviteStanding> {
        self.invites
            .lock()
            .expect("Invite ledger lock is not poisoned")
            .standing
            .subscribe()
    }

    /// `way` as an Invite offers it: a direct way as it is, where the
    /// listener stands open as `listening` says, and a Relay way by its
    /// Relay's address written the one way, where this Server Serves through
    /// that Relay and its Login there is not known to need renewing, so it
    /// waits there to be reached while it is Serving.
    fn offered(
        &self,
        way: &Way,
        listening: &ListenerState,
        wsl_listening: &WslListenerState,
    ) -> std::result::Result<Option<Way>, PairingFailure> {
        match way {
            Way::Direct(address) => match listening {
                ListenerState::Open { .. } => Ok(self
                    .direct_address_policy
                    .normalize_socket_addr(*address)
                    .ok()
                    .map(Way::Direct)),
                ListenerState::Off => Err(PairingFailure::new(
                    SessionErrorCode::InvalidInviteWays,
                    format!(
                        "the Serving listener is off, so an Invite offers none of this \
                         Server's own addresses, {address} among them; offer the Relays it \
                         Serves through, or turn the listener on"
                    ),
                )),
                ListenerState::Failed { reason } => Err(PairingFailure::new(
                    SessionErrorCode::InvalidInviteWays,
                    format!(
                        "the Serving listener is not listening ({reason}), so an Invite offers \
                         none of this Server's own addresses, {address} among them; offer the \
                         Relays it Serves through"
                    ),
                )),
            },
            Way::Hostname { host, port } => match listening {
                ListenerState::Open { .. } => {
                    if *port == 0 || shaman_pairing::DirectHostname::parse(host).is_err() {
                        return Err(PairingFailure::new(
                            SessionErrorCode::InvalidInviteWays,
                            format!("invalid direct hostname `{host}:{port}`"),
                        ));
                    }
                    Ok(Some(Way::Hostname {
                        host: host.clone(),
                        port: *port,
                    }))
                }
                ListenerState::Off => Err(PairingFailure::new(
                    SessionErrorCode::InvalidInviteWays,
                    format!(
                        "the serving listener is off, so an invite offers no direct hostname \
                         ({host}:{port}); offer the relays it serves through, or turn the \
                         listener on"
                    ),
                )),
                ListenerState::Failed { reason } => Err(PairingFailure::new(
                    SessionErrorCode::InvalidInviteWays,
                    format!(
                        "the serving listener is not listening ({reason}), so an invite offers \
                         no direct hostname ({host}:{port}); offer the relays it serves through"
                    ),
                )),
            },
            Way::Wsl { port } => match wsl_listening {
                WslListenerState::Open {
                    port: open_port, ..
                } if *open_port == *port => Ok(Some(Way::Wsl { port: *port })),
                WslListenerState::Open {
                    port: open_port, ..
                } => Err(PairingFailure::new(
                    SessionErrorCode::InvalidInviteWays,
                    format!(
                        "the WSL serving listener is listening on vsock port {open_port}, not \
                         {port}"
                    ),
                )),
                WslListenerState::WaitingForVmId { .. } => Err(PairingFailure::new(
                    SessionErrorCode::InvalidInviteWays,
                    "the WSL serving listener is waiting for a running WSL2 VM, so an invite \
                     cannot offer a WSL way yet",
                )),
                WslListenerState::Failed { reason, .. } => Err(PairingFailure::new(
                    SessionErrorCode::InvalidInviteWays,
                    format!(
                        "the WSL serving listener is not listening ({reason}), so an invite \
                         cannot offer a WSL way"
                    ),
                )),
                WslListenerState::Off => Err(PairingFailure::new(
                    SessionErrorCode::InvalidInviteWays,
                    "WSL serving is off, so an invite cannot offer a WSL way",
                )),
            },
            Way::Relay(relay) => self
                .relays
                .get()
                .and_then(|relays| relays.served_through(relay))
                .map(|relay| Some(Way::Relay(relay)))
                .ok_or_else(|| {
                    PairingFailure::new(
                        SessionErrorCode::InvalidInviteWays,
                        format!(
                            "an Invite offers a Relay only where this Server Serves through it \
                             and is logged in there, and the Relay at {relay} is not one"
                        ),
                    )
                }),
            Way::Unknown => Err(PairingFailure::new(
                SessionErrorCode::InvalidInviteWays,
                "a way of a kind this Server does not know cannot be offered",
            )),
        }
    }

    pub(crate) fn preview_invite(
        &self,
        invite: &str,
    ) -> std::result::Result<InvitePreview, PairingFailure> {
        let invite = parse_invite(invite)?;
        let reaches_here = self.is_enrolled_peer(invite.server_pin);
        Ok(previewed(invite, reaches_here, self.direct_address_policy))
    }

    pub(crate) fn list_peers(&self) -> Vec<Peer> {
        self.peer_listing().list()
    }

    /// The Peers as this Server's own Clients are told of them, to follow.
    pub(crate) fn peer_listing(&self) -> PeerListing {
        PeerListing(self.peers.clone())
    }

    /// Stores when each Peer was last seen, at most once an `interval`, until
    /// it is let go.
    pub(crate) async fn store_peers_seen_every(&self, interval: tokio::time::Duration) {
        self.peers.store_seen_every(interval).await;
    }

    #[cfg(test)]
    pub(crate) fn remove_peer(&self, id: &str) -> std::result::Result<(), PairingFailure> {
        self.remove_reviewed_peer(id, None)
    }

    pub(crate) fn remove_reviewed_peer(
        &self,
        id: &str,
        paired_at: Option<u64>,
    ) -> std::result::Result<(), PairingFailure> {
        self.change_peers_removing(InvalidationReason::PeerRemoved, |peers| {
            let Some(index) = peers.iter().position(|peer| peer.id == id) else {
                return Err(PairingFailure::new(
                    SessionErrorCode::PeerNotFound,
                    "Peer not found",
                ));
            };
            if paired_at.is_some_and(|stamp| stamp != peers[index].paired_at.map_or(0, |at| at.0)) {
                return Err(PairingFailure::new(
                    SessionErrorCode::PeerNotFound,
                    "This peer paired again. Review its access again.",
                ));
            }
            peers.remove(index);
            Ok(())
        })?;
        self.revoke_peers(&[id.to_owned()]);
        Ok(())
    }

    /// Removes every Peer at once, as [`Self::remove_reviewed_peer`] removes one, all of
    /// them or, where it fails, none, and discards whatever Invite stands,
    /// where none is enrolled too: nothing paired before this reaches this
    /// Server after it. Serving goes on as it was.
    #[cfg(test)]
    pub(crate) fn remove_every_peer(&self) -> std::result::Result<PeersRemoved, PairingFailure> {
        self.remove_reviewed_peers(None)
    }

    pub(crate) fn remove_reviewed_peers(
        &self,
        review: Option<&crate::protocol::InboundReview>,
    ) -> std::result::Result<PeersRemoved, PairingFailure> {
        // Held throughout, as an enrollment holds it, so no Invite is redeemed
        // between the Peers going and it being discarded.
        let mut invites = self
            .invites
            .lock()
            .expect("Invite ledger lock is not poisoned");
        let ((removed, peers_changed), withdrawn) =
            self.redeemer.withdraw_offers_with(|remotes, stage| {
                self.peers.change_with_discovery_rotation(
                    &self.discovery_secret,
                    self.current_serving_pin(),
                    InvalidationReason::BulkRemoval,
                    |peers| {
                        if let Some(expected) = review {
                            let listed = peers
                                .iter()
                                .map(|p| p.listed(false, false))
                                .collect::<Vec<_>>();
                            let offers = self.pair_back.project_offers(peers, remotes);
                            if remotes.iter().any(|r| r.uncommitted && r.offer.is_some())
                                || *expected
                                    != crate::protocol::InboundReview::capture(
                                        &listed,
                                        &offers,
                                        &invites.standing.borrow(),
                                    )
                            {
                                return Err(PairingFailure::new(
                                    SessionErrorCode::PeerNotFound,
                                    "Access changed. Review it again before removing anything.",
                                ));
                            }
                        }
                        stage()?;
                        Ok(std::mem::take(peers))
                    },
                )
            })?;
        if peers_changed && withdrawn.is_empty() {
            self.pair_back.offers_changed(&self.redeemer);
        }
        let invite_discarded = self.discard_invites_of(&mut invites);
        drop(invites);
        for id in withdrawn {
            self.pair_back.tell_withdrawal(&self.redeemer, id);
        }
        let ids = removed.into_iter().map(|peer| peer.id).collect::<Vec<_>>();
        self.revoke_peers(&ids);
        Ok(PeersRemoved {
            removed: ids.len(),
            invite_discarded,
        })
    }

    /// Ends what each Peer `ids` names, its record gone, still has here: its
    /// connections are cut, what its Agents own here goes (ADR-0095), and it
    /// leaves a tombstone, so it is told it was removed rather than refused
    /// for a stranger.
    ///
    /// They are removed by now, so a tombstone that cannot be stored fails
    /// nothing. It stands while this Server runs; after that, unless another
    /// change of them has stored it, the Peer is refused for a stranger.
    /// Storing it ahead of the record going would not do: a Peer both enrolled
    /// and with a tombstone is also what a removed key enrolling again leaves
    /// where it is cut short, so a start could not tell which was meant.
    fn revoke_peers(&self, ids: &[String]) {
        let revoked = {
            let revocations = self
                .revocations
                .read()
                .expect("Peer revocation lock is not poisoned");
            ids.iter()
                .filter_map(|id| revocations.get(id).cloned())
                .collect::<Vec<_>>()
        };
        for revocation in revoked {
            revocation.revoke();
        }
        for id in ids {
            self.peers.clear_peer_history(id);
            let _ = self.gone_peers.send(id.clone());
        }
        if let Err(error) = self.persist_revoked_peer_ids() {
            tracing::warn!("could not persist revoked Peer tombstones: {error:#}");
        }
    }

    /// Changes what the Peer `id` may do here as `request` says, whole or not
    /// at all, its Pairing standing: answering the Peer as it then is. It
    /// holds at once — what the Peer follows that it may no longer ask ends,
    /// the remote brokered Subagents it owns here go with
    /// [`PeerCapability::AgentsRemote`] (ADR-0095) or are brought down to a
    /// ceiling lowered (ADR-0107) — and the Peer is told.
    pub(crate) fn update_peer(
        &self,
        id: &str,
        request: &UpdatePeerRequest,
    ) -> std::result::Result<Peer, PairingFailure> {
        let (before, after, peer) = self.change_peers(|peers| {
            let Some(peer) = peers.iter_mut().find(|peer| peer.id == id) else {
                return Err(PairingFailure::new(
                    SessionErrorCode::PeerNotFound,
                    "Peer not found",
                ));
            };
            let before = peer.grant();
            if request
                .expected_revision
                .is_some_and(|revision| revision != peer.grant_revision)
            {
                return Err(PairingFailure::new(
                    SessionErrorCode::InvalidCommand,
                    "Access changed. Review the current permissions before saving again.",
                ));
            }
            let after = edited(before.clone(), request)?;
            peer.hold(&after);
            Ok((before, after, self.peers.listed(peer)))
        })?;
        self.grant_replaced(id, &before, &after);
        if before != after {
            let reason = if after.is_paused() {
                crate::protocol::RemoteDiagnosticReason::AccessPaused
            } else {
                crate::protocol::RemoteDiagnosticReason::None
            };
            self.peers.record_incoming_event(
                id,
                crate::protocol::ConnectivityHistoryEvent::incoming(
                    crate::protocol::ConnectivityTransitionKind::AccessChanged,
                )
                .with_reason(reason),
            );
            self.peers.tell_connectivity();
        }
        Ok(peer)
    }

    /// Sets this machine's local network sharing choice for the incoming
    /// directed pairing `id` without touching its Grant or resuming a paused
    /// Peer (Spec #1276 Phase 3, #1291). Persists immediately so offline
    /// withdrawals survive restart, and wakes any connected Peer's
    /// `GET /v1/pairing/updates` stream.
    pub(crate) fn set_peer_network_sharing(
        &self,
        id: &str,
        share: bool,
    ) -> std::result::Result<Peer, PairingFailure> {
        self.change_peers(|peers| {
            let Some(peer) = peers.iter_mut().find(|peer| peer.id == id) else {
                return Err(PairingFailure::new(
                    SessionErrorCode::PeerNotFound,
                    "Peer not found",
                ));
            };
            peer.network_sharing.set_local_share(share);
            Ok(self.peers.listed(peer))
        })
    }

    /// Processes an authenticated `POST /v1/pairing/network-sharing` sync from
    /// enrolled Peer `pin` (including paused Peers), ignoring stale sequence
    /// numbers and persisting any state change immediately.
    fn sync_peer_network_sharing(
        &self,
        pin: Fingerprint,
        request: NetworkSharingSyncRequest,
    ) -> std::result::Result<NetworkSharingSyncResponse, PairingFailure> {
        let id = pin.to_hex();
        self.change_peers(|peers| {
            let Some(peer) = peers.iter_mut().find(|peer| peer.id == id) else {
                return Err(PairingFailure::new(
                    SessionErrorCode::PeerNotFound,
                    "Peer not found",
                ));
            };
            peer.network_sharing
                .apply_remote_choice(request.peer_share, request.peer_seq);
            peer.network_sharing.apply_ack(request.ack_serving_seq);
            Ok(NetworkSharingSyncResponse::from_serving_state(
                &peer.network_sharing,
            ))
        })
    }

    fn note_peer_sharing_support(&self, id: &str, supported: bool) {
        let already = self
            .peers
            .read()
            .iter()
            .find(|peer| peer.id == id)
            .map(|peer| peer.network_sharing.remote_supported);
        if already.is_none() || already == Some(Some(supported)) {
            return;
        }
        let _ = self.change_peers(|peers| {
            if let Some(peer) = peers.iter_mut().find(|peer| peer.id == id) {
                peer.network_sharing.mark_remote_supported(supported);
            }
            Ok(())
        });
    }

    /// Takes that the Peer `id`, holding `before`, holds `after` now: where it
    /// may have Agents act here no longer, what its Agents own here goes as it
    /// does when its Pairing ends (ADR-0095), and where its ceiling is lower
    /// than it was, what they run is brought down to it (ADR-0107). Every act
    /// of its own is already judged by what it holds now.
    fn grant_replaced(&self, id: &str, before: &PeerGrant, after: &PeerGrant) {
        let agents = PeerCapability::AgentsRemote;
        if before.allows(agents) && !after.allows(agents) {
            let _ = self.gone_peers.send(id.to_owned());
        }
        if after.posture_ceiling().level() < before.posture_ceiling().level() {
            let _ = self.lowered_ceilings.send(id.to_owned());
        }
    }

    /// How far each Peer's work may run on its own here, as it stands
    /// whenever it is asked.
    pub(crate) fn posture_ceilings(&self) -> HeldCeilings {
        self.peers.ceilings.clone()
    }

    /// Hears the fingerprint of each Peer whose Posture Ceiling is lowered
    /// from now on.
    pub(crate) fn lowered_ceilings(&self) -> broadcast::Receiver<String> {
        self.lowered_ceilings.subscribe()
    }

    /// The fingerprints of the Peers that may have Agents act here, whose
    /// remote brokered Subagents this Server holds.
    pub(crate) fn peers_with_agents(&self) -> HashSet<String> {
        self.peers
            .read()
            .iter()
            .filter(|peer| peer.grant().allows(PeerCapability::AgentsRemote))
            .map(|peer| peer.id.clone())
            .collect()
    }

    /// Hears the fingerprint of each Peer whose remote brokered Subagents are
    /// to go from now on: its Pairing ended here, revoked or withdrawn, or it
    /// may have Agents act here no longer.
    pub(crate) fn gone_peers(&self) -> broadcast::Receiver<String> {
        self.gone_peers.subscribe()
    }

    /// Drops the calling Peer's own record. Withdrawal is not revocation: the
    /// Peer leaves no tombstone, so its user may pair again with a new Invite.
    fn withdraw_peer(&self, pin: Fingerprint) -> std::result::Result<(), PairingFailure> {
        let id = pin.to_hex();
        self.change_peers_removing(InvalidationReason::PeerWithdrawn, |peers| {
            let Some(index) = peers.iter().position(|peer| peer.id == id) else {
                return Err(PairingFailure::new(
                    SessionErrorCode::PeerNotFound,
                    "Peer not found",
                ));
            };
            peers.remove(index);
            Ok(())
        })?;
        let _ = self.gone_peers.send(id);
        Ok(())
    }

    /// Changes the Peers' records as `change` says, stored whole or not at all
    /// and told to whatever follows the offers on them. Every live write to
    /// `peers.json` goes through [`PeerRecords::change_coordinated`] (via this
    /// method, [`Self::change_peers_removing`], [`Self::enroll`], or
    /// [`Self::clear_peers_for_identity_replacement`]).
    fn change_peers<T>(
        &self,
        change: impl FnOnce(&mut Vec<StoredPeer>) -> std::result::Result<T, PairingFailure>,
    ) -> std::result::Result<T, PairingFailure> {
        let (answer, changed) = self.peers.change(change)?;
        if changed {
            self.pair_back.offers_changed(&self.redeemer);
        }
        Ok(answer)
    }

    /// Like [`Self::change_peers`], coordinating LAN discovery secret stop +
    /// durable invalidation + replacement for membership removals and accepted
    /// withdrawals (ADR-0120, #1173).
    fn change_peers_removing<T>(
        &self,
        reason: InvalidationReason,
        change: impl FnOnce(&mut Vec<StoredPeer>) -> std::result::Result<T, PairingFailure>,
    ) -> std::result::Result<T, PairingFailure> {
        let serving_pin = self.current_serving_pin();
        let (answer, changed) = self.peers.change_with_discovery_rotation(
            &self.discovery_secret,
            serving_pin,
            reason,
            change,
        )?;
        if changed {
            self.pair_back.offers_changed(&self.redeemer);
        }
        Ok(answer)
    }

    fn current_serving_pin(&self) -> Option<Fingerprint> {
        self.identity
            .fingerprint()
            .ok()
            .flatten()
            .and_then(|hex| Fingerprint::from_hex(&hex).ok())
    }

    fn enrolled_peer_pins(&self) -> Vec<Fingerprint> {
        self.peers.read().iter().map(|peer| peer.pin).collect()
    }

    fn reconcile_discovery_identity(&self) {
        let serving_pin = self.current_serving_pin();
        let peer_pins = self.enrolled_peer_pins();
        self.discovery_secret
            .reconcile_after_identity_change(serving_pin, &peer_pins);
    }

    /// Atomically invalidates the serving discovery secret and clears
    /// `peers.json` through [`PeerRecords::change_coordinated`] so no
    /// concurrent secret read or authorization can race with identity
    /// replacement and pending last-seen activity is drained cleanly.
    fn clear_peers_for_identity_replacement(&self) -> Result<Vec<StoredPeer>> {
        let serving_pin = self.current_serving_pin();
        let (cleared, changed) = self
            .peers
            .change_coordinated(
                None,
                || {
                    self.discovery_secret
                        .invalidate_for_identity_replacement(serving_pin)
                        .context("invalidate the serving discovery secret")
                        .map_err(internal_pairing_failure)
                },
                || {},
                |peers| Ok(std::mem::take(peers)),
            )
            .map_err(|failure| anyhow::anyhow!("clear the peers' records: {}", failure.message))?;
        if changed {
            self.pair_back.offers_changed(&self.redeemer);
        }
        Ok(cleared)
    }

    /// Synchronizes peer membership lookup with serving discovery secret
    /// authorization/read and `grant_edits` under `peers.changing`, closing any
    /// TOCTOU window against concurrent removal, withdrawal, or identity
    /// replacement.
    fn enrolled_peer_update_state(
        &self,
        peer_pin: Fingerprint,
    ) -> Option<(
        PeerGrant,
        u64,
        Option<shaman_pairing::discovery::DiscoverySecret>,
        PairingNetworkSharing,
    )> {
        let _changing = self
            .peers
            .changing
            .lock()
            .expect("Peer change lock is not poisoned");
        let (grant, grant_edits, network_sharing) = self.peers.find(peer_pin, |peer| {
            (
                peer.grant(),
                peer.grant_edits,
                PairingNetworkSharing::from_serving_state(&peer.network_sharing),
            )
        })?;
        let secret = self.current_serving_pin().and_then(|serving_pin| {
            self.discovery_secret
                .secret_for_enrolled_peer(peer_pin, serving_pin)
                .map(|(_, secret)| secret)
        });
        Some((grant, grant_edits, secret, network_sharing))
    }

    /// Synchronizes peer membership lookup with serving discovery secret
    /// authorization/read under `peers.changing`, closing any TOCTOU window
    /// against concurrent removal, withdrawal, or identity replacement.
    fn enrolled_peer_grant_and_discovery_secret(
        &self,
        peer_pin: Fingerprint,
    ) -> Option<(
        PeerGrant,
        Option<shaman_pairing::discovery::DiscoverySecret>,
    )> {
        let (grant, _, secret, _) = self.enrolled_peer_update_state(peer_pin)?;
        Some((grant, secret))
    }

    /// Current serving LAN discovery publication state (`Ready` or `Suppressed`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn discovery_publication(&self) -> ServingDiscoveryPublication {
        self.discovery_secret.publication()
    }

    /// Subscribes to serving LAN discovery publication transitions.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn subscribe_discovery_publication(
        &self,
    ) -> watch::Receiver<ServingDiscoveryPublication> {
        self.discovery_secret.subscribe_publication()
    }

    /// Subscribes to serving LAN discovery secret changes for staged updates.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn subscribe_discovery_updates(&self) -> watch::Receiver<u64> {
        self.discovery_secret.subscribe_updates()
    }

    /// Whether an advertiser holding `generation` may publish right now:
    /// requires at least one enrolled Peer and an active matching generation.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn can_publish_discovery(&self, generation: u64) -> bool {
        self.discovery_secret
            .can_publish(generation, self.peer_count() > 0)
    }

    pub(crate) fn subscribe_discovery_enabled(&self) -> watch::Receiver<bool> {
        self.discovery_enabled.subscribe()
    }

    pub(crate) fn direct_addresses_monitor(&self) -> &Arc<DirectAddressMonitor> {
        &self.direct_addresses
    }

    /// Starts live per-interface LAN advertising and independent LAN browsing
    /// (Spec #1168, ADR-0120, #1177). Safe to call once; no-op if already
    /// started.
    pub(crate) async fn start_lan_discovery(&self) {
        let mut slot = self.lan_discovery.lock().await;
        if slot.is_none() {
            *slot = Some(Box::pin(crate::lan_discovery::LiveLanDiscovery::start(self)).await);
        }
    }

    /// Builds the live Phase 1 enrolment response: includes the serving
    /// discovery secret ONLY on successful `Commit` for an enrolled Peer
    /// (including paused grants) when discovery state is active; ALWAYS omits
    /// it on `Prepare` or when discovery is suppressed.
    pub(crate) fn staged_enrollment_response(
        &self,
        phase: EnrollmentPhase,
        peer_pin: Fingerprint,
        hostname: String,
        outcome: EnrollmentOutcome,
    ) -> shaman_pairing::EnrollmentResponse {
        let supports_sharing = self.protocol.version >= shaman_protocol::NETWORK_SHARING_SINCE;
        let supports_review =
            self.protocol.version >= shaman_protocol::PAIRING_SHARING_REVIEW_SINCE;
        match phase {
            EnrollmentPhase::Prepare => shaman_pairing::EnrollmentResponse::prepare_with_sharing(
                hostname,
                self.protocol.version,
                outcome.grant.into(),
                supports_review.then_some(outcome.serving_share),
                outcome.server_retained_identity,
            ),
            EnrollmentPhase::Commit => {
                let secret = self
                    .enrolled_peer_grant_and_discovery_secret(peer_pin)
                    .and_then(|(_, secret)| secret);
                shaman_pairing::EnrollmentResponse::commit_with_sharing(
                    hostname,
                    self.protocol.version,
                    outcome.grant.into(),
                    secret,
                    supports_review.then_some(outcome.serving_share),
                    outcome.server_retained_identity,
                    supports_sharing
                        .then_some(outcome.committed_sharing)
                        .flatten(),
                )
            }
        }
    }

    /// Builds the live Phase 1 authenticated update snapshot for `peer_pin`
    /// (#1177).
    ///
    /// Returns `None` if `peer_pin` is not enrolled. Enrolled Peers — including
    /// paused and relay-only ones — receive the complete snapshot (direct
    /// listener state, configured hostnames, relays, flattened grant, peer's
    /// own pair-back offer only, current serving discovery secret, and
    /// independent transport support).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn staged_pairing_update(
        &self,
        peer_pin: Fingerprint,
    ) -> Option<shaman_pairing::PairingUpdate> {
        pairing_updates::build_pairing_update(self, peer_pin).map(|(update, _)| update)
    }

    /// Updates the staged persistent configured hostnames (`<= 16`, unique)
    /// offered independently of automatic IP scans in staged `PairingUpdate`
    /// snapshots (wired to `serving.hostnames` in #1176 and cutover in #1177).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn set_staged_configured_hostnames(
        &self,
        hostnames: Vec<shaman_pairing::HostnameSpec>,
    ) -> std::result::Result<(), shaman_pairing::StagedOfferError> {
        pairing_updates::validate_configured_hostnames(&hostnames)?;
        self.configured_hostnames.send_if_modified(|current| {
            if *current == hostnames {
                false
            } else {
                *current = hostnames;
                true
            }
        });
        Ok(())
    }

    /// Updates the staged independent transport feature support set advertised
    /// in `PairingUpdate` snapshots (always empty in Phase 1 production;
    /// injectable in tests to exercise independent propagation).
    pub(crate) fn set_staged_transport_support(&self, support: shaman_pairing::TransportSupport) {
        self.transport_support.send_if_modified(|current| {
            if *current == support {
                false
            } else {
                *current = support;
                true
            }
        });
    }

    #[cfg(test)]
    pub(crate) fn set_discovery_secret_hooks(
        &self,
        write_file: shaman_pairing::DiscoveryFileWriter,
        secret_generator: Option<ServingSecretGenerator>,
    ) {
        self.discovery_secret
            .set_hooks(write_file, secret_generator);
    }

    /// How many Peers are enrolled.
    pub(crate) fn peer_count(&self) -> usize {
        self.peers.read().len()
    }

    /// What moves on with every change to the Peers' records.
    pub(crate) fn peer_changes(&self) -> watch::Receiver<u64> {
        self.peers.changes.subscribe()
    }

    /// Holds Serving still while the identity it proves is replaced or let
    /// go of: nothing starts, stops or adopts it meanwhile, nor issues an
    /// Invite, until the pause is resumed or left.
    pub(crate) async fn pause_for_identity(&self) -> IdentityPause {
        IdentityPause {
            active: self.active.clone().lock_owned().await,
            controller: self.clone(),
        }
    }

    /// Reconciles Serving to the effective Settings before an adoption
    /// answers. Serving starting or stopping starts or stops every way this
    /// Server is reached, and starting it begins another stretch of it. The
    /// listener among those ways opens, closes or moves on its own, as the
    /// listener Setting and the address it is asked to listen at say,
    /// leaving the acceptor, the Relays the Server waits at and what they
    /// carry as they are; a listener that cannot open where it is asked to
    /// fails the adoption, leaving the one already listening, if any, where
    /// it is, and Serving going on through the Relays either way. An
    /// unchanged configuration is left alone.
    ///
    /// Serving that cannot start fails the adoption, and the listener reads
    /// as failed for why, where the Server's user sees it; the next adoption
    /// asking for Serving, or the next Invite asked for, tries again.
    pub(crate) async fn adopt(&self, settings: ServingSettings) -> Result<()> {
        let mut active = self.active.lock().await;
        self.adopt_held(&mut active, settings).await
    }

    /// Adopts `settings`, as [`Self::adopt`] does, with `active` held.
    async fn adopt_held(
        &self,
        active: &mut Option<ActiveServing>,
        settings: ServingSettings,
    ) -> Result<()> {
        self.discovery_enabled.send_if_modified(|current| {
            if *current == settings.discovery {
                false
            } else {
                *current = settings.discovery;
                true
            }
        });
        let mut parsed_hostnames = Vec::with_capacity(settings.hostnames.len());
        let mut seen_hostnames = HashSet::with_capacity(settings.hostnames.len());
        for raw in &settings.hostnames {
            match shaman_pairing::HostnameSpec::parse(raw) {
                Ok(spec) => {
                    let key = (spec.host.canonical_ascii().to_owned(), spec.port_mode);
                    if seen_hostnames.insert(key) {
                        parsed_hostnames.push(spec);
                    }
                }
                Err(error) => {
                    tracing::warn!("ignoring invalid serving.hostnames entry `{raw}`: {error}");
                }
            }
        }
        if let Err(error) = self.set_staged_configured_hostnames(parsed_hostnames) {
            tracing::warn!("could not adopt serving.hostnames: {error}");
        }
        if !settings.enabled {
            *self.unstarted() = None;
            self.stop_carrying();
            self.discard_invites();
            stop_active(
                active,
                &self.listening,
                &self.udp_transport_watch(),
                &self.direct_addresses,
                &self.wsl_listening,
                &self.external_connections,
            )
            .await;
            return Ok(());
        }
        if active.is_none() {
            match self.start_serving(settings.clone()).await {
                Ok(started) => {
                    *self.unstarted() = None;
                    *active = Some(started);
                }
                Err(error) => {
                    *self.unstarted() = Some(settings);
                    tell(
                        &self.listening,
                        ListenerState::Failed {
                            reason: error.to_string(),
                        },
                    );
                    return Err(error);
                }
            }
        }
        let running = active.as_mut().expect("Serving was started above");
        running.settings = settings;
        let listener_result = self.adopt_listener(running).await;
        let wsl_result = self.adopt_wsl_listener(running).await;
        listener_result?;
        wsl_result
    }

    /// The Serving Settings Serving could not start under, where it could
    /// not; see `unstarted`.
    fn unstarted(&self) -> std::sync::MutexGuard<'_, Option<ServingSettings>> {
        self.unstarted
            .lock()
            .expect("unstarted Serving lock is not poisoned")
    }

    /// Starts Serving, with no listener yet: the acceptor, taking the
    /// connections the listener and the Relays hand it, and another stretch
    /// of Serving for the Relays to wait in.
    async fn start_serving(&self, settings: ServingSettings) -> Result<ActiveServing> {
        let identity = self.identity().await?;
        let signer = identity.signer.clone();
        self.discovery_secret.reconcile_after_identity_change(
            Some(identity.fingerprint()),
            &self.enrolled_peer_pins(),
        );
        let tls = self.serving_tls(&identity)?;
        // A relay-only server needs no UDP bind. Failure leaves HTTP/2 usable.
        let h3 = match self.start_packet_endpoint(&signer) {
            Ok(handle) => Some(handle),
            Err(error) => {
                tracing::warn!(%error, "could not start HTTP/3 serving");
                None
            }
        };
        let connections = Arc::new(RevocableConnections::default());
        let (dialled, dialled_arrivals) = mpsc::channel(DIALLED_ARRIVALS_QUEUED);
        let (carried, carried_arrivals) = mpsc::channel(CARRIED_ARRIVALS_QUEUED);
        let task = tokio::spawn(serve(
            Box::pin(stream::select(
                dialled_on(dialled_arrivals),
                carried_to(carried_arrivals),
            )),
            tls,
            signer,
            connections.clone(),
            self.clone(),
        ));
        // Serving that starts again after it stopped is another stretch of
        // it; the listener opening, closing or moving within it is not.
        let stretch = {
            let current = *self.serving.borrow();
            ServingStretch {
                serving: true,
                number: current.number + u64::from(!current.serving),
            }
        };
        *self
            .carried
            .lock()
            .expect("carried connection lock is not poisoned") = Some(CarriedTo {
            stretch: stretch.number,
            arrivals: carried,
        });
        self.serving
            .send_if_modified(|serving| std::mem::replace(serving, stretch) != stretch);
        Ok(ActiveServing {
            h3,
            settings,
            listener: None,
            wsl_listener: None,
            dialled,
            task,
            connections,
        })
    }

    /// Opens, closes or moves the listener of `running` Serving to what its
    /// Settings say of it, telling the Server's Clients how it then stands. A
    /// listener moved elsewhere strands the Invites that offered it where it
    /// was, so they are discarded; one closed or opened again leaves them,
    /// since they may offer Relays besides. One that stopped on its own is
    /// opened anew.
    async fn adopt_listener(&self, running: &mut ActiveServing) -> Result<()> {
        let settings = &running.settings;
        if !settings.listener {
            stop_listening(&mut running.listener).await;
            self.direct_addresses.listener_closed();
            self.udp_transport_watch().tell(UdpListenerState::Off);
            tell(&self.listening, ListenerState::Off);
            return Ok(());
        }
        let requested = SocketAddr::new(settings.bind_address, settings.port);
        let requested_udp = settings.udp_port;
        if running
            .listener
            .as_ref()
            .is_some_and(|listening| listening.listens_as(requested))
        {
            let needs_udp_rebind = running
                .listener
                .as_ref()
                .is_some_and(|listening| !listening.udp_matches(requested_udp));
            if needs_udp_rebind {
                let open_tcp = running
                    .listener
                    .as_ref()
                    .expect("listener present")
                    .open_tcp;
                let prev_udp = self.udp_listening.borrow().open_port();
                if let Some(listening) = running.listener.as_mut() {
                    stop_udp_handle(&mut listening.udp_handle).await;
                    let (udp_handle, udp_state) =
                        self.open_udp_for_tcp(open_tcp, requested_udp).await;
                    listening.requested_udp = requested_udp;
                    listening.udp_handle = udp_handle;
                    let next_udp = udp_state.open_port();
                    self.udp_transport_watch().tell(udp_state);
                    if self.advertise_direct_quic() && prev_udp != next_udp {
                        self.discard_invites();
                    }
                }
            }
            let _ = self.direct_addresses.refresh().await;
            return Ok(());
        }
        if running
            .listener
            .as_ref()
            .is_some_and(|listening| listening.task.is_finished())
        {
            stop_listening(&mut running.listener).await;
            self.udp_transport_watch().tell(UdpListenerState::Off);
        }
        let opened = bind_listener(requested)
            .with_context(|| format!("bind Serving listener to {requested}"));
        let (listener, open) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                // One already listening goes on where it is; with none, the
                // listener stands failed, saying why.
                if running.listener.is_none() {
                    self.direct_addresses.listener_closed();
                    self.udp_transport_watch().tell(UdpListenerState::Off);
                    tell(
                        &self.listening,
                        ListenerState::Failed {
                            reason: format!("{error:#}"),
                        },
                    );
                }
                return Err(error);
            }
        };
        let address = open.address;
        if running.listener.is_some() {
            self.discard_invites();
        }
        stop_listening(&mut running.listener).await;
        // Bind UDP AFTER TCP succeeded and AFTER releasing any prior listener's
        // UDP socket so fixed `serving.udpPort` rebinds cleanly without
        // self-conflict. UDP failure leaves TCP open and working.
        let (udp_handle, udp_state) = self.open_udp_for_tcp(open, requested_udp).await;
        let direct_generation = self.direct_addresses.listener_opened(open).await;
        running.listener = Some(ServingListener::open(
            listener,
            requested,
            open,
            requested_udp,
            udp_handle,
            running.dialled.clone(),
            self.listening.clone(),
            self.udp_transport_watch(),
            self.direct_addresses.clone(),
            direct_generation,
        ));
        self.udp_transport_watch().tell(udp_state);
        tell(&self.listening, ListenerState::Open { address });
        tracing::info!(%address, "Serving listener ready");
        Ok(())
    }

    async fn open_udp_for_tcp(
        &self,
        open_tcp: OpenTcpListener,
        requested_udp: ServingUdpPort,
    ) -> (Option<UdpListenerHandle>, UdpListenerState) {
        let (socket, open_udp) = match bind_udp_for_tcp(open_tcp, requested_udp) {
            Ok(bound) => bound,
            Err((requested_port, reason)) => {
                tracing::warn!(
                    tcp_address = %open_tcp.address,
                    requested_port = ?requested_port.map(std::num::NonZeroU16::get),
                    %reason,
                    "Serving UDP bind failed; keeping TCP listener open with no QUIC port"
                );
                return (
                    None,
                    UdpListenerState::Failed {
                        requested_port,
                        reason,
                    },
                );
            }
        };
        let connections = Arc::new(ConnectionRevocation::default());
        let hook = self
            .direct_quic_hook
            .lock()
            .expect("direct QUIC hook lock is not poisoned")
            .clone();
        if let Some(hook) = hook {
            let cut = ServingConnectionCut::single(connections.clone());
            match hook
                .attach_udp(self.transport_seam(), socket, open_udp, cut)
                .await
            {
                Ok(guard) => {
                    tracing::info!(
                        udp_address = %open_udp.address,
                        dual_stack = open_udp.dual_stack,
                        explicit = open_udp.explicit,
                        os_assigned_fallback = open_udp.os_assigned_fallback,
                        "Serving direct UDP listener attached to QUIC hook"
                    );
                    (
                        Some(UdpListenerHandle {
                            open: open_udp,
                            connections,
                            owner: UdpSocketOwner::Hook(guard),
                        }),
                        UdpListenerState::Open(open_udp),
                    )
                }
                Err(error) => {
                    connections.revoke();
                    let reason = format!("direct QUIC hook failed to attach UDP socket: {error:#}");
                    tracing::warn!(%reason, "keeping TCP listener open with no QUIC port");
                    (
                        None,
                        UdpListenerState::Failed {
                            requested_port: requested_udp.fixed(),
                            reason,
                        },
                    )
                }
            }
        } else {
            tracing::info!(
                udp_address = %open_udp.address,
                dual_stack = open_udp.dual_stack,
                explicit = open_udp.explicit,
                os_assigned_fallback = open_udp.os_assigned_fallback,
                "Serving direct UDP listener bound"
            );
            (
                Some(UdpListenerHandle {
                    open: open_udp,
                    connections,
                    owner: UdpSocketOwner::Socket(Some(socket)),
                }),
                UdpListenerState::Open(open_udp),
            )
        }
    }

    /// Reconciles `running`'s host-only WSL listener to channel-local
    /// `wsl-serving.json` state and the current Windows `VmId`.
    async fn adopt_wsl_listener(&self, running: &mut ActiveServing) -> Result<()> {
        let state = self.wsl_serving_state();
        let Some(port) = state.enabled.then_some(state.port).flatten() else {
            stop_wsl_listening(&mut running.wsl_listener).await;
            tell_wsl(&self.wsl_listening, WslListenerState::Off);
            return Ok(());
        };
        let vm_id = self.wsl_transport.current_vm_id();
        if running
            .wsl_listener
            .as_ref()
            .is_some_and(|listening| listening.listens_as(port, vm_id))
        {
            return Ok(());
        }
        // Release any previous listener (e.g. from a stale VmId or stopped task)
        // before attempting to bind the new one.
        let port_changed = running
            .wsl_listener
            .as_ref()
            .is_some_and(|listening| listening.port != port);
        stop_wsl_listening(&mut running.wsl_listener).await;
        if port_changed {
            self.discard_invites();
        }
        match self.wsl_transport.bind(vm_id, port) {
            Ok(listener) => {
                let bound_vm_id = listener.vm_id();
                running.wsl_listener = Some(WslServingListener::open(
                    listener,
                    running.dialled.clone(),
                    self.wsl_listening.clone(),
                ));
                tell_wsl(
                    &self.wsl_listening,
                    WslListenerState::Open {
                        port,
                        vm_id: bound_vm_id,
                    },
                );
                tracing::info!(port, vm_id = ?bound_vm_id, "WSL Serving listener ready");
                Ok(())
            }
            // On Windows when no WSL2 VM is running yet, AF_HYPERV requires an
            // explicit VmId (never wildcard). Wait cleanly for VmId arrival.
            Err(error) if vm_id.is_none() && error.kind() == std::io::ErrorKind::InvalidInput => {
                tell_wsl(
                    &self.wsl_listening,
                    WslListenerState::WaitingForVmId { port },
                );
                tracing::debug!(port, "WSL Serving listener waiting for active WSL2 VmId");
                Ok(())
            }
            Err(error) => {
                let reason = format!("{error:#}");
                tell_wsl(
                    &self.wsl_listening,
                    WslListenerState::Failed {
                        port,
                        reason: reason.clone(),
                    },
                );
                Err(anyhow::Error::new(error)
                    .context(format!("bind WSL serving listener on vsock port {port}")))
            }
        }
    }

    pub(crate) async fn shutdown(&self) {
        if let Some(lan) = self.lan_discovery.lock().await.take() {
            lan.stop().await;
        }
        let mut active = self.active.lock().await;
        *self.unstarted() = None;
        self.stop_carrying();
        self.discard_invites();
        stop_active(
            &mut active,
            &self.listening,
            &self.udp_transport_watch(),
            &self.direct_addresses,
            &self.wsl_listening,
            &self.external_connections,
        )
        .await;
        self.peers.store_seen_at_stop();
        self.redeemer.shutdown().await;
    }

    /// Whether the Server is Serving, and the stretch of Serving it is in,
    /// moving on as either changes.
    pub(crate) fn serving(&self) -> watch::Receiver<ServingStretch> {
        self.serving.subscribe()
    }

    /// Enclosing serving handshake budget (10 seconds by default, injectable
    /// in tests via [`Self::with_handshake_timeout`]).
    pub(crate) fn handshake_timeout(&self) -> tokio::time::Duration {
        self.handshake_timeout
    }

    /// Hands the Serving side's acceptor a connection a Relay carried to this
    /// Server, to be taken as one dialled to its listener is: through the
    /// same TLS 1.3 handshake, pinned Peer keys, enrollment and revocation.
    /// It is dropped unless the Server is still in the stretch of Serving
    /// numbered `stretch`, which the join it carries was taken up in, or
    /// where the acceptor has more waiting on it than it takes.
    #[cfg(test)]
    pub(crate) fn accept_carried(
        &self,
        stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
        stretch: u64,
        relay: &str,
    ) {
        self.accept_carried_with_deadline(stream, stretch, relay, None);
    }

    /// Like [`Self::accept_carried`], carrying an enclosing handshake deadline
    /// started when the Relay `Reach { join }` arrived so carried opening and
    /// the inner TLS handshake share one 10-second serving handshake budget.
    pub(crate) fn accept_carried_with_deadline(
        &self,
        stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
        stretch: u64,
        relay: &str,
        deadline: Option<tokio::time::Instant>,
    ) {
        if deadline.is_some_and(|dl| dl <= tokio::time::Instant::now()) {
            tracing::debug!(
                "a connection a Relay carried had already exhausted its handshake budget"
            );
            return;
        }
        let carried = self
            .carried
            .lock()
            .expect("carried connection lock is not poisoned")
            .as_ref()
            .filter(|carried| carried.stretch == stretch)
            .map(|carried| carried.arrivals.clone());
        let arrival = Arrival {
            stream: Box::new(stream),
            from: ArrivedFrom::Relay(relay.into()),
            closes_with: None,
            deadline,
        };
        if carried.is_none_or(|carried| carried.try_send(arrival).is_err()) {
            tracing::debug!("a connection a Relay carried was dropped untaken");
        }
    }

    /// Stops the Server waiting at its Relays and takes no more connections
    /// they carry, ahead of no longer Serving.
    fn stop_carrying(&self) {
        self.packet_endpoint.lock().unwrap().take();
        *self
            .carried
            .lock()
            .expect("carried connection lock is not poisoned") = None;
        self.serving
            .send_if_modified(|serving| std::mem::replace(&mut serving.serving, false));
    }

    /// This Server's identity key, by which it also proves itself to a
    /// Relay.
    pub(crate) fn identity_key(&self) -> IdentityKey {
        self.identity.clone()
    }

    /// Has this Server reach Serving Servers by Relay ways, and offer in an
    /// Invite the Relays it Serves through, through `relays`: its own, given
    /// once as the Server starts, before it is asked anything.
    pub(crate) fn reach_relays_through(&self, relays: Arc<dyn RelayWays>) {
        self.redeemer.reach_relays_through(relays);
    }

    /// Has this Server tell its Peers that it Serves through the Relays at
    /// `relays`, each written the one way a Relay's address is: those its
    /// user has chosen it Serve through and it has logged in at, a Login
    /// needing renewal withdrawing none, as its Relays say whenever any of
    /// them changes — no more of them than [`MAX_TOLD_RELAYS`](crate::protocol::MAX_TOLD_RELAYS), none longer
    /// than [`MAX_TOLD_RELAY_LEN`](crate::protocol::MAX_TOLD_RELAY_LEN). Each Peer connected is told at once where
    /// they differ from what it was last told.
    pub(crate) fn offer_relays(&self, relays: Vec<String>) {
        self.offered_relays.send_if_modified(|offered| {
            let changed = *offered != relays;
            *offered = relays;
            changed
        });
    }

    async fn identity(&self) -> Result<IdentityMaterial> {
        self.identity.material().await
    }

    /// Returns the shared [`ClientEligibility`] gate used by every Serving
    /// transport (HTTP/2 listeners, carried connections, and transport-agnostic
    /// seams).
    pub(crate) fn client_eligibility(&self) -> Arc<dyn ClientEligibility> {
        Arc::new(ServingClientEligibility {
            peers: self.peers.records.clone(),
            invites: self.invites.clone(),
            revocations: self.revocations.clone(),
        })
    }

    /// Builds the shared Pairing Axum/Tower [`Router`] served over every
    /// authenticated Peer connection.
    fn pairing_router(&self) -> Router {
        let protocol = self.protocol;
        let state = ServingState {
            controller: self.clone(),
            hostname: machine_hostname(),
            protocol,
        };
        let (app, _) = listener_routes().into_parts();
        app
            // Every answer states the version this Server speaks, so a Peer
            // judges it against its own floor whatever it asked.
            .layer(axum::middleware::map_response(
                move |mut response: Response| async move {
                    response
                        .headers_mut()
                        .insert(PAIRING_PROTOCOL_HEADER, protocol.header_value());
                    response
                },
            ))
            .with_state(state)
    }

    /// Has `connection`, by the key whose fingerprint is `peer_id`, answer to
    /// that key's revocation: at once, where the key is enrolled or has
    /// withdrawn, or else from the key's next enrollment.
    fn answer_to_peer(&self, peer_id: String, connection: &Arc<ConnectionRevocation>) {
        answer_to_peer_maps(
            &self.revocations,
            &self.awaiting_revocation,
            peer_id,
            connection,
        );
    }

    /// Returns a transport-agnostic seam exposing the exact shared Pairing
    /// router, peer eligibility, identity signer, and revocation lifecycle.
    pub(crate) fn transport_seam(&self) -> ServingTransportSeam {
        ServingTransportSeam {
            controller: self.clone(),
        }
    }

    /// The post-quantum mutual TLS 1.3 configuration the Serving side runs
    /// over each connection it accepts, proving `identity`.
    fn serving_tls(&self, identity: &IdentityMaterial) -> Result<ServingTls> {
        let eligibility = self.client_eligibility();
        let listener = pq_server_config(
            &identity.signer,
            eligibility.clone(),
            vec![MULTIPLEXED.to_vec(), b"http/1.1".to_vec()],
            false,
        )
        .context("configure Serving PQ TLS listener")?;
        let carried = pq_server_config(
            &identity.signer,
            eligibility,
            vec![MULTIPLEXED.to_vec()],
            true,
        )
        .context("configure Serving PQ TLS carried acceptor")?;
        Ok(ServingTls {
            listener: TlsAcceptor::from(listener.config),
            carried_config: carried.config,
        })
    }

    /// Makes the revocations those of the Peers enrolled now, each live,
    /// and of `tombstones`, each revoked, as the Server starts with them.
    fn restore_revocations(&self, tombstones: &[String]) {
        let mut revocations = self
            .peers
            .read()
            .iter()
            .map(|peer| (peer.id.clone(), Arc::new(ConnectionRevocation::default())))
            .collect::<HashMap<_, _>>();
        for id in tombstones {
            let revocation = Arc::new(ConnectionRevocation::default());
            revocation.revoke();
            revocations.insert(id.clone(), revocation);
        }
        *self
            .revocations
            .write()
            .expect("Peer revocation lock is not poisoned") = revocations;
    }

    fn persist_revoked_peer_ids(&self) -> Result<()> {
        let revoked = self
            .revocations
            .read()
            .expect("Peer revocation lock is not poisoned")
            .iter()
            .filter(|(_, revocation)| revocation.revoked.load(Ordering::Acquire))
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        write_private_json(&self.data_dir.join(REVOKED_PEERS_FILE), &revoked)
    }

    pub(crate) fn is_enrolled_peer(&self, pin: Fingerprint) -> bool {
        self.enrolled_peer(pin).is_some()
    }

    /// The Peer enrolled with `pin`, as [`PeerRecords::enrolled`] says.
    fn enrolled_peer(&self, pin: Fingerprint) -> Option<ForwardedPeer> {
        self.peers.enrolled(pin)
    }

    /// Refuses what the Peer `id` asks, carrying `headers`, before doing any
    /// of it, where the two are too far apart to speak: the Peer stating a
    /// version older than this Server still speaks with, or none, which notes
    /// it behind as the Peers are listed until it next asks as one this
    /// Server speaks with; or this Server older than the floor the Peer
    /// states. Its Pairing stands either way, so updating the side behind
    /// heals the Pairing, and it was heard from.
    fn peer_speaks(
        &self,
        id: &str,
        headers: &HeaderMap,
    ) -> std::result::Result<(), PairingFailure> {
        self.peers.note_seen(id);
        let judged = self.protocol.judge_peer(headers);
        self.peers.note_behind(id, judged == Err(Behind::Peer));
        if judged.is_ok()
            && let Some(stated) = shaman_pairing::stated_version(headers)
        {
            self.note_peer_sharing_support(id, stated >= crate::protocol::NETWORK_SHARING_SINCE);
        }
        judged.map_err(Behind::refusal)
    }

    /// Who performs the act a request to this Server's own Session API asks
    /// for, where it names anyone: a Sidekick on a Peer, as the Serving
    /// listener named it on carrying the Peer's request here. A request
    /// naming an author the listener did not set — a Client's, whatever it
    /// claims — is refused, since a Client acts as the user.
    pub(crate) fn forwarded_author(
        &self,
        headers: &HeaderMap,
    ) -> std::result::Result<Option<Author>, ForgedAuthor> {
        let Some(named) = headers.get(AUTHOR_HEADER) else {
            return Ok(None);
        };
        if !self.proven(headers) {
            return Err(ForgedAuthor);
        }
        read_author_header(named).map(Some).ok_or(ForgedAuthor)
    }

    /// The Peer a request to this Server's own Session API was carried here
    /// for, where one was: named by the Serving listener as it carried the
    /// Peer's request, and proven so. A request naming a Peer the listener did
    /// not name is refused, as one forging its author is; one naming none is
    /// a local Client's.
    pub(crate) fn forwarded_peer(
        &self,
        headers: &HeaderMap,
    ) -> std::result::Result<Option<ForwardedPeer>, ForgedAuthor> {
        let Some(named) = headers.get(FORWARDED_PEER_HEADER) else {
            return Ok(None);
        };
        if !self.proven(headers) {
            return Err(ForgedAuthor);
        }
        ForwardedPeer::read(named).map(Some).ok_or(ForgedAuthor)
    }

    /// Names `peer` in `headers` as the Peer asking, as the Serving listener
    /// does of every request it carries to this Server's own API, proven so
    /// for [`Self::forwarded_peer`] to believe.
    pub(crate) fn vouch_for(&self, peer: &ForwardedPeer, headers: &mut HeaderMap) {
        headers.insert(FORWARDED_PEER_HEADER, peer.header());
        headers.insert(
            FORWARDED_AUTHOR_PROOF_HEADER,
            header::HeaderValue::from_str(&self.forwarded_author_proof)
                .expect("a base64 proof is a valid header value"),
        );
    }

    /// Whether `headers` carry the proof only the Serving listener sets.
    fn proven(&self, headers: &HeaderMap) -> bool {
        headers
            .get(FORWARDED_AUTHOR_PROOF_HEADER)
            .is_some_and(|proof| {
                bool::from(
                    proof
                        .as_bytes()
                        .ct_eq(self.forwarded_author_proof.as_bytes()),
                )
            })
    }

    /// End only the ordinary invite the user saw. Pair-back tokens stand independently.
    pub(crate) fn end_invite(&self, serial: u64) -> bool {
        let mut ledger = self
            .invites
            .lock()
            .expect("Invite ledger lock is not poisoned");
        ledger.expire_due();
        let current = ledger.standing.borrow().serial;
        if current != serial || !ledger.ended(InviteState::Discarded) {
            return false;
        }
        ledger.issued.retain(|issued| issued.bound_to.is_some());
        true
    }

    fn discard_invites(&self) {
        let mut invites = self
            .invites
            .lock()
            .expect("Invite ledger lock is not poisoned");
        self.discard_invites_of(&mut invites);
    }

    /// Discards every Invite `invites` holds, answering whether the latest
    /// could still be redeemed.
    fn discard_invites_of(&self, invites: &mut InviteLedger) -> bool {
        invites.issued.clear();
        invites.standing.send_modify(|s| s.bound.clear());
        invites.ended(InviteState::Discarded)
    }

    #[cfg(test)]
    pub(crate) fn enroll_test_peer_pin(&self, pin: Fingerprint, token: InviteToken, name: &str) {
        self.enroll(
            EnrollmentRequest {
                protocol_version: self.protocol.version,
                hostname: Some(name.to_owned()),
                phase: EnrollmentPhase::Commit,
                offer: None,
                network_sharing: None,
                network_sharing_seq: None,
                acked_serving_share: None,
                offer_network_read: None,
                offer_network_sharing: None,
                network_sharing_reviewed: false,
                retained_identity: false,
            },
            pin,
            None,
            Some(token),
            false,
        )
        .unwrap_or_else(|e| panic!("enroll test peer: {}", e.message));
    }

    fn enroll(
        &self,
        request: EnrollmentRequest,
        pin: Fingerprint,
        peer_identity: Option<CanonicalIdentity>,
        enrollment_token: Option<InviteToken>,
        arrived_via_wsl: bool,
    ) -> std::result::Result<EnrollmentOutcome, PairingFailure> {
        if !self.protocol.speaks_with(request.protocol_version) {
            return Err(Behind::Peer.pairing_refused());
        }
        let Some(token) = enrollment_token else {
            return Err(PairingFailure::new(
                SessionErrorCode::InviteSpent,
                "Invite token is missing from client authentication",
            ));
        };
        let supports_review =
            request.protocol_version >= crate::protocol::PAIRING_SHARING_REVIEW_SINCE;
        // A Remote of this very pin already reaches back, so no offer is held.
        let offer = request
            .offer
            .filter(|_| !self.redeemer.holds_remote_of(pin))
            .map(|id| {
                if supports_review
                    && let (Some(proposed_read), Some(peer_share)) =
                        (request.offer_network_read, request.offer_network_sharing)
                {
                    StoredHeldOffer::taken_reviewed(id, proposed_read, peer_share)
                } else {
                    StoredHeldOffer::taken(id)
                }
            });
        let mut invites = self
            .invites
            .lock()
            .expect("Invite ledger lock is not poisoned");
        // A pin a token is not bound to is told what any unknown token is, and
        // changes nothing of it: only the pin it names can spend it.
        let Some(issued) = invites
            .issued
            .iter_mut()
            .find(|issued| issued.token == token && issued.admits(pin))
        else {
            return Err(PairingFailure::new(
                SessionErrorCode::InviteSpent,
                "Invite token is unknown or already discarded",
            ));
        };
        match issued.state {
            TokenState::Superseded => {
                return Err(PairingFailure::new(
                    SessionErrorCode::InviteSuperseded,
                    "Invite was superseded by a newer Invite",
                ));
            }
            TokenState::Spent { .. } => {
                return Err(PairingFailure::new(
                    SessionErrorCode::InviteSpent,
                    "Invite has already been spent",
                ));
            }
            TokenState::Outstanding if tokio::time::Instant::now() >= issued.expires_at => {
                return Err(PairingFailure::new(
                    SessionErrorCode::InviteExpired,
                    "Invite has expired",
                ));
            }
            TokenState::Outstanding => {}
        }

        let id = pin.to_hex();
        if matches!(request.phase, EnrollmentPhase::Prepare) {
            let held_before = self.peers.read().iter().find(|peer| peer.id == id).cloned();
            let server_retained_identity = held_before.is_some();
            let (effective_grant, effective_sharing) = resolve_enrollment_policy(
                issued,
                held_before.as_ref(),
                request.protocol_version,
                request.network_sharing_reviewed,
                request.retained_identity,
            );
            return Ok(EnrollmentOutcome {
                grant: effective_grant,
                serving_share: effective_sharing.local_share,
                server_retained_identity,
                committed_sharing: None,
            });
        }

        let issued_snapshot = (issued.grant.clone(), issued.sharing);
        let identity_details = peer_identity.as_ref().map(saved_identity_details);
        let now = SessionTimestamp::now();
        let serving_pin = self.current_serving_pin();
        let (
            (paired, held_before, server_retained_identity, committed_grant, committed_sharing),
            changed,
        ) = self.peers.change_coordinated(
            None,
            || Ok(()),
            || {
                if let Some(serving_pin) = serving_pin {
                    let _ = self
                        .discovery_secret
                        .secret_for_enrolled_peer(pin, serving_pin);
                }
            },
            |peers| {
                let others = peers
                    .iter()
                    .filter(|peer| peer.id != id)
                    .map(StoredPeer::name)
                    .collect::<Vec<_>>();
                let name = peer_name(
                    request.hostname.as_deref(),
                    &id,
                    others.iter().map(String::as_str),
                );
                let held_before = peers.iter().find(|peer| peer.id == id).cloned();
                let server_retained_identity = held_before.is_some();
                let (grant, mut network_sharing) = resolve_enrollment_policy_parts(
                    &issued_snapshot.0,
                    issued_snapshot.1,
                    held_before.as_ref(),
                    request.protocol_version,
                    request.network_sharing_reviewed,
                    request.retained_identity,
                );
                if let Some(peer_share) = request.network_sharing
                    && ((supports_review && request.network_sharing_reviewed)
                        || (!peer_share
                            && request.protocol_version >= shaman_protocol::NETWORK_SHARING_SINCE))
                {
                    let peer_seq =
                        request
                            .network_sharing_seq
                            .unwrap_or(if peer_share { 1 } else { 0 });
                    network_sharing.apply_remote_choice(peer_share, peer_seq);
                    if supports_review
                        && request.network_sharing_reviewed
                        && request.acked_serving_share == Some(network_sharing.local_share)
                    {
                        network_sharing.apply_ack(network_sharing.local_seq);
                    }
                }
                let committed_sharing = network_sharing.clone();
                let enrolled = StoredPeer {
                    id: id.clone(),
                    pin,
                    name,
                    offer,
                    arrived_via_wsl,
                    capabilities: grant.capabilities().to_vec(),
                    posture_ceiling: grant.posture_ceiling(),
                    paired_at: Some(now),
                    last_seen_at: Some(now),
                    identity: identity_details,
                    network_sharing,
                    saved_grant: None,
                    grant_revision: crate::serving::new_grant_revision(),
                    grant_edits: held_before.as_ref().map_or(0, |peer| peer.grant_edits + 1),
                };
                let paired = enrolled.listed(false, self.peers.is_connected(&id));
                match peers.iter_mut().find(|peer| peer.id == id) {
                    Some(existing) => *existing = enrolled,
                    None => peers.push(enrolled),
                }
                Ok((
                    paired,
                    held_before.map(|peer| peer.grant()),
                    server_retained_identity,
                    grant,
                    committed_sharing,
                ))
            },
        )?;
        if changed {
            self.pair_back.offers_changed(&self.redeemer);
        }
        if arrived_via_wsl {
            self.wsl_peers
                .lock()
                .expect("WSL peers lock is not poisoned")
                .insert(pin);
        }
        if let Some(held_before) = held_before {
            self.grant_replaced(&id, &held_before, &committed_grant);
        }
        // It enrolled speaking with this Server, so it is behind no longer.
        self.peers.note_behind(&id, false);
        let mut revocations = self
            .revocations
            .write()
            .expect("Peer revocation lock is not poisoned");
        let revocation = match revocations
            .get(&id)
            .filter(|revocation| revocation.is_live())
        {
            Some(revocation) => revocation.clone(),
            None => {
                let fresh = Arc::new(ConnectionRevocation::default());
                revocations.insert(id.clone(), fresh.clone());
                fresh
            }
        };
        let awaiting = self
            .awaiting_revocation
            .lock()
            .expect("awaiting revocation lock is not poisoned")
            .remove(&id);
        for connection in awaiting.into_iter().flatten().filter_map(|c| c.upgrade()) {
            revocation.revokes_with_it(&connection);
        }
        drop(revocations);
        if let Err(error) = self.persist_revoked_peer_ids() {
            tracing::warn!("could not persist revoked Peer tombstones: {error:#}");
        }
        issued.state = TokenState::Spent { by: pin };
        if issued.bound_to.is_none() {
            invites.redeemed(paired);
        } else {
            invites
                .standing
                .send_modify(|s| s.bound.retain(|invite| invite.fingerprint != pin.to_hex()));
            invites.notify_changed();
        }
        Ok(EnrollmentOutcome {
            grant: committed_grant,
            serving_share: committed_sharing.local_share,
            server_retained_identity,
            committed_sharing: Some(shaman_pairing::PairingNetworkSharing::from_serving_state(
                &committed_sharing,
            )),
        })
    }
}

/// Resolves the actual effective [`PeerGrant`] and serving-side
/// [`NetworkSharingState`] for an enrollment (`Prepare` or `Commit`),
/// enforcing mixed-release privacy, explicit redeemer review (unreviewed
/// creation stays private even on v162), and the narrow retained-identity
/// exception in both one-sided and two-sided retained cases (including keeping
/// paused peers from gaining network access from invite defaults; #1274, #1292).
fn resolve_enrollment_policy(
    issued: &IssuedToken,
    held_before: Option<&StoredPeer>,
    peer_protocol_version: u32,
    redeemer_reviewed: bool,
    redeemer_retained_identity: bool,
) -> (PeerGrant, crate::protocol::NetworkSharingState) {
    resolve_enrollment_policy_parts(
        &issued.grant,
        issued.sharing,
        held_before,
        peer_protocol_version,
        redeemer_reviewed,
        redeemer_retained_identity,
    )
}

fn resolve_enrollment_policy_parts(
    issued_grant: &PeerGrant,
    policy: InviteSharingPolicy,
    held_before: Option<&StoredPeer>,
    peer_protocol_version: u32,
    redeemer_reviewed: bool,
    redeemer_retained_identity: bool,
) -> (PeerGrant, crate::protocol::NetworkSharingState) {
    let supports_review = peer_protocol_version >= crate::protocol::PAIRING_SHARING_REVIEW_SINCE;
    let supports_sharing = peer_protocol_version >= crate::protocol::NETWORK_SHARING_SINCE;
    let both_reviewed = supports_review && policy.reviewed && redeemer_reviewed;

    let effective_grant = if issued_grant.is_paused() {
        issued_grant.clone()
    } else {
        let mut caps: Vec<PeerCapability> = issued_grant
            .capabilities()
            .iter()
            .copied()
            .filter(|cap| *cap != PeerCapability::NetworkRead)
            .collect();
        let allow_network_read = if let Some(existing) = held_before {
            let existing_reads = existing.grant().reads_network();
            if policy.network_read_explicit {
                let desired = issued_grant.reads_network();
                if desired && !existing_reads && !both_reviewed {
                    false
                } else {
                    desired
                }
            } else {
                existing_reads
            }
        } else if redeemer_retained_identity {
            // One-sided retained identity on the redeeming side: missing server
            // choice stays private unless explicitly changed in review.
            policy.network_read_explicit && both_reviewed && issued_grant.reads_network()
        } else {
            // Fresh pairing: require explicit review on BOTH sides so
            // unreviewed redemptions stay private even on v162 (#1292).
            both_reviewed && issued_grant.reads_network()
        };
        if allow_network_read {
            caps.push(PeerCapability::NetworkRead);
        }
        PeerGrant::new(caps, issued_grant.posture_ceiling())
    };

    let mut sharing = if let Some(existing) = held_before {
        if policy.network_sharing_explicit {
            let desired = policy.local_share.unwrap_or(false);
            if desired && !existing.network_sharing.local_share && !both_reviewed {
                existing.network_sharing.retain_local_for_reenrollment()
            } else {
                existing.network_sharing.for_reenrollment(Some(desired))
            }
        } else {
            existing.network_sharing.retain_local_for_reenrollment()
        }
    } else if redeemer_retained_identity {
        // One-sided retained identity on the redeeming side: missing server
        // sharing choice stays private unless explicitly changed in review.
        if policy.network_sharing_explicit && both_reviewed {
            let desired = policy.local_share.unwrap_or(false);
            crate::protocol::NetworkSharingState::default().for_reenrollment(Some(desired))
        } else {
            crate::protocol::NetworkSharingState::default()
        }
    } else if both_reviewed {
        let desired = policy.local_share.unwrap_or(false);
        crate::protocol::NetworkSharingState::default().for_reenrollment(Some(desired))
    } else {
        crate::protocol::NetworkSharingState::default()
    };
    if !supports_sharing {
        sharing.mark_remote_supported(false);
    }

    (effective_grant, sharing)
}

/// The Grant `held` becomes where `asked` says otherwise of it, refused where
/// that names what this Server does not know: a Grant is never given for less,
/// or more, than was asked.
fn granted(held: PeerGrant, asked: &StatedGrant) -> std::result::Result<PeerGrant, PairingFailure> {
    let unknown = |what: &str| {
        PairingFailure::new(
            SessionErrorCode::InvalidCommand,
            format!("This server knows no such {what}, so nothing was changed"),
        )
    };
    let capabilities = asked.capabilities.as_deref().unwrap_or(held.capabilities());
    if capabilities.contains(&PeerCapability::Unknown) {
        return Err(unknown("capability"));
    }
    let posture_ceiling = asked.posture_ceiling.unwrap_or(held.posture_ceiling());
    if posture_ceiling == PostureCeiling::Unknown {
        return Err(unknown("posture ceiling"));
    }
    Ok(PeerGrant::new(
        capabilities.iter().copied(),
        posture_ceiling,
    ))
}

/// The Grant `held` becomes by `request`, refused where [`granted`] refuses
/// what it names, and where it names nothing or contradicts itself.
fn edited(
    held: PeerGrant,
    request: &UpdatePeerRequest,
) -> std::result::Result<PeerGrant, PairingFailure> {
    let refused = |why: &str| {
        Err(PairingFailure::new(
            SessionErrorCode::InvalidCommand,
            format!("{why}, so nothing was changed"),
        ))
    };
    if request.grant.capabilities.is_none()
        && request.grant.posture_ceiling.is_none()
        && request.add_capabilities.is_empty()
        && request.remove_capabilities.is_empty()
    {
        return refused("The request names no capability and no posture ceiling");
    }
    let (added, removed) = (&request.add_capabilities, &request.remove_capabilities);
    let after = if added.is_empty() && removed.is_empty() {
        granted(held.clone(), &request.grant)?
    } else {
        if request.grant.capabilities.is_some() {
            return refused("Capabilities are either given whole, or added and removed");
        }
        if added.iter().any(|capability| removed.contains(capability)) {
            return refused("The request both adds and removes one capability");
        }
        if removed.contains(&PeerCapability::Unknown) {
            return refused("This server knows no such capability");
        }
        let capabilities = held
            .capabilities()
            .iter()
            .chain(added)
            .filter(|capability| !removed.contains(capability))
            .copied()
            .collect();
        let asked = StatedGrant {
            capabilities: Some(capabilities),
            posture_ceiling: request.grant.posture_ceiling,
        };
        granted(held.clone(), &asked)?
    };
    if held.is_paused() && after.capabilities() == [PeerCapability::NetworkRead] {
        return refused(
            "This peer is paused; resume its access before granting network read access",
        );
    }
    Ok(after)
}

fn saved_identity_details(identity: &CanonicalIdentity) -> SavedIdentityDetails {
    let strategy = match identity.strategy() {
        IdentityStrategy::Hardware => IdentityStrategyTag::Hardware,
        IdentityStrategy::Hybrid => IdentityStrategyTag::Hybrid,
        IdentityStrategy::Software => IdentityStrategyTag::Software,
    };
    let algorithm = match identity.algorithm() {
        IdentityAlgorithm::MlDsa87 => IdentityAlgorithmTag::MlDsa87,
        IdentityAlgorithm::MlDsa65 => IdentityAlgorithmTag::MlDsa65,
        IdentityAlgorithm::MlDsa65EcdsaP256Sha512 => IdentityAlgorithmTag::MlDsa65EcdsaP256Sha512,
    };
    SavedIdentityDetails {
        strategy,
        algorithm,
        unknown_attempt: false,
    }
}

/// What a reader is shown of `invite`, however it reached them, before trusting
/// it. Its hostname is whatever its issuer wrote, and what could only mislead
/// is taken out of it; where nothing is left it goes by its fingerprint, as a
/// machine a Relay lists does.
fn previewed(
    invite: ParsedInvite,
    reaches_here: bool,
    policy: DirectAddressPolicy,
) -> InvitePreview {
    let fingerprint = invite.server_pin.to_hex();
    let hostname = shown(&invite.hostname, MAX_PEER_NAME_CHARS);
    InvitePreview {
        hostname: if hostname.is_empty() {
            format!("machine {}", short_fingerprint(&fingerprint))
        } else {
            hostname
        },
        fingerprint,
        reaches_here,
        ways: policy.sanitize_ways(&invite.ways),
    }
}

/// Binds the Serving listener. An IPv6 bind clears `IPV6_V6ONLY` first so the
/// default `::` accepts IPv4 dialers too: Linux and macOS leave the flag off,
/// but Windows sets it, which would strand every IPv4 address an Invite
/// offers.
fn bind_listener(requested: SocketAddr) -> Result<(TcpListener, OpenTcpListener)> {
    let domain = match requested {
        SocketAddr::V4(_) => socket2::Domain::IPV4,
        SocketAddr::V6(_) => socket2::Domain::IPV6,
    };
    let socket = socket2::Socket::new(domain, socket2::Type::STREAM, Some(socket2::Protocol::TCP))
        .context("open Serving socket")?;
    let mut dual_stack = false;
    if requested.is_ipv6() {
        socket
            .set_only_v6(false)
            .context("open the Serving socket to both stacks")?;
        dual_stack = !socket.only_v6().unwrap_or(false);
    }
    // Unix rebinds race the previous listener's TIME_WAIT; Windows reuse has
    // different semantics, and its default already allows the rebind.
    #[cfg(unix)]
    socket
        .set_reuse_address(true)
        .context("allow Serving listener rebinds")?;
    socket
        .bind(&requested.into())
        .context("bind Serving socket")?;
    socket.listen(1024).context("listen on Serving socket")?;
    socket
        .set_nonblocking(true)
        .context("prepare Serving socket for the async runtime")?;
    let listener = TcpListener::from_std(socket.into())
        .context("adopt Serving socket into the async runtime")?;
    let address = listener
        .local_addr()
        .context("read bound Serving address")?;
    Ok((
        listener,
        OpenTcpListener {
            address,
            dual_stack,
        },
    ))
}

/// Binds one UDP socket at `requested` matching the TCP listener's dual-stack
/// mode. `SO_REUSEADDR` / `SO_REUSEPORT` are deliberately NOT set so occupied
/// ports fail cleanly (allowing automatic fallback to OS-assigned ports and
/// explicit `serving.udpPort` failure diagnostics without silent hijacking).
///
/// At one IPv6 address it takes that address alone: no IPv4 dialer reaches it,
/// and Windows refuses there the IPv4 options QUIC sets on a dual-stack socket.
/// The wildcard and IPv4-mapped addresses are what IPv4 dialers do reach.
fn bind_one_udp(requested: SocketAddr, dual_stack: bool) -> Result<(std::net::UdpSocket, bool)> {
    let domain = match requested {
        SocketAddr::V4(_) => socket2::Domain::IPV4,
        SocketAddr::V6(_) => socket2::Domain::IPV6,
    };
    let socket = socket2::Socket::new(domain, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))
        .context("open Serving UDP socket")?;
    let reached_over_ipv4 = match requested.ip() {
        std::net::IpAddr::V4(_) => false,
        std::net::IpAddr::V6(ip) => ip.is_unspecified() || ip.to_ipv4_mapped().is_some(),
    };
    let dual_stack = dual_stack && reached_over_ipv4;
    let mut actual_dual_stack = false;
    if requested.is_ipv6() {
        socket
            .set_only_v6(!dual_stack)
            .context("configure Serving UDP IPv6 stack mode")?;
        actual_dual_stack = !socket.only_v6().unwrap_or(!dual_stack);
    }
    socket
        .bind(&requested.into())
        .with_context(|| format!("bind Serving UDP socket to {requested}"))?;
    socket
        .set_nonblocking(true)
        .context("prepare Serving UDP socket for the async runtime")?;
    Ok((socket.into(), actual_dual_stack))
}

/// Binds the Serving direct UDP listener alongside an already-bound TCP
/// listener (ADR-0121, ADR-0124, #1189).
///
/// - `ServingUdpPort::Auto`: tries the bound TCP port first, then an
///   OS-assigned port (`0`) on the same address and covered families.
/// - `ServingUdpPort::Fixed(port)`: tries ONLY `port`, with no alternate on
///   failure.
fn bind_udp_for_tcp(
    open_tcp: OpenTcpListener,
    setting: ServingUdpPort,
) -> std::result::Result<
    (std::net::UdpSocket, OpenUdpListener),
    (Option<std::num::NonZeroU16>, String),
> {
    let open_bound = |socket: std::net::UdpSocket,
                      dual_stack: bool,
                      explicit: bool,
                      os_assigned_fallback: bool,
                      requested_port: Option<std::num::NonZeroU16>| {
        let address = socket.local_addr().map_err(|err| {
            (
                requested_port,
                format!("read bound Serving UDP address: {err}"),
            )
        })?;
        Ok((
            socket,
            OpenUdpListener {
                address,
                dual_stack,
                explicit,
                os_assigned_fallback,
            },
        ))
    };

    let bind_ip = open_tcp.address.ip();
    match setting {
        ServingUdpPort::Fixed(fixed_port) => {
            let requested = SocketAddr::new(bind_ip, fixed_port.get());
            match bind_one_udp(requested, open_tcp.dual_stack) {
                Ok((socket, dual_stack)) => {
                    open_bound(socket, dual_stack, true, false, Some(fixed_port))
                }
                Err(error) => Err((
                    Some(fixed_port),
                    format!("could not bind fixed serving.udpPort {fixed_port}: {error:#}"),
                )),
            }
        }
        ServingUdpPort::Auto => {
            let same_port = SocketAddr::new(bind_ip, open_tcp.address.port());
            match bind_one_udp(same_port, open_tcp.dual_stack) {
                Ok((socket, dual_stack)) => open_bound(socket, dual_stack, false, false, None),
                Err(same_port_err) => {
                    let os_assigned = SocketAddr::new(bind_ip, 0);
                    match bind_one_udp(os_assigned, open_tcp.dual_stack) {
                        Ok((socket, dual_stack)) => {
                            open_bound(socket, dual_stack, false, true, None)
                        }
                        Err(fallback_err) => Err((
                            None,
                            format!(
                                "could not bind UDP on TCP port {} ({same_port_err:#}) or an \
                                 OS-assigned port ({fallback_err:#})",
                                open_tcp.address.port()
                            ),
                        )),
                    }
                }
            }
        }
    }
}

pub(super) fn encode_invite_for_udp_policy(
    staged_invite: &shaman_pairing::invite_v2::StagedInviteV2,
    allow_dual_port: bool,
    policy: DirectAddressPolicy,
) -> std::result::Result<crate::protocol::InviteText, PairingFailure> {
    let encoded = if allow_dual_port {
        shaman_pairing::invite_v2::encode_staged_invite_v2_with_policy(staged_invite, policy)
    } else {
        shaman_pairing::invite_v2::encode_live_invite_v2_with_policy(staged_invite, policy)
    };
    encoded.map_err(|err| match err {
        shaman_pairing::invite_v2::InviteEncodeError::TooManyWays(_)
        | shaman_pairing::invite_v2::InviteEncodeError::TooLarge { .. }
        | shaman_pairing::invite_v2::InviteEncodeError::DuplicateWay
        | shaman_pairing::invite_v2::InviteEncodeError::EmptyWays
        | shaman_pairing::invite_v2::InviteEncodeError::InvalidWay(_) => {
            PairingFailure::new(SessionErrorCode::InvalidInviteWays, err.to_string())
        }
        other => internal_pairing_failure(anyhow::anyhow!("could not encode v2 invite: {other}")),
    })
}

fn strip_explicit_udp_from_hostnames(hostnames: &mut [shaman_pairing::HostnameSpec]) {
    for spec in hostnames {
        if let shaman_pairing::HostnamePortMode::Explicit(ports) = spec.port_mode {
            spec.port_mode = shaman_pairing::HostnamePortMode::Explicit(
                shaman_pairing::DirectPorts::tcp_only(ports.tcp),
            );
        }
    }
}

pub(super) fn filter_offer_udp_coverage(
    mut offer: shaman_pairing::StagedOffer,
    advertised_udp: Option<OpenUdpListener>,
) -> shaman_pairing::StagedOffer {
    let Some(open_udp) = advertised_udp else {
        return offer;
    };
    for way in &mut offer.ways {
        if let shaman_pairing::StagedWay::Direct(shaman_pairing::StagedDirectWay::Ip(ep)) = way
            && ep.provenance == shaman_pairing::IpProvenance::Automatic
            && !open_udp.covers_address(ep.ip)
        {
            ep.ports = shaman_pairing::DirectPorts::tcp_only(ep.ports.tcp);
        }
    }
    offer
}

fn compute_forwarding_warnings(
    tcp_port: Option<u16>,
    udp_state: &UdpListenerState,
    configured_hostnames: &[shaman_pairing::HostnameSpec],
) -> Vec<ForwardingWarning> {
    let mut warnings = Vec::new();
    match udp_state {
        UdpListenerState::Failed {
            requested_port: Some(requested_port),
            reason,
        } => {
            warnings.push(ForwardingWarning::ExplicitUdpBindFailed {
                requested_port: *requested_port,
                reason: reason.clone(),
            });
        }
        UdpListenerState::Open(open_udp) => {
            let has_explicit_external = configured_hostnames.iter().any(|spec| {
                matches!(
                    spec.port_mode,
                    shaman_pairing::HostnamePortMode::Explicit(_)
                )
            });
            if !open_udp.explicit && (open_udp.os_assigned_fallback || has_explicit_external) {
                warnings.push(ForwardingWarning::UnfixedLocalUdpPort {
                    tcp_port: tcp_port.unwrap_or(open_udp.address.port()),
                    udp_port: open_udp.address.port(),
                    os_assigned_fallback: open_udp.os_assigned_fallback,
                });
            }
            for spec in configured_hostnames {
                if let shaman_pairing::HostnamePortMode::Explicit(ports) = spec.port_mode
                    && !ports.has_udp()
                {
                    warnings.push(ForwardingWarning::ExternalTcpWithoutUdp {
                        endpoint: spec.to_string(),
                    });
                }
            }
        }
        UdpListenerState::Off | UdpListenerState::Failed { .. } => {}
    }
    warnings
}

/// Bundled watch channels coordinating UDP listener state, direct QUIC
/// advertisement gating, and `TransportSupport` updates.
#[derive(Clone)]
struct UdpTransportWatch {
    udp_listening: Arc<watch::Sender<UdpListenerState>>,
    advertise_direct_quic: Arc<watch::Sender<bool>>,
    transport_support: Arc<watch::Sender<shaman_pairing::TransportSupport>>,
}

impl UdpTransportWatch {
    fn sync_transport_support(&self) {
        let next = if *self.advertise_direct_quic.borrow()
            && self.udp_listening.borrow().open().is_some()
        {
            shaman_pairing::TransportSupport::from_features([
                shaman_pairing::TransportFeature::DirectH3,
            ])
        } else {
            shaman_pairing::TransportSupport::empty()
        };
        self.transport_support.send_if_modified(|current| {
            if *current == next {
                false
            } else {
                *current = next;
                true
            }
        });
    }

    fn tell(&self, state: UdpListenerState) {
        self.udp_listening.send_if_modified(|told| {
            let news = *told != state;
            if news {
                *told = state;
            }
            news
        });
        self.sync_transport_support();
    }
}

/// Stops Serving: the listener, the acceptor, and every connection either
/// took, whichever way it came, telling the Server's Clients the listener is
/// off.
async fn stop_active(
    active: &mut Option<ActiveServing>,
    listening: &watch::Sender<ListenerState>,
    udp_watch: &UdpTransportWatch,
    direct_addresses: &DirectAddressMonitor,
    wsl_listening: &watch::Sender<WslListenerState>,
    external_connections: &Arc<RevocableConnections>,
) {
    if let Some(mut running) = active.take() {
        // Before the listener lets its UDP socket go, which is what carries
        // word to each Peer that its QUIC connection has closed.
        if let Some(h3) = running.h3.take() {
            h3.shutdown_abrupt().await;
        }
        stop_listening(&mut running.listener).await;
        stop_wsl_listening(&mut running.wsl_listener).await;
        running.task.abort();
        let _ = running.task.await;
        running.connections.revoke_all();
        tracing::info!("Serving stopped");
    }
    external_connections.revoke_all();
    direct_addresses.listener_closed();
    udp_watch.tell(UdpListenerState::Off);
    tell(listening, ListenerState::Off);
    tell_wsl(wsl_listening, WslListenerState::Off);
}

/// Closes `listener`, where it is open, releasing its Hyper-V / vsock port and
/// revoking every connection accepted through it.
async fn stop_wsl_listening(listener: &mut Option<WslServingListener>) {
    if let Some(listening) = listener.take() {
        listening.task.abort();
        let _ = listening.task.await;
        let waiting = std::mem::take(
            &mut *listening
                .waiting
                .lock()
                .expect("waiting WSL connection lock is not poisoned"),
        );
        for dialled in waiting {
            drop(dialled.take());
        }
        listening.connections.revoke();
        tracing::info!(port = listening.port, "WSL Serving listener stopped");
    }
}

fn tell_wsl(wsl_listening: &watch::Sender<WslListenerState>, state: WslListenerState) {
    wsl_listening.send_if_modified(|told| {
        let news = *told != state;
        if news {
            *told = state;
        }
        news
    });
}

async fn stop_udp_handle(handle: &mut Option<UdpListenerHandle>) {
    if let Some(udp) = handle.take() {
        udp.connections.revoke();
        match udp.owner {
            UdpSocketOwner::Socket(mut sock) => {
                drop(sock.take());
            }
            UdpSocketOwner::Hook(guard) => {
                guard.shutdown().await;
            }
        }
        tracing::info!(udp_address = %udp.open.address, "Serving UDP listener stopped");
    }
}

/// Closes `listener`, where it is open, its port released before this
/// answers, and every connection dialled to it with it — those it has handed
/// on that the acceptor has yet to take among them. Nothing a Relay carried
/// is touched.
async fn stop_listening(listener: &mut Option<ServingListener>) {
    if let Some(mut listening) = listener.take() {
        stop_udp_handle(&mut listening.udp_handle).await;
        listening.task.abort();
        let _ = listening.task.await;
        let waiting = std::mem::take(
            &mut *listening
                .waiting
                .lock()
                .expect("waiting connection lock is not poisoned"),
        );
        for dialled in waiting {
            drop(dialled.take());
        }
        listening.connections.revoke();
        tracing::info!("Serving listener stopped");
    }
}

/// Tells the Server's Clients the listener stands as `state`, where that is
/// news to them.
fn tell(listening: &watch::Sender<ListenerState>, state: ListenerState) {
    listening.send_if_modified(|told| {
        let news = *told != state;
        if news {
            *told = state;
        }
        news
    });
}

/// Serves the Pairing's routes over each connection from `arrivals`, once
/// it has passed the pinned-key TLS handshake.
async fn serve(
    arrivals: Arrivals,
    tls: ServingTls,
    signer: shaman_identity::IdentitySigner,
    connections: Arc<RevocableConnections>,
    controller: ServingController,
) {
    let mut acceptor = PairingAcceptor {
        arrivals: arrivals.fuse(),
        pending_arrival: None,
        tls,
        signer,
        interactive: controller.interactive.clone(),
        admission: controller.handshake_admission.clone(),
        handshake_timeout: controller.handshake_timeout,
        handshakes: tokio::task::JoinSet::new(),
        revocations: controller.revocations.clone(),
        awaiting_revocation: controller.awaiting_revocation.clone(),
        wsl_peers: controller.wsl_peers.clone(),
        connections,
    };
    let keepalive = controller.keepalive;
    let startup = controller.handshake_timeout;
    let peers = controller.peers.clone();
    let app = controller.pairing_router();
    loop {
        let (stream, connection) = acceptor.accept().await;
        tokio::spawn(serve_connection(
            stream,
            connection,
            peers.clone(),
            app.clone(),
            keepalive,
            startup,
        ));
    }
}

/// Wraps an HTTP response body with an [`IncomingSubscriptionGuard`] so the
/// subscription stays bound to its exact incoming connection for its full
/// stream lifetime (including quiet streams) and unbinds immediately on drop.
struct GuardedSubscriptionBody {
    inner: axum::body::Body,
    _guard: peer_activity::IncomingSubscriptionGuard,
}

impl hyper::body::Body for GuardedSubscriptionBody {
    type Data = axum::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<std::result::Result<hyper::body::Frame<Self::Data>, Self::Error>>>
    {
        std::pin::Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}

async fn track_incoming_subscriptions(
    axum::extract::State(handle): axum::extract::State<peer_activity::IncomingConnectionHandle>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    // Count ONLY inbound evidence received from the peer (never outgoing
    // response readiness or server-emitted SSE keepalive frames; #1280).
    handle.note_activity();
    let sub_spec = crate::protocol::classify_subscription_path(
        request.method() == axum::http::Method::GET,
        request.uri().path(),
    );
    let response = next.run(request).await;
    if response.status().is_success()
        && let Some((kind, session_id)) = sub_spec
    {
        let guard = handle.bind_subscription(kind, session_id);
        return response.map(|body| {
            axum::body::Body::new(GuardedSubscriptionBody {
                inner: body,
                _guard: guard,
            })
        });
    }
    response
}

/// Serves `app` over `stream`, the connection the Server `connection` names
/// made: as HTTP/2 where its TLS handshake agreed it — as a redeeming Server
/// asks by every way, carrying everything asked by that way together, and
/// making sure as `keepalive` says that the redeeming Server still answers
/// once that Server has begun HTTP/2 within `startup` — and as HTTP/1.1
/// where a connection dialled to the listener agreed nothing. A connection a
/// Relay carried is only ever served as HTTP/2.
async fn serve_connection(
    stream: RevocableTlsStream,
    connection: ServingConnectionInfo,
    peers: PeerRecords,
    app: Router,
    keepalive: Keepalive,
    startup: tokio::time::Duration,
) {
    let Some(multiplexed) = stream.multiplexed() else {
        return;
    };
    let (path_kind, remote_addr, local_ip) = match &stream.from {
        ArrivedFrom::Direct { remote, local_ip } => (
            crate::protocol::ServingPathKind::DirectTcp,
            Some(*remote),
            *local_ip,
        ),
        ArrivedFrom::Wsl { .. } => (crate::protocol::ServingPathKind::DirectWsl, None, None),
        ArrivedFrom::Relay(_) => (
            crate::protocol::ServingPathKind::RelayHttp2WebSocket,
            None,
            None,
        ),
    };
    let correlation_id = stream
        .stream
        .get_ref()
        .1
        .export_keying_material(
            [0u8; 16],
            crate::protocol::CONNECTION_CORRELATION_EXPORTER_LABEL,
            Some(b""),
        )
        .ok()
        .map(|bytes| crate::protocol::format_correlation_id(&bytes));
    let revocation = Arc::clone(&stream.connection_revocation);
    let connected = connection.peer_pin.map(|pin| {
        peers.connected_on_sockets_with_correlation(
            pin,
            path_kind,
            remote_addr,
            local_ip,
            correlation_id,
        )
    });
    let mut app = app.layer(axum::Extension(ConnectInfo(connection)));
    let draining_handle = connected
        .as_ref()
        .map(peer_activity::PeerConnection::handle);
    if let Some(handle) = &draining_handle {
        app = app.layer(axum::middleware::from_fn_with_state(
            handle.clone(),
            track_incoming_subscriptions,
        ));
    }
    let _connected = connected;
    let drain_watcher = draining_handle.map(|handle| {
        tokio::spawn(async move {
            revocation.revoked().await;
            handle.mark_draining();
        })
    });
    // However the connection ends — closed, revoked, failing, or given up —
    // there is nothing more to do with it.
    if multiplexed {
        serve_together(stream, app, keepalive, startup).await;
    } else {
        let _ = hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(stream), TowerToHyperService::new(app))
            .with_upgrades()
            .await;
    }
    if let Some(watcher) = drain_watcher {
        watcher.abort();
    }
}

/// Serves `app` as HTTP/2 over `transport`, that of a connection dialled to
/// the listener or of a joined stream: making sure as `keepalive` says that
/// the redeeming Server still answers once it has begun HTTP/2 within
/// `startup`, and letting the transport go once that Server is judged gone,
/// as [`Liveness`] says.
async fn serve_together(
    transport: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    app: Router,
    keepalive: Keepalive,
    startup: tokio::time::Duration,
) {
    let (transport, liveness) = Liveness::watch(transport, Preface::of_client());
    let mut server = hyper::server::conn::http2::Builder::new(TokioExecutor::new());
    server
        .timer(TokioTimer::new())
        .keep_alive_interval(keepalive.interval)
        .keep_alive_timeout(keepalive.timeout)
        .max_concurrent_streams(STREAMS_IN_ALL)
        .initial_stream_window_size(STREAM_WINDOW)
        .initial_connection_window_size(CONNECTION_WINDOW)
        .max_send_buf_size(STREAM_WINDOW as usize);
    tokio::select! {
        _ = server.serve_connection(TokioIo::new(transport), TowerToHyperService::new(app)) => {}
        () = liveness.lost(startup, keepalive) => {}
    }
}

async fn forward_peer_api(
    State(state): State<ServingState>,
    ConnectInfo(connection): ConnectInfo<ServingConnectionInfo>,
    AxumPath(_path): AxumPath<String>,
    mut request: Request<Body>,
) -> Response {
    let Some((peer_pin, peer)) = connection.peer_pin.and_then(|pin| {
        let peer = state.controller.enrolled_peer(pin)?;
        Some((pin, peer))
    }) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if let Err(refusal) = state
        .controller
        .peer_speaks(&peer.fingerprint, request.headers())
    {
        return failure_response(refusal);
    }
    let Some(path_and_query) = request
        .uri()
        .path_and_query()
        .map(axum::http::uri::PathAndQuery::as_str)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(remote_path_and_query) = path_and_query.strip_prefix(PEER_API_PREFIX) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(uri) = remote_path_and_query.parse() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    *request.uri_mut() = uri;
    let Some(canonical_path) = canonical_forward_path(request.uri()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let access = match peer_route_class(request.method(), &canonical_path) {
        PeerRouteClass::Api(access) => access,
        PeerRouteClass::Administration => return StatusCode::FORBIDDEN.into_response(),
        PeerRouteClass::LoopbackOnly | PeerRouteClass::Unserved => {
            return StatusCode::NOT_FOUND.into_response();
        }
    };
    let takes_an_author = takes_an_author(request.method(), &canonical_path);
    // An act a Sidekick on the Peer makes here takes agents:remote: one that
    // names the Sidekick its author, and one changing anything that the
    // Peer's Server says it asks for one of its Agents, as a Sidekick links
    // a pull request or an issue to a Session here (ADR-0112). Either is the
    // Peer's own word, which only ever asks more of it.
    let for_an_agent = request.headers().contains_key(FOR_AGENT_HEADER) && access.changes();
    let as_sidekick =
        (takes_an_author && request.headers().contains_key(AUTHOR_HEADER)) || for_an_agent;
    if let Some(capability) = lacking(&peer.grant, access, as_sidekick) {
        tracing::debug!(
            peer = %peer.fingerprint,
            asked = %format_args!("{} {canonical_path}", request.method()),
            capability = capability.wire_name(),
            "refused a Peer what it may not do here"
        );
        return capability_refusal(capability);
    }
    // A Sidekick on the Peer performs the act: whatever the Peer said of the
    // Sidekick's own Session is nothing this Server can follow back to, so it
    // is believed of nothing but that a Sidekick sent it, and named by the
    // Peer that was authenticated sending it (ADR 0044).
    //
    // The Peer's claim is taken before anything it sent can strip it, then
    // what it sent is made safe to pass on — hop-by-hop headers, and any it
    // names in `Connection`, gone — and only then are the author and the
    // proof this listener vouches for added, after every header of the
    // Peer's, so nothing it sent can remove or shadow them.
    // The version the Peer stated, which this listener judged it speaks
    // with, rides on to this Server's own API, where a command is refused as
    // the Peer's to update when it sends back what it could not have read.
    let stated = request.headers().get(PAIRING_PROTOCOL_HEADER).cloned();
    let headers = request.headers_mut();
    // The coding the Peer asks for is the listener's to answer, not this
    // Server's own API's: it goes no further (see `passed_on`).
    let gzip = compression::asks_for_gzip(headers);
    let claimed = headers.remove(AUTHOR_HEADER);
    // The act the Peer names is believed of nothing but that the Peer chose
    // to call it so, which is all it is for: telling its acts apart.
    let act = headers
        .remove(ACT_HEADER)
        .and_then(|act| act.to_str().ok()?.parse::<uuid::Uuid>().ok())
        .map(ActId::from_uuid);
    headers.remove(FORWARDED_AUTHOR_PROOF_HEADER);
    headers.remove(FORWARDED_PEER_HEADER);
    remove_hop_by_hop_headers(headers);
    let Some(local_api) = &state.controller.local_api else {
        return failure_response(PairingFailure::new(
            SessionErrorCode::PairingConnectionFailed,
            "this server serves no peer",
        ));
    };
    let mut vouched = local_forward_headers(&local_api.token);
    if let Some(stated) = stated {
        vouched.insert(PAIRING_PROTOCOL_HEADER, stated);
    }
    // Whichever route it asks, the Peer asking is named, and proven so, for
    // the routes only the Peer owning a remote brokered Subagent may ask of
    // it, and those any Peer but not it alone may (ADR-0095); and what it may
    // do, for what a route judges of it past whether it may ask at all.
    state.controller.vouch_for(&peer, &mut vouched);
    if let Some(claimed) = claimed {
        // Only an act whose operation judges its author takes one: the
        // Sidekick Workspace's refusal stands where every such act passes,
        // and nothing else is a Sidekick's to do here.
        if !takes_an_author {
            return failure_response(PairingFailure::new(
                SessionErrorCode::InvalidCommand,
                "A Sidekick on a Peer does not perform this act",
            ));
        }
        if read_author_header(&claimed).is_none() {
            return failure_response(PairingFailure::new(
                SessionErrorCode::InvalidCommand,
                "Peer named an act's author in a shape this Server cannot read",
            ));
        }
        vouched.insert(
            AUTHOR_HEADER,
            author_header(&Author::PeerSidekick {
                peer: peer.name,
                fingerprint: peer.fingerprint,
                act,
            }),
        );
    }
    // `GET /v1/network/topology/events` watches the same peer-grant updates
    // itself so it can flush an explicit `event: withdrawn` (`AccessRevoked`)
    // frame before closing the SSE stream; cutting its proxied body via
    // `disallowed` races ahead of that frame and turns a clean withdrawal into
    // an abrupt EOF.
    let self_withdrawing_topology_stream = *request.method() == Method::GET
        && canonical_path == crate::protocol::NETWORK_TOPOLOGY_EVENTS_PATH;
    let disallowed = match access {
        PeerAccess::Enrolled => None,
        _ if self_withdrawing_topology_stream => None,
        access => Some(
            state
                .controller
                .peers
                .disallowed(peer_pin, access.capabilities()),
        ),
    };
    // A stream told otherwise as the Peer may read GitHub here or not is
    // ended as that turns, either way, and read again as it stands then
    // (ADR-0114).
    let disallowed = if peer_access::tells_of_forge(request.method(), &canonical_path) {
        let turned = state
            .controller
            .peers
            .turned(peer_pin, PeerCapability::ForgeRead);
        disallowed.map(|disallowed| {
            futures_util::future::select(Box::pin(disallowed), Box::pin(turned))
                .map(drop)
                .boxed()
        })
    } else {
        disallowed.map(|disallowed| disallowed.boxed())
    };
    let overdue = state.controller.arrival_overdue();
    match forward_to_local_api(local_api, request, vouched, gzip, disallowed, overdue).await {
        Ok(response) => response,
        Err(error) => failure_response(error),
    }
}

fn canonical_forward_path(uri: &axum::http::Uri) -> Option<String> {
    reqwest::Url::parse(&format!("http://shaman.invalid{uri}"))
        .ok()
        .map(|url| url.path().to_owned())
}

/// Whether the Serving listener lets a Peer ask `method` `uri` of this
/// Server's Session API, judging it as it judges what a Peer sends: classed
/// as the API rather than administration or the loopback listener's alone.
#[cfg(test)]
pub(crate) fn a_peer_may_ask(method: &Method, uri: &axum::http::Uri) -> bool {
    canonical_forward_path(uri)
        .is_some_and(|path| matches!(peer_route_class(method, &path), PeerRouteClass::Api(_)))
}

/// Every route the Serving listener answers a Peer on: the ceremony that
/// forms a Pairing, what a Peer says of it after, and the Session API it
/// carries on to this Server's own.
fn listener_routes() -> Routes<ServingState> {
    Routes::new()
        .get("/health", serving_health)
        .post("/v1/pairing/enroll", enroll_peer)
        .post(PAIRING_WITHDRAWAL_PATH, withdraw_peer)
        .post(shaman_pairing::probes::PATH, probes::coordinate)
        .on_layered(
            Method::POST,
            PAIRING_NETWORK_SHARING_PATH,
            sync_network_sharing,
            |route| route.layer(axum::extract::DefaultBodyLimit::max(PAIRING_ANSWER_BUDGET)),
        )
        .get(PAIRING_UPDATES_PATH, pairing_updates::tell_pairing_updates)
        .on_layered(Method::POST, OFFER_PATH, take_offer_word, |route| {
            route.layer(axum::extract::DefaultBodyLimit::max(PAIRING_ANSWER_BUDGET))
        })
        .any("/v1/pairing/proxy/{*path}", forward_peer_api)
}

/// Carries a Peer's `request` on to this Server's own Session API, with
/// `added` set after all it carries, and passes back what it answers:
/// gzipped where `gzip` holds and the answer is JSON or an event stream. An
/// event stream ends where it stands once `disallowed` resolves: the Peer may no
/// longer ask for it, though its connection and all else it carries go on.
///
/// Where `overdue` resolves with some of `request` yet to arrive, it is given
/// up. A Peer that has gone leaves the rest unsent, and this Server's stop
/// would otherwise wait on it. Nothing has acted on such a request, as the
/// Session API acts on none before it has the whole of it.
async fn forward_to_local_api(
    api: &LocalApi,
    request: Request<Body>,
    added: HeaderMap,
    gzip: bool,
    disallowed: Option<impl Future<Output = ()> + Send + 'static>,
    overdue: impl Future<Output = ()>,
) -> std::result::Result<Response, PairingFailure> {
    let (parts, body) = passed_on(request, added).into_parts();
    let target = format!(
        "{}{}",
        api.base_url,
        parts.uri.path_and_query().map_or("/", PathAndQuery::as_str)
    );
    let method = parts.method.clone();
    // Dropped as the body ends, or is read no further.
    let (arriving, arrived) = tokio::sync::oneshot::channel::<()>();
    let mut arriving = Some(arriving);
    let mut body = body.into_data_stream();
    let body = futures_util::stream::poll_fn(move |context| {
        let piece = body.poll_next_unpin(context);
        if matches!(piece, Poll::Ready(None)) {
            arriving.take();
        }
        piece
    });
    let unarrived = async {
        tokio::select! {
            biased;
            _ = arrived => std::future::pending().await,
            () = overdue => {}
        }
    };
    let asking = api
        .http
        .request(parts.method, target)
        .headers(parts.headers)
        .body(reqwest::Body::wrap_stream(body))
        .send();
    let response = tokio::select! {
        biased;
        response = asking => {
            response.map_err(|error| undelivered_or_lost(error.is_connect()))?
        }
        () = unarrived => return Err(undelivered_or_lost(true)),
    };
    let status = response.status();
    let mut headers = response.headers().clone();
    let follows = streams_events(&headers);
    let compressing = if gzip {
        compression::compressing(&method, status, &headers)
    } else {
        None
    };
    let ends = async move {
        match disallowed.filter(|_| follows) {
            Some(disallowed) => disallowed.await,
            None => std::future::pending().await,
        }
    };
    let body = response.bytes_stream().take_until(Box::pin(ends));
    Ok(match compressing {
        Some(compressing) => {
            let body = compression::compressed(compressing, &mut headers, body);
            passed_back(status, headers, body)
        }
        None => passed_back(status, headers, body),
    })
}

/// Whether an answer carrying `headers` is an event stream.
fn streams_events(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|kind| kind.to_str().ok())
        .is_some_and(|kind| kind.starts_with("text/event-stream"))
}

/// What a Peer that does not hold `capability` is refused with, asking for
/// what takes it.
pub(crate) fn capability_refusal(capability: PeerCapability) -> Response {
    crate::server::error_response(
        StatusCode::FORBIDDEN,
        SessionError::capability_required(capability),
    )
}

/// The answer to a carried request, passed back as it came, hop-by-hop
/// headers aside.
fn passed_back<S, E>(status: StatusCode, mut headers: HeaderMap, body: S) -> Response
where
    S: Stream<Item = std::result::Result<Bytes, E>> + Send + 'static,
    E: Into<axum::BoxError>,
{
    remove_hop_by_hop_headers(&mut headers);
    let mut passed_back = Response::new(Body::from_stream(body));
    *passed_back.status_mut() = status;
    *passed_back.headers_mut() = headers;
    passed_back
}

/// The HTTP status a Server answers `failure` with.
pub(crate) fn failure_status(failure: &PairingFailure) -> StatusCode {
    match failure.code {
        SessionErrorCode::InviteExpired | SessionErrorCode::InviteSpent => StatusCode::GONE,
        SessionErrorCode::InviteSuperseded | SessionErrorCode::RemoteNameConflict => {
            StatusCode::CONFLICT
        }
        SessionErrorCode::PairingConnectionFailed
        | SessionErrorCode::PairingAuthenticationFailed
        | SessionErrorCode::PairingOutcomeUnknown => StatusCode::BAD_GATEWAY,
        SessionErrorCode::PairingPeerBehind
        | SessionErrorCode::PairingServerBehind
        | SessionErrorCode::RelayLoginNeeded
        | SessionErrorCode::RelayDifferentAccounts => StatusCode::CONFLICT,
        // A place comes free once a connection joined for the Account
        // ends, or once what awaits the Remote's answer is answered, so
        // what was asked is asked again later, as of any Remote out of
        // reach.
        SessionErrorCode::RelayCapReached | SessionErrorCode::RemoteBusy => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        // The key comes to be got once its store answers again.
        SessionErrorCode::IdentityKeyUnavailable => StatusCode::SERVICE_UNAVAILABLE,
        SessionErrorCode::PeerNotFound
        | SessionErrorCode::RemoteNotFound
        | SessionErrorCode::OfferNotFound => StatusCode::NOT_FOUND,
        SessionErrorCode::PairBackNotOfferable | SessionErrorCode::OfferBeingRedeemed => {
            StatusCode::CONFLICT
        }
        _ => StatusCode::BAD_REQUEST,
    }
}

/// `failure` as the Server answers it over HTTP.
pub(crate) fn failure_response(failure: PairingFailure) -> Response {
    crate::server::session_error_response(failure_status(&failure), failure.code, failure.message)
}

/// Carries a Client's or a Sidekick's `request` to the Remote `name`'s
/// Session API through `redeemer`, as the local Server's own proxy of it
/// does: its body read no further than the route it names reads one, and
/// answered as that route would answer a body too large.
pub(crate) async fn proxy_remote(
    redeemer: &Redeemer,
    name: &str,
    request: Request<Body>,
    author: Option<&Author>,
) -> std::result::Result<Response, PairingFailure> {
    let forward_path = canonical_forward_path(request.uri());
    let upload =
        *request.method() == Method::POST && forward_path.as_deref() == Some(ATTACHMENTS_PATH);
    let (limit, too_large): (usize, fn() -> Response) = if upload {
        (
            crate::attachments::UPLOAD_BODY_LIMIT,
            crate::server::attachment_too_large_response,
        )
    } else {
        (crate::server::COMMAND_BODY_LIMIT, || {
            StatusCode::PAYLOAD_TOO_LARGE.into_response()
        })
    };
    Ok(
        match redeemer.ask_remote(name, request, author, limit).await? {
            Carried::Answered(mut answer) => {
                *answer.version_mut() = axum::http::Version::HTTP_11;
                answer.map(Body::new)
            }
            Carried::TooLarge => too_large(),
        },
    )
}

/// How many bytes the bodies of the requests awaiting one Remote's answer
/// hold between them on a Server: as many of the largest the Session API
/// reads as one Prompt binds Attachments.
pub(crate) const AWAITED_BODY_BYTES: usize =
    crate::attachments::MAX_ATTACHMENTS_PER_PROMPT * crate::attachments::UPLOAD_BODY_LIMIT;

/// What a request to this Server's own Session API was refused for: it named
/// an author the Serving listener did not set.
#[derive(Debug)]
pub(crate) struct ForgedAuthor;

/// The author an [`AUTHOR_HEADER`] carries, where it carries one.
fn read_author_header(value: &header::HeaderValue) -> Option<Author> {
    let json = URL_SAFE_NO_PAD.decode(value.as_bytes()).ok()?;
    serde_json::from_slice(&json).ok()
}

fn local_forward_headers(token: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        header::HeaderValue::from_str(&format!("Bearer {token}"))
            .expect("runtime descriptor tokens are valid header values"),
    );
    headers
}

/// A Peer asking whether this Server answers, and as what: refused as
/// behind, as anything it asks would be, where it is older than this Server
/// still speaks with, so its probe finds what its requests would.
async fn serving_health(
    paths: Option<axum::Extension<shaman_quic::ServerMultipathHandle>>,
    State(state): State<ServingState>,
    ConnectInfo(connection): ConnectInfo<ServingConnectionInfo>,
    headers: HeaderMap,
) -> Response {
    let Some(peer) = connection
        .peer_pin
        .and_then(|pin| state.controller.enrolled_peer(pin))
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if let Err(refusal) = state.controller.peer_speaks(&peer.fingerprint, &headers) {
        return failure_response(refusal);
    }
    let transport_support = probes::transport_support(
        &state.controller,
        &peer.grant,
        probes::eligible(&state, &connection, &headers)
            && paths.is_some_and(|paths| paths.can_respond()),
    );
    Json(PairingHealth {
        protocol_version: state.protocol.version,
        host: Some(state.controller.host_info()),
        grant: peer.grant.into(),
        transport_support,
    })
    .into_response()
}

/// Static machine facts read once per process for [`local_host_info`].
struct StaticHostInfo {
    os: String,
    arch: String,
    os_version: Option<String>,
    hostname: Option<String>,
    cpus: Option<u32>,
    memory_gb: Option<u64>,
}

fn normalized_arch(arch: &str) -> String {
    match arch {
        "aarch64" => "arm64".to_owned(),
        other => other.to_owned(),
    }
}

fn bytes_to_rounded_gib(bytes: u64) -> Option<u64> {
    const GIB: u64 = 1024 * 1024 * 1024;
    let rounded = bytes.saturating_add(GIB / 2) / GIB;
    (rounded > 0).then_some(rounded)
}

fn static_host_info() -> &'static StaticHostInfo {
    static INFO: std::sync::OnceLock<StaticHostInfo> = std::sync::OnceLock::new();
    INFO.get_or_init(|| {
        let memory_gb = sysinfo::System::new_with_specifics(
            sysinfo::RefreshKind::nothing()
                .with_memory(sysinfo::MemoryRefreshKind::nothing().with_ram()),
        )
        .ok()
        .and_then(|system| bytes_to_rounded_gib(system.total_memory()));
        StaticHostInfo {
            os: std::env::consts::OS.to_owned(),
            arch: normalized_arch(std::env::consts::ARCH),
            os_version: sysinfo::System::long_os_version()
                .ok()
                .map(|version| version.trim().to_owned())
                .filter(|version| !version.is_empty()),
            hostname: sysinfo::System::host_name()
                .ok()
                .map(|host| host.trim().to_owned())
                .filter(|host| !host.is_empty()),
            cpus: std::thread::available_parallelism()
                .ok()
                .and_then(|count| u32::try_from(count.get()).ok()),
            memory_gb,
        }
    })
}

fn local_host_info(channel: Option<&str>, description: &str) -> crate::protocol::RemoteHostInfo {
    let info = static_host_info();
    crate::protocol::RemoteHostInfo {
        os: Some(info.os.clone()),
        arch: Some(info.arch.clone()),
        os_version: info.os_version.clone(),
        hostname: info.hostname.clone(),
        cpus: info.cpus,
        memory_gb: info.memory_gb,
        description: (!description.is_empty()).then(|| description.to_owned()),
        shaman_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
        channel: channel.map(str::to_owned),
    }
}

async fn enroll_peer(
    State(state): State<ServingState>,
    ConnectInfo(connection): ConnectInfo<ServingConnectionInfo>,
    Json(request): Json<EnrollmentRequest>,
) -> Response {
    let Some(peer_pin) = connection.peer_pin else {
        return failure_response(PairingFailure::new(
            SessionErrorCode::PairingAuthenticationFailed,
            "Invite redemption requires proof of the connector's key",
        ));
    };
    let phase = request.phase;
    let gate = if phase == EnrollmentPhase::Commit {
        state
            .controller
            .replies
            .commits
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        state.controller.replies.gate.lock().unwrap().take()
    } else {
        None
    };
    let response = match state.controller.enroll(
        request,
        peer_pin,
        connection.peer_identity,
        connection.enrollment_token,
        connection.arrived_via_wsl,
    ) {
        Ok(outcome) => Json(state.controller.staged_enrollment_response(
            phase,
            peer_pin,
            state.hostname,
            outcome,
        ))
        .into_response(),
        Err(error) => failure_response(error),
    };
    if let Some(gate) = gate
        && gate.await.is_err()
    {
        // Simulate an interrupted success body after the issuer spent the token.
        return StatusCode::OK.into_response();
    }
    response
}

/// A Peer saying its user has removed this Server as their Remote. It is
/// authenticated by the caller's own mutual-TLS key and ends only that Peer's
/// own record, so no Peer can withdraw another.
async fn withdraw_peer(
    State(state): State<ServingState>,
    ConnectInfo(connection): ConnectInfo<ServingConnectionInfo>,
) -> Response {
    let Some(peer_pin) = connection
        .peer_pin
        .filter(|pin| state.controller.is_enrolled_peer(*pin))
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match state.controller.withdraw_peer(peer_pin) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => failure_response(error),
    }
}

async fn sync_network_sharing(
    State(state): State<ServingState>,
    ConnectInfo(connection): ConnectInfo<ServingConnectionInfo>,
    headers: HeaderMap,
    Json(request): Json<NetworkSharingSyncRequest>,
) -> Response {
    let Some((peer_pin, id)) = connection.peer_pin.and_then(|pin| {
        let id = state.controller.enrolled_peer(pin)?.fingerprint;
        Some((pin, id))
    }) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if let Err(refusal) = state.controller.peer_speaks(&id, &headers) {
        return failure_response(refusal);
    }
    match state
        .controller
        .sync_peer_network_sharing(peer_pin, request)
    {
        Ok(answer) => {
            let mut response = Json(answer).into_response();
            response.headers_mut().insert(
                PAIRING_PROTOCOL_HEADER,
                state
                    .protocol
                    .version
                    .to_string()
                    .parse()
                    .expect("protocol version is a valid header value"),
            );
            response
        }
        Err(error) => failure_response(error),
    }
}

/// A connection come to the Serving side to be accepted, before its TLS
/// handshake.
struct Arrival {
    stream: Box<dyn ByteStream>,
    from: ArrivedFrom,
    /// What closes the connection beside its Peer's revocation and Serving
    /// stopping: for one dialled to the listener, that listener's stopping.
    closes_with: Option<Arc<ConnectionRevocation>>,
    /// Optional enclosing handshake deadline started before this arrival
    /// entered the acceptor (e.g. when a Relay `Reach { join }` arrived so
    /// carried opening + TLS handshake share one 10-second serving budget).
    deadline: Option<tokio::time::Instant>,
}

/// Where a connection the Serving side accepts came from, as what is logged
/// of it names it.
#[derive(Clone)]
enum ArrivedFrom {
    /// Dialled to the Serving listener from this network address.
    Direct {
        remote: SocketAddr,
        local_ip: Option<std::net::IpAddr>,
    },
    /// Accepted on the host-only WSL (AF_HYPERV / AF_VSOCK) listener.
    Wsl { port: u32 },
    /// Carried by the Relay at this address, written the one way, which the log
    /// does not name (ADR-0008). A short Invite's exchange is heard on these
    /// alone, so never on a connection dialled to the listener.
    Relay(Arc<str>),
}

impl std::fmt::Display for ArrivedFrom {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Direct { remote, .. } => remote.fmt(formatter),
            Self::Wsl { port } => write!(formatter, "WSL vsock {port}"),
            Self::Relay(_) => formatter.write_str("a Relay"),
        }
    }
}

/// Where the Serving side takes the connections it accepts from: its
/// listener, and the Relays it Serves through.
type Arrivals = Pin<Box<dyn Stream<Item = Arrival> + Send>>;

/// The Serving listener as a source of connections: each one dialled to it.
fn dialled_to(listener: TcpListener) -> Arrivals {
    Box::pin(stream::unfold(listener, |listener| async move {
        loop {
            match listener.accept().await {
                Ok((stream, network_address)) => {
                    // Frames are small and answered at once, and would
                    // otherwise wait on the Peer's delayed acknowledgement.
                    if let Err(error) = stream.set_nodelay(true) {
                        tracing::debug!("could not send without delay to a Peer: {error}");
                    }
                    let local_ip = stream.local_addr().ok().map(|a| a.ip());
                    let arrival = Arrival {
                        stream: Box::new(stream),
                        from: ArrivedFrom::Direct {
                            remote: network_address,
                            local_ip,
                        },
                        closes_with: None,
                        deadline: None,
                    };
                    return Some((arrival, listener));
                }
                Err(error) => {
                    tracing::warn!("Serving listener could not accept a connection: {error}");
                    tokio::task::yield_now().await;
                }
            }
        }
    }))
}

/// The connections Relays carried to this Server as a source of connections,
/// each as it is handed on.
fn carried_to(arrivals: mpsc::Receiver<Arrival>) -> Arrivals {
    Box::pin(stream::unfold(arrivals, |mut arrivals| async move {
        let arrival = arrivals.recv().await?;
        Some((arrival, arrivals))
    }))
}

/// The connections the listener took as a source of connections, each as
/// the acceptor comes to it, passing over one its listener closed meanwhile.
fn dialled_on(dialled: mpsc::Receiver<Dialled>) -> Arrivals {
    Box::pin(stream::unfold(dialled, |mut dialled| async move {
        loop {
            if let Some(arrival) = dialled.recv().await?.take() {
                return Some((arrival, dialled));
            }
        }
    }))
}

/// Hands each connection dialled to `listener` on to the acceptor through
/// `dialled`, noting it among those `waiting` for the acceptor and closing it
/// as `closes_with` is revoked, and waiting while the acceptor has as many
/// as it takes.
async fn listen(
    listener: TcpListener,
    dialled: mpsc::Sender<Dialled>,
    waiting: Arc<StdMutex<Vec<Dialled>>>,
    closes_with: Arc<ConnectionRevocation>,
) {
    let mut arrivals = dialled_to(listener);
    while let Some(arrival) = arrivals.next().await {
        let arrival = Dialled::new(Arrival {
            closes_with: Some(closes_with.clone()),
            ..arrival
        });
        {
            let mut waiting = waiting
                .lock()
                .expect("waiting connection lock is not poisoned");
            waiting.retain(Dialled::waiting);
            waiting.push(arrival.clone());
        }
        if dialled.send(arrival).await.is_err() {
            return;
        }
    }
}

/// Hands each connection accepted on `listener` (AF_HYPERV / AF_VSOCK) on to
/// the Serving acceptor through `dialled`.
async fn listen_wsl(
    listener: Box<dyn WslListener>,
    dialled: mpsc::Sender<Dialled>,
    waiting: Arc<StdMutex<Vec<Dialled>>>,
    closes_with: Arc<ConnectionRevocation>,
) {
    let port = listener.port();
    loop {
        match listener.accept().await {
            Ok(stream) => {
                let arrival = Dialled::new(Arrival {
                    stream,
                    from: ArrivedFrom::Wsl { port },
                    closes_with: Some(closes_with.clone()),
                    deadline: None,
                });
                {
                    let mut waiting = waiting
                        .lock()
                        .expect("waiting WSL connection lock is not poisoned");
                    waiting.retain(Dialled::waiting);
                    waiting.push(arrival.clone());
                }
                if dialled.send(arrival).await.is_err() {
                    return;
                }
            }
            Err(error) => {
                tracing::warn!(
                    port,
                    "WSL Serving listener could not accept a connection: {error}"
                );
                if error.kind() == std::io::ErrorKind::ConnectionAborted {
                    return;
                }
                tokio::task::yield_now().await;
            }
        }
    }
}

/// The pinned-key PQ mTLS 1.3 the Serving side runs over the connections it accepts.
#[derive(Clone)]
struct ServingTls {
    /// Over one dialled to its listener (direct TCP or WSL).
    listener: TlsAcceptor,
    /// Over one a Relay carried: requires `h2` ALPN (after routing
    /// `shaman-interactive/1` onto the isolated interactive channel).
    carried_config: Arc<ServerConfig>,
}

/// How one connection's TLS handshake with the Serving side ended: done,
/// refused, or past its handshake timeout.
type Handshake = std::result::Result<
    std::io::Result<TlsStream<Box<dyn ByteStream>>>,
    tokio::time::error::Elapsed,
>;

/// How one connection's TLS handshake ended, where it came from, and what
/// closes it beside its Peer's revocation and Serving stopping.
type HandshakeEnded = (Handshake, ArrivedFrom, Option<Arc<ConnectionRevocation>>);

/// The Serving side's pinned-key PQ acceptor, whatever source a connection
/// arrives from: each finishes its TLS handshake on its own, within its
/// handshake timeout, so one that never does holds up no other.
struct PairingAcceptor {
    arrivals: stream::Fuse<Arrivals>,
    /// One already-dequeued arrival waiting for a free shared handshake
    /// admission slot; stays `None` while idle so TCP never holds a shared slot
    /// away from QUIC when no TCP/WSL/Relay arrival is present.
    pending_arrival: Option<Arrival>,
    tls: ServingTls,
    signer: shaman_identity::IdentitySigner,
    interactive: Arc<StdMutex<Option<DesktopInteractiveCoordinator>>>,
    /// Shared serving handshake admission budget (64 slots across direct TCP,
    /// WSL, carried Relays, and direct QUIC).
    admission: ServingHandshakeAdmission,
    /// How long each connection may take to finish its handshake.
    handshake_timeout: tokio::time::Duration,
    /// Each under way, with where its connection came from and what closes
    /// it beside its Peer's revocation and Serving stopping.
    handshakes: tokio::task::JoinSet<Option<HandshakeEnded>>,
    revocations: Arc<RwLock<HashMap<String, Arc<ConnectionRevocation>>>>,
    awaiting_revocation: AwaitingRevocation,
    wsl_peers: Arc<StdMutex<HashSet<Fingerprint>>>,
    connections: Arc<RevocableConnections>,
}

/// The connections whose key has no live revocation — removed, or yet to
/// enroll — by the key's fingerprint: each answers to the key's next
/// revocation from the moment it is made.
type AwaitingRevocation = Arc<StdMutex<HashMap<String, Vec<Weak<ConnectionRevocation>>>>>;

fn answer_to_peer_maps(
    revocations: &Arc<RwLock<HashMap<String, Arc<ConnectionRevocation>>>>,
    awaiting_revocation: &AwaitingRevocation,
    peer_id: String,
    connection: &Arc<ConnectionRevocation>,
) {
    let revocations = revocations
        .read()
        .expect("Peer revocation lock is not poisoned");
    if let Some(revocation) = revocations
        .get(&peer_id)
        .filter(|revocation| revocation.is_live())
    {
        revocation.revokes_with_it(connection);
        return;
    }
    // Waiting is noted while the revocations are held, so no enrollment
    // can make the next one between seeing there is none and noting it.
    let mut awaiting = awaiting_revocation
        .lock()
        .expect("awaiting revocation lock is not poisoned");
    awaiting.retain(|_, connections| {
        connections.retain(|connection| connection.strong_count() > 0);
        !connections.is_empty()
    });
    awaiting
        .entry(peer_id)
        .or_default()
        .push(Arc::downgrade(connection));
}

/// Immutable per-connection peer identity and optional enrolment token
/// extracted from a completed mutual TLS 1.3 handshake on any transport.
#[derive(Clone)]
pub struct VerifiedPeerFacts {
    peer_identity: CanonicalIdentity,
    enrollment_token: Option<InviteToken>,
    arrived_via_wsl: bool,
    correlation_id: Option<String>,
}

impl VerifiedPeerFacts {
    /// Creates verified per-connection facts from an authenticated peer
    /// identity, optional enrolment token from the client leaf CommonName, and
    /// host-only WSL transport flag (`false` for non-WSL transports).
    pub fn new(
        peer_identity: CanonicalIdentity,
        enrollment_token: Option<InviteToken>,
        arrived_via_wsl: bool,
    ) -> Self {
        Self {
            peer_identity,
            enrollment_token,
            arrived_via_wsl,
            correlation_id: None,
        }
    }

    /// Attaches the TLS-derived opaque connection correlation identifier for
    /// this authenticated connection lifetime (`#1297`).
    pub fn with_correlation_id(mut self, correlation_id: Option<String>) -> Self {
        self.correlation_id = correlation_id;
        self
    }

    /// The proven canonical identity of the connected peer.
    pub fn peer_identity(&self) -> &CanonicalIdentity {
        &self.peer_identity
    }

    /// The full 32-byte canonical identity fingerprint of the connected peer.
    pub fn peer_fingerprint(&self) -> Fingerprint {
        self.peer_identity.fingerprint()
    }

    /// The authoritative enrolment token carried by the client leaf, if any.
    pub fn enrollment_token(&self) -> Option<&InviteToken> {
        self.enrollment_token.as_ref()
    }

    /// Whether the connection arrived over the host-only WSL transport.
    pub const fn arrived_via_wsl(&self) -> bool {
        self.arrived_via_wsl
    }
}

impl std::fmt::Debug for VerifiedPeerFacts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifiedPeerFacts")
            .field("peer_fingerprint", &self.peer_identity.fingerprint())
            .field("has_enrollment_token", &self.enrollment_token.is_some())
            .field("arrived_via_wsl", &self.arrived_via_wsl)
            .finish()
    }
}

/// Revocation signal for a connection bound through [`ServingTransportSeam`].
///
/// Fires immediately when the peer is removed, Serving is turned off, the
/// Server shuts down, or (for direct listener connections) the direct listener
/// is turned off or rebound.
#[derive(Clone)]
pub struct ServingConnectionCut {
    primary: Arc<ConnectionRevocation>,
    secondary: Option<Arc<ConnectionRevocation>>,
}

impl ServingConnectionCut {
    fn single(revocation: Arc<ConnectionRevocation>) -> Self {
        Self {
            primary: revocation,
            secondary: None,
        }
    }

    fn paired(primary: Arc<ConnectionRevocation>, secondary: Arc<ConnectionRevocation>) -> Self {
        Self {
            primary,
            secondary: Some(secondary),
        }
    }

    /// Returns `true` if this connection has already been revoked.
    pub fn is_revoked(&self) -> bool {
        !self.primary.is_live() || self.secondary.as_ref().is_some_and(|s| !s.is_live())
    }

    /// Resolves once this connection is revoked.
    pub async fn revoked(&self) {
        match &self.secondary {
            Some(secondary) => {
                tokio::select! {
                    () = self.primary.revoked() => {}
                    () = secondary.revoked() => {}
                }
            }
            None => self.primary.revoked().await,
        }
    }
}

/// RAII guard tracking one active peer connection in peer activity state.
pub struct ServingPeerActivityGuard {
    _activity: peer_activity::PeerConnection,
}

/// One authenticated peer connection bound to Shaman's shared Pairing
/// Axum/Tower application, revocation lifecycle, and peer activity tracking.
pub struct BoundServingConnection {
    /// The shared Pairing Axum router layered with `PAIRING_PROTOCOL_HEADER`
    /// and this connection's verified `ConnectInfo<ServingConnectionInfo>`.
    pub router: Router,
    /// Revocation signal cutting this connection on peer removal, Serving
    /// disablement, or Server shutdown.
    pub cut: ServingConnectionCut,
    activity: ServingPeerActivityGuard,
}

impl BoundServingConnection {
    /// Splits this bound connection into its router, revocation signal, and
    /// RAII peer-activity guard.
    pub fn into_parts(self) -> (Router, ServingConnectionCut, ServingPeerActivityGuard) {
        (self.router, self.cut, self.activity)
    }
}

/// Transport-agnostic seam exposing Shaman's shared Pairing Axum/Tower
/// application, peer eligibility, identity signer, and revocation lifecycle
/// without coupling shipping Serving code to any specific transport.
#[derive(Clone)]
pub struct ServingTransportSeam {
    controller: ServingController,
}

#[derive(Default)]
struct EnrollmentReplies {
    commits: std::sync::atomic::AtomicUsize,
    gate: StdMutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    lose_status: std::sync::atomic::AtomicBool,
    statuses: std::sync::atomic::AtomicUsize,
}
impl ServingController {
    pub(crate) fn lose_status_reply(&self) -> bool {
        self.replies
            .statuses
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.replies
            .lose_status
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }
}
impl ServingTransportSeam {
    /// Hold one real issuer reply. Dropping the sender truncates the body.
    pub fn hold_commit_reply(&self) -> tokio::sync::oneshot::Sender<()> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        *self.controller.replies.gate.lock().unwrap() = Some(rx);
        tx
    }
    pub fn truncate_next_confirmation_status(&self) {
        self.controller
            .replies
            .lose_status
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    pub fn confirmation_status_requests(&self) -> usize {
        self.controller
            .replies
            .statuses
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    pub fn enrollment_commits(&self) -> usize {
        self.controller
            .replies
            .commits
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Loads this Server's canonical post-quantum identity signer.
    pub async fn identity_signer(&self) -> Result<shaman_identity::IdentitySigner> {
        Ok(self.controller.identity().await?.signer)
    }

    /// Returns the shared [`ClientEligibility`] gate enforcing enrolled peers,
    /// outstanding invite tokens, and revocation tombstones.
    pub fn client_eligibility(&self) -> Arc<dyn ClientEligibility> {
        self.controller.client_eligibility()
    }

    /// Returns the [`PairingProtocol`] spoken by this Serving Server.
    pub fn protocol(&self) -> PairingProtocol {
        self.controller.protocol
    }

    /// Returns the shared [`ServingHandshakeAdmission`] budget (64 slots across
    /// direct TCP, WSL, carried Relays, and direct QUIC).
    pub fn handshake_admission(&self) -> ServingHandshakeAdmission {
        self.controller.handshake_admission.clone()
    }

    /// Installs or clears the optional transport-agnostic direct QUIC server
    /// hook that adopts the bound UDP socket opened by [`ServingController`].
    pub fn set_direct_quic_hook(&self, hook: Option<Arc<dyn DirectQuicServerHook>>) {
        self.controller.set_direct_quic_hook(hook);
    }

    /// Returns the live direct UDP listener state bound alongside TCP.
    pub fn udp_listener_state(&self) -> UdpListenerState {
        self.controller.udp_listener_state()
    }

    /// Subscribes to live direct UDP listener state transitions.
    pub fn subscribe_udp_listening(&self) -> watch::Receiver<UdpListenerState> {
        self.controller.subscribe_udp_listening()
    }

    /// Explicit opt-in gate for emitting opened direct UDP ports in invites,
    /// `PairingUpdate`s, and LAN DNS-SD TXT `q=<port>` records (default `false`
    /// until Phase 2 advertisement activation, #1190).
    pub fn set_advertise_direct_quic(&self, enabled: bool) {
        self.controller.set_advertise_direct_quic(enabled);
    }

    /// Whether direct UDP/QUIC advertisement is currently enabled.
    pub fn advertise_direct_quic(&self) -> bool {
        self.controller.advertise_direct_quic()
    }

    /// Returns the opened UDP listener iff direct QUIC advertisement is opted
    /// in AND the local UDP listener is currently open.
    pub fn advertised_udp_listener(&self) -> Option<OpenUdpListener> {
        self.controller.advertised_udp_listener()
    }

    /// Computes advisory port-forwarding warnings for the current listener and
    /// configured hostnames (ADR-0124, #1189).
    pub fn forwarding_warnings(&self) -> Vec<ForwardingWarning> {
        self.controller.forwarding_warnings()
    }

    /// Returns the Server's shared [`Redeemer`] for release-candidate / test
    /// wiring.
    pub fn redeemer(&self) -> Redeemer {
        self.controller.redeemer.clone()
    }

    /// Passively reads all live authenticated incoming connections on this
    /// Server (`#1278`).
    pub fn live_incoming_connections(&self) -> Vec<crate::protocol::LiveConnectionRecord> {
        self.controller.peers.live_connections()
    }

    /// Watches for incoming connection lifecycle, path, or subscription
    /// binding changes (`#1278`).
    pub fn incoming_connectivity_changes(&self) -> watch::Receiver<u64> {
        self.controller.peers.connectivity_changes()
    }

    /// Passively reads bounded redacted history snapshots for enrolled incoming
    /// peers (`#1281`).
    pub fn incoming_peer_history_snapshots(
        &self,
    ) -> Vec<crate::protocol::IncomingPeerHistorySnapshot> {
        self.controller.peers.incoming_peer_history_snapshots()
    }

    /// Explicit opt-in for a staged endpoint. Ordinary listeners leave
    /// transport support empty. This advertises no candidate or grant.
    pub fn set_staged_transport_support(&self, support: shaman_pairing::TransportSupport) {
        self.controller.set_staged_transport_support(support);
    }

    /// Bind a shared HTTP/3 endpoint with an independent direct-listener cut.
    /// The returned action retires direct paths while permitted relay paths stay live.
    pub fn multipath_h3_binder(&self) -> (DirectH3Binder, impl FnOnce() + use<>) {
        let direct = Arc::new(ConnectionRevocation::default());
        let binder = DirectH3Binder {
            seam: self.clone(),
            listener_cut: Arc::new(StdMutex::new(ServingConnectionCut::single(direct.clone()))),
        };
        (binder, move || direct.revoke())
    }

    /// Binds one authenticated peer connection's verified facts to the shared
    /// Pairing router, peer activity counter, and revocation lifecycle.
    pub fn bind_connection(&self, facts: VerifiedPeerFacts) -> BoundServingConnection {
        self.bind_connection_with_cut_and_sockets(
            facts,
            None,
            crate::protocol::ServingPathKind::DirectQuic,
            None,
            None,
        )
    }

    /// Binds one authenticated direct-listener peer connection so disabling or
    /// rebinding the direct listener cuts this connection immediately alongside
    /// peer removal, Serving disablement, and Server shutdown.
    pub fn bind_direct_connection(
        &self,
        facts: VerifiedPeerFacts,
        listener_cut: ServingConnectionCut,
    ) -> BoundServingConnection {
        self.bind_direct_connection_on(
            facts,
            listener_cut,
            crate::protocol::ServingPathKind::DirectQuic,
        )
    }

    /// Binds one authenticated direct-listener peer connection on an explicit
    /// [`crate::protocol::ServingPathKind`].
    pub fn bind_direct_connection_on(
        &self,
        facts: VerifiedPeerFacts,
        listener_cut: ServingConnectionCut,
        path_kind: crate::protocol::ServingPathKind,
    ) -> BoundServingConnection {
        self.bind_direct_connection_on_sockets(facts, listener_cut, path_kind, None, None)
    }

    pub fn bind_direct_connection_on_sockets(
        &self,
        facts: VerifiedPeerFacts,
        listener_cut: ServingConnectionCut,
        path_kind: crate::protocol::ServingPathKind,
        remote_addr: Option<std::net::SocketAddr>,
        local_ip: Option<std::net::IpAddr>,
    ) -> BoundServingConnection {
        self.bind_connection_with_cut_and_sockets(
            facts,
            Some(listener_cut.primary),
            path_kind,
            remote_addr,
            local_ip,
        )
    }

    fn bind_connection_with_cut_and_sockets(
        &self,
        facts: VerifiedPeerFacts,
        listener_revocation: Option<Arc<ConnectionRevocation>>,
        path_kind: crate::protocol::ServingPathKind,
        remote_addr: Option<std::net::SocketAddr>,
        local_ip: Option<std::net::IpAddr>,
    ) -> BoundServingConnection {
        let pin = facts.peer_fingerprint();
        let connection_revocation = self.controller.external_connections.register();
        self.controller
            .answer_to_peer(pin.to_hex(), &connection_revocation);
        let activity = self.controller.peers.connected_on_sockets_with_correlation(
            pin,
            path_kind,
            remote_addr,
            local_ip,
            facts.correlation_id.clone(),
        );
        let handle = activity.handle();
        let connection = ServingConnectionInfo {
            peer_pin: Some(pin),
            peer_identity: Some(facts.peer_identity),
            enrollment_token: facts.enrollment_token,
            arrived_via_wsl: facts.arrived_via_wsl,
        };
        let router = self
            .controller
            .pairing_router()
            .layer(axum::middleware::from_fn_with_state(
                handle,
                track_incoming_subscriptions,
            ))
            .layer(axum::Extension(ConnectInfo(connection)));
        let cut = match listener_revocation {
            Some(listener_revocation) => {
                ServingConnectionCut::paired(connection_revocation, listener_revocation)
            }
            None => ServingConnectionCut::single(connection_revocation),
        };
        BoundServingConnection {
            router,
            cut,
            activity: ServingPeerActivityGuard {
                _activity: activity,
            },
        }
    }

    /// Returns whether `pin` currently has at least one active bound Serving
    /// connection recorded in peer activity tracking.
    pub fn is_peer_connected(&self, pin: Fingerprint) -> bool {
        self.controller.peers.is_connected(&pin.to_hex())
    }
}

impl PairingAcceptor {
    /// Has `connection`, by the key whose fingerprint is `peer_id`, answer to
    /// that key's revocation: at once, where the key is enrolled or has
    /// withdrawn, or else from the key's next enrollment. A removed key's
    /// connection is let in under its tombstone, so its Server can be told it
    /// is revoked rather than find the connection dropped, and answers to
    /// whatever revocation follows rather than to that tombstone.
    fn answer_to_peer(&self, peer_id: String, connection: &Arc<ConnectionRevocation>) {
        answer_to_peer_maps(
            &self.revocations,
            &self.awaiting_revocation,
            peer_id,
            connection,
        );
    }

    fn spawn_arrival_handshake(
        &mut self,
        arrival: Arrival,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) {
        let arrival_kind = match &arrival.from {
            ArrivedFrom::Direct { .. } => ArrivalKind::Direct,
            ArrivedFrom::Wsl { .. } => ArrivalKind::Wsl,
            ArrivedFrom::Relay(_) => ArrivalKind::Relay,
        };
        let Ok(slot) = self
            .admission
            .admit_reserved_slot(permit, arrival_kind, None)
        else {
            return;
        };
        let tls = self.tls.clone();
        let handshake_timeout = self.handshake_timeout;
        let signer = self.signer.clone();
        let interactive = self.interactive.clone();
        self.handshakes.spawn(async move {
            let now = tokio::time::Instant::now();
            let default_by = now + handshake_timeout;
            let by = arrival.deadline.map_or(default_by, |dl| dl.min(default_by));
            let initial_remaining = by.saturating_duration_since(now);
            if initial_remaining.is_zero() {
                slot.finish_failed(HandshakeFailureKind::TimedOut);
                return Some((
                    Ok(Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "serving handshake budget exhausted before handshake started",
                    ))),
                    arrival.from,
                    arrival.closes_with,
                ));
            }
            let sign_ctx = SignContext::inbound().with_budget(initial_remaining);
            let handshake = match &arrival.from {
                ArrivedFrom::Direct { .. } | ArrivedFrom::Wsl { .. } => {
                    let accept =
                        pq_tls_accept_with_context(&tls.listener, arrival.stream, sign_ctx);
                    match &arrival.closes_with {
                        Some(closing) => tokio::select! {
                            handshake = tokio::time::timeout_at(by, accept) => handshake,
                            () = closing.revoked() => Ok(Err(std::io::Error::new(
                                std::io::ErrorKind::ConnectionAborted,
                                "the Serving listener stopped",
                            ))),
                        },
                        None => tokio::time::timeout_at(by, accept).await,
                    }
                }
                ArrivedFrom::Relay(way) => {
                    // Peek TLS ClientHello ALPN to isolate `shaman-interactive/1`
                    // from ordinary `h2` Serving traffic before any PQ signing.
                    let lazy = tokio_rustls::LazyConfigAcceptor::new(
                        rustls::server::Acceptor::default(),
                        arrival.stream,
                    );
                    let start = match tokio::time::timeout_at(by, lazy).await {
                        Ok(Ok(start)) => start,
                        Ok(Err(err)) => {
                            slot.finish_failed(HandshakeFailureKind::TransportFailed);
                            return Some((Ok(Err(err)), arrival.from, arrival.closes_with));
                        }
                        Err(elapsed) => {
                            slot.finish_failed(HandshakeFailureKind::TimedOut);
                            return Some((Err(elapsed), arrival.from, arrival.closes_with));
                        }
                    };
                    let wants_interactive =
                        start.client_hello().alpn().is_some_and(|mut protocols| {
                            protocols.any(|protocol| protocol == INTERACTIVE_ALPN)
                        });
                    let remaining = by.saturating_duration_since(tokio::time::Instant::now());
                    if remaining.is_zero() {
                        slot.finish_failed(HandshakeFailureKind::TimedOut);
                        return Some((
                            Ok(Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                "serving handshake budget exhausted",
                            ))),
                            arrival.from,
                            arrival.closes_with,
                        ));
                    }
                    if wants_interactive {
                        let coordinator = interactive
                            .lock()
                            .expect("interactive coordinator lock is not poisoned")
                            .clone();
                        if let (Some(coordinator), Ok(relay_addr)) =
                            (coordinator, CanonicalRelayAddress::parse(&**way))
                            && let Ok((channel, tls_stream)) = coordinator
                                .complete_lazy_handshake(&signer, &relay_addr, start, remaining)
                                .await
                        {
                            let _established = slot.into_established();
                            // Release the bounded serving handshake slot immediately
                            // once TLS establishes; the 2-minute interactive exchange
                            // runs on its own task.
                            tokio::spawn(async move {
                                let _ = coordinator
                                    .handle_verified_channel(relay_addr, channel, tls_stream)
                                    .await;
                            });
                        } else {
                            slot.finish_failed(HandshakeFailureKind::TransportFailed);
                        }
                        return None;
                    }
                    let finish = pq_tls_finish_handshake_with_context(
                        start,
                        tls.carried_config.clone(),
                        SignContext::inbound().with_budget(remaining),
                    );
                    tokio::time::timeout_at(by, finish).await
                }
            };
            match &handshake {
                Ok(Ok(_)) => {
                    let _established = slot.into_established();
                }
                Err(_) => slot.finish_failed(HandshakeFailureKind::TimedOut),
                Ok(Err(_)) => slot.finish_failed(HandshakeFailureKind::TransportFailed),
            }
            Some((handshake, arrival.from, arrival.closes_with))
        });
    }

    /// The next connection to finish its TLS handshake, taking more as they
    /// arrive meanwhile while there is room, where it came from, and what
    /// closes it beside its Peer's revocation and Serving stopping.
    async fn handshaken(
        &mut self,
    ) -> (
        TlsStream<Box<dyn ByteStream>>,
        ArrivedFrom,
        Option<Arc<ConnectionRevocation>>,
    ) {
        loop {
            if self.pending_arrival.is_some() {
                // One arrival is already dequeued and waiting for a shared
                // admission slot; pause pulling further arrivals for
                // backpressure while continuing to finish in-flight handshakes.
                tokio::select! {
                    biased;
                    Some(finished) = self.handshakes.join_next(), if !self.handshakes.is_empty() => {
                        match finished {
                            Ok(Some((Ok(Ok(stream)), from, closes_with))) => {
                                return (stream, from, closes_with);
                            }
                            Ok(Some((_, from, _))) => {
                                tracing::debug!(peer = %from, "Serving TLS handshake refused");
                            }
                            Ok(None) | Err(_) => {}
                        }
                    }
                    permit = self.admission.reserve_slot() => {
                        let Some(permit) = permit else {
                            self.pending_arrival = None;
                            while let Some(finished) = self.handshakes.join_next().await {
                                if let Ok(Some((Ok(Ok(stream)), from, closes_with))) = finished {
                                    return (stream, from, closes_with);
                                }
                            }
                            std::future::pending::<()>().await;
                            unreachable!();
                        };
                        if let Some(arrival) = self.pending_arrival.take() {
                            self.spawn_arrival_handshake(arrival, permit);
                        }
                    }
                }
                continue;
            }

            // Idle (no queued arrival): hold ZERO shared admission slots so
            // all 64 slots remain available to QUIC and other arrivals.
            tokio::select! {
                Some(arrival) = self.arrivals.next() => {
                    if let Some(permit) = self.admission.try_reserve_slot() {
                        self.spawn_arrival_handshake(arrival, permit);
                    } else {
                        self.pending_arrival = Some(arrival);
                    }
                }
                Some(finished) = self.handshakes.join_next() => match finished {
                    Ok(Some((Ok(Ok(stream)), from, closes_with))) => {
                        return (stream, from, closes_with);
                    }
                    Ok(Some((_, from, _))) => {
                        tracing::debug!(peer = %from, "Serving TLS handshake refused");
                    }
                    Ok(None) | Err(_) => {}
                },
                // Nothing more will arrive, and no handshake is under way.
                else => std::future::pending().await,
            }
        }
    }
}

impl PairingAcceptor {
    /// The next connection to pass the pinned-key TLS handshake, answering to
    /// its Peer's revocation — and, dialled to the listener, to that
    /// listener's stopping, at once where it has stopped since — and what it
    /// is known by.
    async fn accept(&mut self) -> (RevocableTlsStream, ServingConnectionInfo) {
        let (stream, from, closes_with) = self.handshaken().await;
        let connection_revocation = self.connections.register();
        if let Some(closes_with) = closes_with {
            closes_with.revokes_with_it(&connection_revocation);
        }
        let arrived_via_wsl = matches!(from, ArrivedFrom::Wsl { .. });
        let auth = AuthenticatedPeerConnection::from_server_connection(
            stream.get_ref().1,
            arrived_via_wsl,
        )
        .ok();
        let peer_pin = auth.as_ref().map(AuthenticatedPeerConnection::fingerprint);
        let enrollment_token = auth
            .as_ref()
            .and_then(|conn| conn.enrollment_token().cloned());
        let peer_identity = auth.map(|conn| conn.identity().clone());
        if arrived_via_wsl && let Some(pin) = peer_pin {
            self.wsl_peers
                .lock()
                .expect("WSL peers lock is not poisoned")
                .insert(pin);
        }
        if let Some(peer_id) = peer_pin.map(|pin| pin.to_hex()) {
            self.answer_to_peer(peer_id, &connection_revocation);
        }
        (
            RevocableTlsStream {
                stream,
                from,
                connection_revocation,
            },
            ServingConnectionInfo {
                peer_pin,
                peer_identity,
                enrollment_token,
                arrived_via_wsl,
            },
        )
    }
}

struct RevocableTlsStream {
    stream: TlsStream<Box<dyn ByteStream>>,
    /// Where the connection came from.
    from: ArrivedFrom,
    /// Revoked as every connection is when Serving stops, with its Peer's
    /// revocation, which it answers to from the moment there is one, and,
    /// dialled to the listener, as that listener stops.
    connection_revocation: Arc<ConnectionRevocation>,
}

impl RevocableTlsStream {
    /// Whether this connection carries everything asked over it together, as
    /// its TLS handshake agreed: `None` for one a Relay carried that would
    /// not, which is never served.
    fn multiplexed(&self) -> Option<bool> {
        let multiplexed = self.stream.get_ref().1.alpn_protocol() == Some(MULTIPLEXED);
        match self.from {
            ArrivedFrom::Direct { .. } | ArrivedFrom::Wsl { .. } => Some(multiplexed),
            ArrivedFrom::Relay(_) => multiplexed.then_some(true),
        }
    }

    /// Whether this connection is revoked. A Peer holds connections through
    /// every way it reaches this Server at once, so each answers to the
    /// Peer's revocation through its own, which wakes it alone.
    fn poll_revoked(&self, context: &mut TaskContext<'_>) -> bool {
        self.connection_revocation.poll(context)
    }

    fn revoked_error() -> std::io::Error {
        std::io::Error::new(
            std::io::ErrorKind::ConnectionAborted,
            "Pairing connection was revoked",
        )
    }
}

/// The connections a listener has accepted, each of which can be cut at once:
/// the Serving listener's as it stops, and the local API's as a Server's stop
/// outlasts its deadline.
#[derive(Default)]
pub(crate) struct RevocableConnections {
    revocations: StdMutex<Vec<Weak<ConnectionRevocation>>>,
}

impl RevocableConnections {
    /// Registers a connection just accepted, answering what cuts it.
    pub(crate) fn register(&self) -> Arc<ConnectionRevocation> {
        let revocation = Arc::new(ConnectionRevocation::default());
        let mut revocations = self
            .revocations
            .lock()
            .expect("Serving connection lock is not poisoned");
        revocations.retain(|revocation| revocation.strong_count() > 0);
        revocations.push(Arc::downgrade(&revocation));
        revocation
    }

    /// Cuts every connection registered so far.
    pub(crate) fn revoke_all(&self) {
        let revocations = std::mem::take(
            &mut *self
                .revocations
                .lock()
                .expect("Serving connection lock is not poisoned"),
        );
        for revocation in revocations {
            if let Some(revocation) = revocation.upgrade() {
                revocation.revoke();
            }
        }
    }
}

/// Whether a connection has been cut, waking the task serving it as it is.
#[derive(Default)]
pub(crate) struct ConnectionRevocation {
    revoked: AtomicBool,
    waker: AtomicWaker,
    /// Wakes everything waiting on the revocation as it comes: each of a
    /// listener's handshakes still under way.
    waiting: tokio::sync::Notify,
    /// The revocations revoked with this one: a Peer's revokes each of its
    /// connections', and a listener's each connection dialled to it.
    dependents: StdMutex<Vec<Weak<ConnectionRevocation>>>,
}

impl ConnectionRevocation {
    /// Whether the connection has been cut, waking the task polling it once
    /// it is.
    pub(crate) fn poll(&self, context: &TaskContext<'_>) -> bool {
        self.waker.register(context.waker());
        self.revoked.load(Ordering::Acquire)
    }

    /// Whether this is not yet revoked: for a Peer, whether its key is
    /// enrolled or has withdrawn rather than been removed.
    fn is_live(&self) -> bool {
        !self.revoked.load(Ordering::Acquire)
    }

    /// Waits until this is revoked.
    async fn revoked(&self) {
        let revoked = self.waiting.notified();
        let mut revoked = std::pin::pin!(revoked);
        // Waiting from before the flag is read, so a revocation between the
        // two is not missed.
        revoked.as_mut().enable();
        if !self.is_live() {
            return;
        }
        revoked.await;
    }

    fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
        self.waker.wake();
        self.waiting.notify_waiters();
        let dependents = std::mem::take(
            &mut *self
                .dependents
                .lock()
                .expect("dependent revocation lock is not poisoned"),
        );
        for dependent in dependents {
            if let Some(dependent) = dependent.upgrade() {
                dependent.revoke();
            }
        }
    }

    /// Has `dependent` revoked with this, at once where this already is.
    fn revokes_with_it(&self, dependent: &Arc<ConnectionRevocation>) {
        let mut dependents = self
            .dependents
            .lock()
            .expect("dependent revocation lock is not poisoned");
        if self.revoked.load(Ordering::Acquire) {
            drop(dependents);
            dependent.revoke();
            return;
        }
        dependents.retain(|dependent| dependent.strong_count() > 0);
        dependents.push(Arc::downgrade(dependent));
    }
}

impl AsyncRead for RevocableTlsStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.poll_revoked(context) {
            return Poll::Ready(Err(Self::revoked_error()));
        }
        Pin::new(&mut self.stream).poll_read(context, buffer)
    }
}

impl AsyncWrite for RevocableTlsStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
        buffer: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        if self.poll_revoked(context) {
            return Poll::Ready(Err(Self::revoked_error()));
        }
        Pin::new(&mut self.stream).poll_write(context, buffer)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.poll_revoked(context) {
            return Poll::Ready(Err(Self::revoked_error()));
        }
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.poll_revoked(context) {
            return Poll::Ready(Err(Self::revoked_error()));
        }
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

struct ServingClientEligibility {
    peers: Arc<RwLock<Vec<StoredPeer>>>,
    invites: Arc<StdMutex<InviteLedger>>,
    revocations: Arc<RwLock<HashMap<String, Arc<ConnectionRevocation>>>>,
}

impl std::fmt::Debug for ServingClientEligibility {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ServingClientEligibility")
    }
}

impl ClientEligibility for ServingClientEligibility {
    fn is_eligible(
        &self,
        identity: &CanonicalIdentity,
        enrollment_token: Option<&InviteToken>,
    ) -> bool {
        let pin = identity.fingerprint();
        let invited = enrollment_token.is_some_and(|token| {
            self.invites
                .lock()
                .expect("Invite ledger lock is not poisoned")
                .issued
                .iter()
                .any(|issued| issued.token == *token && issued.admits_to_handshake(pin))
        });
        // Read after the Invites: enrolling records the Peer before it spends
        // the token, so the identity doing so is always found by one or the other.
        let known = self
            .peers
            .read()
            .expect("Peer record lock is not poisoned")
            .iter()
            .any(|peer| peer.pin == pin);
        // A just-revoked pin remains pinned only as a tombstone, allowing the
        // authenticated Serving endpoint to answer 401 on the next health
        // check. That makes revocation distinguishable from a network drop;
        // ordinary unknown identities still fail during mutual TLS before proof.
        let revoked = self
            .revocations
            .read()
            .expect("Peer revocation lock is not poisoned")
            .get(&pin.to_hex())
            .is_some_and(|revocation| revocation.revoked.load(Ordering::Acquire));
        known || invited || revoked
    }
}

/// The version 2 `shaman-v2-` Invite offering `ways`, pinning `identity`'s
/// full 32-byte fingerprint and carrying `token`.
#[cfg(test)]
fn invite_text(
    ways: &[Way],
    identity: &IdentityMaterial,
    token: &InviteToken,
    policy: DirectAddressPolicy,
) -> std::result::Result<String, PairingFailure> {
    let encoded = shaman_pairing::invite_v2::encode_invite_v2_with_policy(
        &shaman_pairing::invite_v2::InviteV2 {
            serving_pin: identity.fingerprint(),
            token: token.clone(),
            hostname: machine_hostname(),
            ways: ways.to_vec(),
        },
        policy,
    )
    .map_err(|err| {
        internal_pairing_failure(anyhow::anyhow!("could not encode v2 invite: {err}"))
    })?;
    Ok(encoded.0)
}

/// The failure of a Pairing operation that needed this Server's identity
/// key and could not get it: worded for the user where the key could not be
/// got from where it is kept, and as any failure of the operation otherwise.
fn identity_failure(error: anyhow::Error) -> PairingFailure {
    match error.downcast_ref::<IdentityKeyUnavailable>() {
        Some(unavailable) => PairingFailure::new(
            SessionErrorCode::IdentityKeyUnavailable,
            unavailable.to_string(),
        )
        .with_identity_problem(unavailable.problem()),
        None => internal_pairing_failure(error),
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, sync::atomic::AtomicBool};

    use hyper::client::conn::http2;

    use super::{peer_access::MOST_ROUTE_DECODES, *};
    use crate::{
        pairing::validate_remote_name,
        protocol::{RedeemInviteRequest, RemoteStatus},
    };

    /// A Peer enrolled with `pin`, holding all there is to hold.
    fn enrolled(id: &str, pin: Fingerprint, name: &str) -> StoredPeer {
        let grant = PeerGrantPreset::Full.grant();
        StoredPeer {
            id: id.to_owned(),
            pin,
            name: name.to_owned(),
            offer: None,
            arrived_via_wsl: false,
            capabilities: grant.capabilities().to_vec(),
            posture_ceiling: grant.posture_ceiling(),
            paired_at: None,
            last_seen_at: None,
            identity: None,
            network_sharing: Default::default(),
            saved_grant: None,
            grant_revision: crate::serving::new_grant_revision(),
            grant_edits: 0,
        }
    }

    fn test_pin(seed: &[u8]) -> Fingerprint {
        Fingerprint::from_bytes(*blake3::hash(seed).as_bytes())
    }

    /// A transport that, once shut, takes nothing in and gives nothing out,
    /// though it stays open — as a Relay or a proxy that stops reading while
    /// its own end goes on answering, its window closed, would.
    struct Valve<S> {
        inner: S,
        shut: Arc<AtomicBool>,
    }

    impl<S: AsyncRead + Unpin> AsyncRead for Valve<S> {
        fn poll_read(
            mut self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            if self.shut.load(Ordering::Acquire) {
                return Poll::Pending;
            }
            Pin::new(&mut self.inner).poll_read(context, buffer)
        }
    }

    impl<S: AsyncWrite + Unpin> AsyncWrite for Valve<S> {
        fn poll_write(
            mut self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
            buffer: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            if self.shut.load(Ordering::Acquire) {
                return Poll::Pending;
            }
            Pin::new(&mut self.inner).poll_write(context, buffer)
        }

        fn poll_flush(
            mut self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
        ) -> Poll<std::io::Result<()>> {
            if self.shut.load(Ordering::Acquire) {
                return Poll::Pending;
            }
            Pin::new(&mut self.inner).poll_flush(context)
        }

        fn poll_shutdown(
            mut self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
        ) -> Poll<std::io::Result<()>> {
            if self.shut.load(Ordering::Acquire) {
                return Poll::Pending;
            }
            Pin::new(&mut self.inner).poll_shutdown(context)
        }
    }

    /// How the two Servers on a connection make sure of each other in a test.
    const TEST_KEEPALIVE: Keepalive = Keepalive {
        interval: tokio::time::Duration::from_millis(50),
        timeout: tokio::time::Duration::from_millis(200),
    };

    /// The Serving side of a joined stream lets its transport go once the
    /// redeeming Server has fallen silent, though what it was sending — an
    /// Attachment's bytes, filling everything on the way — can never be
    /// flushed: HTTP/2's keepalive gives the stream up and then waits on a
    /// graceful close the transport cannot carry, so the transport is dropped
    /// regardless, a bound past that verdict.
    #[tokio::test]
    async fn a_joined_stream_the_serving_side_cannot_flush_is_let_go_once_judged_gone() {
        let (serving_end, redeeming_end) = tokio::io::duplex(64 * 1024);
        let app = Router::new().route(
            "/attachment",
            axum::routing::get(|| async { vec![7_u8; 8 * 1024 * 1024] }),
        );
        let serving = tokio::spawn(serve_together(
            serving_end,
            app,
            TEST_KEEPALIVE,
            tokio::time::Duration::from_secs(5),
        ));
        let shut = Arc::new(AtomicBool::new(false));
        let valve = Valve {
            inner: redeeming_end,
            shut: shut.clone(),
        };
        let (mut sender, connection) = http2::Builder::new(TokioExecutor::new())
            .handshake::<_, Body>(TokioIo::new(valve))
            .await
            .unwrap();
        tokio::spawn(connection);
        let fetching = sender
            .send_request(
                Request::get("https://shaman-server/attachment")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(fetching.status(), StatusCode::OK);

        shut.store(true, Ordering::Release);
        let let_go = tokio::time::timeout(tokio::time::Duration::from_secs(5), serving).await;
        assert!(
            let_go.is_ok(),
            "the Serving side lets go of a joined stream it can neither hear nor flush"
        );
        drop((sender, fetching));
    }

    /// A connection a Relay carried for a join taken up in one stretch of
    /// Serving is dropped once Serving has stopped and started again, while
    /// one carried for the stretch under way is taken.
    #[tokio::test]
    async fn a_connection_carried_for_a_stretch_of_serving_since_ended_is_dropped() {
        use futures_util::FutureExt as _;
        use tokio::io::AsyncReadExt as _;

        let directory = tempfile::tempdir().unwrap();
        let serving = ServingController::for_tests(
            directory.path(),
            IdentityKey::new(directory.path()),
            "http://127.0.0.1:1".to_owned(),
        );
        let settings = |enabled| ServingSettings {
            enabled,
            listener: true,
            port: 0,
            bind_address: std::net::Ipv4Addr::LOCALHOST.into(),
            relays: Vec::new(),
            ..ServingSettings::default()
        };
        // Whether the Serving side took the connection whose far end is
        // `far`: a connection it drops ends there and then.
        let taken = |far: &mut tokio::io::DuplexStream| {
            let mut byte = [0];
            far.read(&mut byte).now_or_never().is_none()
        };

        serving.adopt(settings(true)).await.unwrap();
        let first = serving.serving().borrow().number;
        let (mut far, near) = tokio::io::duplex(64);
        serving.accept_carried(near, first, "https://relay.example.com");
        assert!(taken(&mut far));

        serving.adopt(settings(false)).await.unwrap();
        serving.adopt(settings(true)).await.unwrap();
        let (mut far, near) = tokio::io::duplex(64);
        serving.accept_carried(near, first, "https://relay.example.com");
        assert!(
            !taken(&mut far),
            "a join taken up before Serving stopped is not handed on once it starts again"
        );
        let (mut far, near) = tokio::io::duplex(64);
        serving.accept_carried(
            near,
            serving.serving().borrow().number,
            "https://relay.example.com",
        );
        assert!(taken(&mut far));

        serving.shutdown().await;
    }

    /// The listener opens and closes on its own Setting while Serving
    /// stands: closed, nothing listens where it was by the time the adoption
    /// answers, and every connection dialled to it is let go — one still
    /// handshaking among them — while the stretch of Serving the Relays wait
    /// in, and a connection a Relay carried, stand as they were; opened
    /// again, it listens anew in the same stretch.
    #[tokio::test]
    async fn the_listener_opens_and_closes_on_its_own_leaving_what_relays_carry() {
        use futures_util::FutureExt as _;
        use tokio::io::AsyncReadExt as _;

        let directory = tempfile::tempdir().unwrap();
        let serving = ServingController::for_tests(
            directory.path(),
            IdentityKey::new(directory.path()),
            "http://127.0.0.1:1".to_owned(),
        );
        let settings = |listener| ServingSettings {
            enabled: true,
            listener,
            port: 0,
            bind_address: std::net::Ipv4Addr::LOCALHOST.into(),
            relays: Vec::new(),
            ..ServingSettings::default()
        };
        // Whether the far end of a connection the Serving side took is still
        // open: a connection it lets go ends there and then.
        let open = |far: &mut tokio::io::DuplexStream| {
            let mut byte = [0];
            far.read(&mut byte).now_or_never().is_none()
        };

        serving.adopt(settings(false)).await.unwrap();
        assert_eq!(serving.address(), None, "nothing listens");
        let stretch = *serving.serving().borrow();
        assert!(stretch.serving, "and the Server is Serving all the same");
        let (mut carried, near) = tokio::io::duplex(64);
        serving.accept_carried(near, stretch.number, "https://relay.example.com");
        assert!(open(&mut carried), "a connection a Relay carries is taken");

        serving.adopt(settings(true)).await.unwrap();
        let address = serving.address().expect("the listener opens");
        let mut handshaking = tokio::net::TcpStream::connect(address).await.unwrap();

        // What a Config Document pins of the Relays is nothing the listener
        // follows, so a change of it leaves the listener, and Serving, alone.
        serving
            .adopt(ServingSettings {
                relays: vec!["https://relay.example.com".to_owned()],
                ..settings(true)
            })
            .await
            .unwrap();
        assert_eq!(serving.address(), Some(address), "it listens where it did");
        assert_eq!(*serving.serving().borrow(), stretch, "and Serving stands");

        serving.adopt(settings(false)).await.unwrap();
        assert_eq!(serving.address(), None);
        tokio::net::TcpStream::connect(address)
            .await
            .expect_err("nothing listens where the listener was");
        drop(
            tokio::net::TcpListener::bind(address)
                .await
                .expect("its port is free again"),
        );
        let mut byte = [0];
        assert!(
            matches!(
                tokio::time::timeout(
                    tokio::time::Duration::from_secs(5),
                    handshaking.read(&mut byte)
                )
                .await
                .expect("a connection dialled to the listener is let go with it"),
                Ok(0) | Err(_)
            ),
            "and says nothing"
        );
        assert_eq!(*serving.serving().borrow(), stretch, "Serving stands");
        assert!(
            open(&mut carried),
            "and so does what the Relay carried, still handshaking"
        );

        serving.adopt(settings(true)).await.unwrap();
        let reopened = serving.address().expect("the listener opens again");
        tokio::net::TcpStream::connect(reopened)
            .await
            .expect("and listens");
        assert_eq!(*serving.serving().borrow(), stretch);
        assert!(open(&mut carried));

        serving.shutdown().await;
    }

    /// A connection the listener took and handed on is closed as the
    /// listener closes, though the acceptor — with as many handshakes under
    /// way as it takes, each over a connection a Relay carried that says
    /// nothing — has yet to come to it; what the Relays carried stands.
    #[tokio::test]
    async fn the_listener_closes_a_connection_the_acceptor_has_no_room_for_yet() {
        use futures_util::FutureExt as _;
        use tokio::io::AsyncReadExt as _;

        // Waited on only where the listener or the acceptor fails.
        const STALLED: tokio::time::Duration = tokio::time::Duration::from_secs(60);
        let directory = tempfile::tempdir().unwrap();
        let serving = ServingController::for_tests(
            directory.path(),
            IdentityKey::new(directory.path()),
            "http://127.0.0.1:1".to_owned(),
        )
        // So long that a handshake ends within the test only with its
        // connection, and makes no room for another.
        .with_handshake_timeout(tokio::time::Duration::from_secs(600));
        let settings = |listener| ServingSettings {
            enabled: true,
            listener,
            port: 0,
            bind_address: std::net::Ipv4Addr::LOCALHOST.into(),
            relays: Vec::new(),
            ..ServingSettings::default()
        };
        let open = |far: &mut tokio::io::DuplexStream| {
            let mut byte = [0];
            far.read(&mut byte).now_or_never().is_none()
        };
        serving.adopt(settings(true)).await.unwrap();
        let address = serving.address().expect("the listener opens");
        let stretch = serving.serving().borrow().number;
        let mut carried = Vec::new();
        // The acceptor also dequeues one pending arrival while all
        // handshake slots are occupied. Fill it before dialling so the
        // listener still owns the connection under test.
        for _ in 0..=SERVING_HANDSHAKES_AT_ONCE {
            let (far, near) = tokio::io::duplex(64);
            serving.accept_carried(near, stretch, "https://relay.example.com");
            carried.push(far);
            // The acceptor takes each up before the next arrives.
            tokio::task::yield_now().await;
        }

        let mut dialled = tokio::net::TcpStream::connect(address).await.unwrap();
        let handed_on = async {
            loop {
                let waiting = serving
                    .active
                    .lock()
                    .await
                    .as_ref()
                    .and_then(|running| running.listener.as_ref())
                    .is_some_and(|listening| {
                        listening
                            .waiting
                            .lock()
                            .unwrap()
                            .iter()
                            .any(Dialled::waiting)
                    });
                if waiting {
                    return;
                }
                tokio::time::sleep(tokio::time::Duration::from_millis(1)).await;
            }
        };
        tokio::time::timeout(STALLED, handed_on)
            .await
            .expect("the listener takes the connection and hands it on, untaken");

        serving.adopt(settings(false)).await.unwrap();
        let mut byte = [0];
        assert!(
            matches!(
                tokio::time::timeout(STALLED, dialled.read(&mut byte))
                    .await
                    .expect("the connection closes with the listener"),
                Ok(0) | Err(_)
            ),
            "and says nothing"
        );
        assert!(
            carried.iter_mut().all(open),
            "what the Relays carried stands"
        );

        serving.shutdown().await;
    }

    /// A listener that stops on its own — here finding nothing to hand what
    /// is dialled to it on to — is told as not listening, and why, rather
    /// than left told as listening, and the next adoption of the Settings
    /// opens it anew.
    #[tokio::test]
    async fn a_listener_that_stops_on_its_own_is_told_so_and_opened_anew() {
        // Waited on only where the listener fails to say it stopped.
        const STALLED: tokio::time::Duration = tokio::time::Duration::from_secs(60);
        let directory = tempfile::tempdir().unwrap();
        let serving = ServingController::for_tests(
            directory.path(),
            IdentityKey::new(directory.path()),
            "http://127.0.0.1:1".to_owned(),
        );
        let settings = ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            bind_address: std::net::Ipv4Addr::LOCALHOST.into(),
            relays: Vec::new(),
            ..ServingSettings::default()
        };
        serving.adopt(settings.clone()).await.unwrap();
        let address = serving.address().expect("the listener opens");
        let mut told = serving.listener();
        assert_eq!(*told.borrow_and_update(), ListenerState::Open { address });

        // The acceptor gone, the listener has nothing to hand on to.
        {
            let active = serving.active.lock().await;
            let running = active.as_ref().expect("Serving runs");
            running.task.abort();
            while !running.task.is_finished() {
                tokio::time::sleep(tokio::time::Duration::from_millis(1)).await;
            }
        }
        let _dialled = tokio::net::TcpStream::connect(address).await.unwrap();
        let stopped = tokio::time::timeout(
            STALLED,
            told.wait_for(|state| *state != ListenerState::Open { address }),
        )
        .await
        .expect("the listener says it stopped")
        .expect("the Server still tells how its listener stands")
        .clone();
        assert_eq!(
            stopped,
            ListenerState::Failed {
                reason: "it stopped on its own".to_owned()
            }
        );
        assert_eq!(serving.address(), None);

        serving.adopt(settings.clone()).await.unwrap();
        let reopened = serving.address().expect("the next adoption opens it anew");
        assert_eq!(
            *serving.listener().borrow(),
            ListenerState::Open { address: reopened }
        );

        serving.shutdown().await;
    }

    #[test]
    fn a_peer_is_named_as_it_names_itself_where_a_reader_can_be_shown_that_and_no_other_is() {
        let id = "ab12cd34ef567890";
        let named = |hostname: Option<&str>, others: &[&str]| {
            peer_name(hostname, id, others.iter().copied())
        };
        assert_eq!(named(Some("  laptop "), &[]), "laptop");
        for unshown in [
            None,
            Some(""),
            Some("   "),
            Some("everywhere"),
            Some("Everywhere"),
            Some("lap\ttop"),
            Some("lap\u{202e}pot"),
            Some("lap\u{200b}top"),
        ] {
            assert_eq!(named(unshown, &[]), "peer ab12cd34", "{unshown:?}");
        }
        assert_eq!(
            named(Some(&"n".repeat(MAX_PEER_NAME_CHARS)), &[]),
            "n".repeat(MAX_PEER_NAME_CHARS)
        );
        assert_eq!(
            named(Some(&"n".repeat(MAX_PEER_NAME_CHARS + 1)), &[]),
            "peer ab12cd34",
            "a name too long to show is no name"
        );
        assert_eq!(
            named(Some("laptop"), &["desktop", "LAPTOP"]),
            "laptop (ab12cd34)",
            "a name another Peer goes by, in any case, is told apart by the fingerprint"
        );
        // Nothing a reader cannot see stands in a name: no formatting or
        // otherwise default-ignorable character, however unusual.
        for unshown in [
            "lap\u{ad}top",
            "lap\u{2064}top",
            "lap\u{e0001}top",
            "lap\u{180e}top",
        ] {
            assert_eq!(named(Some(unshown), &[]), "peer ab12cd34", "{unshown:?}");
        }
        // Names are told apart as a reader tells them apart: by Unicode case
        // folding, however the letters are composed.
        assert_eq!(named(Some("Åsa"), &["åsa"]), "Åsa (ab12cd34)");
        assert_eq!(
            named(Some("Stra\u{df}e"), &["STRASSE"]),
            "Stra\u{df}e (ab12cd34)"
        );
        assert_eq!(
            named(Some("cafe\u{301}"), &["caf\u{e9}"]),
            "caf\u{e9} (ab12cd34)"
        );
        // A told-apart name another Peer already goes by is told apart
        // further, by more of the fingerprint.
        assert_eq!(
            named(Some("laptop"), &["laptop", "laptop (ab12cd34)"]),
            "laptop (ab12cd34ef56)"
        );
        // And told apart, it never runs past the longest name: the name gives
        // way, never what tells it apart.
        let long = "n".repeat(MAX_PEER_NAME_CHARS);
        let told_apart = named(Some(&long), &[long.as_str()]);
        assert_eq!(told_apart.chars().count(), MAX_PEER_NAME_CHARS);
        assert!(told_apart.ends_with(" (ab12cd34)"), "{told_apart}");
    }

    #[test]
    fn only_an_act_whose_operation_judges_its_author_takes_one_from_a_peer() {
        for (method, path) in [
            (Method::POST, "/v1/workspaces/description"),
            (Method::POST, "/v1/workspaces/clone"),
            (Method::POST, "/v1/sessions/0198b27e/prompts"),
            (Method::POST, "/v1/sessions/0198b27e/interrupt"),
            (Method::POST, "/v1/sessions/0198b27e/settlement"),
            (Method::POST, "/v1/sessions/0198b27e/move"),
            (
                Method::POST,
                "/v1/sessions/0198b27e/questionnaires/0198b27f",
            ),
        ] {
            assert!(takes_an_author(&method, path), "{method} {path}");
        }
        for (method, path) in [
            (Method::GET, "/v1/sessions"),
            // A Sidekick begins no Session on a Remote, nor prepares a
            // Worktree for one there: it spawns brokered Subagents.
            (Method::POST, "/v1/sessions"),
            (Method::POST, "/v1/checkouts/prepare"),
            (Method::POST, "/v1/brokered-subagents"),
            (Method::POST, "/v1/sessions/0198b27e/delegations"),
            (Method::DELETE, "/v1/sessions/0198b27e"),
            (
                Method::POST,
                "/v1/sessions/0198b27e/approvals/0198b27f/decision",
            ),
            (Method::POST, "/v1/sessions/0198b27e/approval-posture"),
            (Method::POST, "/v1/sessions/0198b27e/agent-selection"),
            (
                Method::POST,
                "/v1/sessions/0198b27e/prompts/0198b27f/cancel",
            ),
            (Method::POST, "/v1/workspaces/icon"),
            (Method::POST, "/v1/settings"),
            (Method::POST, "/v1/checkouts/remove"),
        ] {
            assert!(!takes_an_author(&method, path), "{method} {path}");
        }
    }

    /// What a Remote's Usage Metrics and Insights take is their own to be
    /// given, apart from its Sessions, and neither is a Sidekick's act.
    #[test]
    fn a_peer_reads_usage_metrics_by_a_capability_of_their_own() {
        for path in ["/v1/usage-metrics", "/v1/usage-metrics/insights"] {
            assert_eq!(
                peer_route_class(&Method::POST, path),
                PeerRouteClass::Api(PeerAccess::Requires(PeerCapability::UsageRead)),
                "{path}"
            );
            assert!(!takes_an_author(&Method::POST, path), "{path}");
        }
    }

    #[test]
    fn a_route_is_classed_by_what_it_means_however_it_is_spelled() {
        for (method, spelled) in [
            (Method::GET, "/v1/%70airing/remotes"),
            (Method::GET, "/v1/pa%69ring/offers"),
            (Method::GET, "/V1/pairing/remotes"),
            (Method::GET, "/v1/PAIRING/offers"),
            (Method::GET, "/v1//pairing/offers"),
            (Method::GET, "//v1/pairing/peers"),
            (Method::GET, "/%2576%31/pairing/peers"),
            (Method::GET, "/v1%2Fpairing%2Fpeers"),
            (Method::GET, "/v1/pairing/"),
            (Method::GET, "/v1/sessions/../pairing/peers"),
            (Method::GET, "/V1/RELAYS"),
            (Method::GET, "/v1/%72elays/x"),
            (Method::GET, "/v1/remotes"),
            (Method::GET, "/v1/remotes/attic/v1/sessions"),
            (Method::POST, "/V1/Remotes/attic/v1/sessions"),
            (Method::GET, "/v1/%72emotes/attic/v1/sessions"),
            (Method::GET, "/v1/remotes%2fattic%2Fv1/sessions"),
            (Method::GET, "/v1%252fremotes/attic/v1/sessions"),
            (Method::GET, "/v1/sessions/%2e%2e/remotes/attic/health"),
            (Method::GET, "/v1/./remotes//attic/health"),
            (Method::GET, "/v1/providers"),
            (Method::GET, "/v1/providers/registry"),
            (Method::POST, "/v1/providers/registry/gemini/install"),
            (Method::POST, "/v1/providers/registry/gemini/update"),
            (Method::DELETE, "/v1/providers/registry/gemini"),
            (Method::PUT, "/v1/providers/manual/my-acp"),
            (Method::DELETE, "/v1/providers/manual/my-acp"),
            (Method::GET, "/V1/PROVIDERS"),
            (Method::GET, "/v1/%70roviders/registry"),
            (Method::GET, "/v1/sessions/../providers"),
            (Method::GET, "/v1/EVENTS"),
            (Method::GET, "/v1/%6Fnboarded"),
            (Method::POST, "/V1/settings"),
            (Method::POST, "/v1/%73ettings"),
            (Method::POST, "/v1/settings/"),
            (Method::POST, "/v1/server//stop"),
        ] {
            assert!(
                peer_route_class(&method, spelled) == PeerRouteClass::Administration,
                "{method} {spelled}"
            );
        }
        // What neither administers the Server nor is named for a Peer is no
        // route of its own, however it is spelled.
        for (method, route) in [
            (Method::GET, "/v1/settings"),
            (Method::DELETE, "/v1/sessions"),
            (Method::GET, "/v1/sessions/abc/subagents"),
            (Method::GET, "/V1/sessions"),
            (Method::GET, "/v1/%73essions"),
            (Method::GET, "/v1/a-route-added-since"),
        ] {
            assert_eq!(
                peer_route_class(&method, route),
                PeerRouteClass::Unserved,
                "{method} {route}"
            );
        }
        // A segment naming a value is whatever it names.
        assert_eq!(
            peer_route_class(&Method::HEAD, "/v1/sessions/Session%20One/events"),
            PeerRouteClass::Api(PeerAccess::Requires(PeerCapability::SessionsRead)),
        );
    }

    /// `route` as a Peer would ask it, each segment that names a value given
    /// one, and a route answering every method asked by `GET`.
    fn asked(route: &crate::route_table::Served) -> (Method, String) {
        let method = match route.method.as_str() {
            "ANY" => Method::GET,
            method => Method::from_bytes(method.as_bytes()).expect("a method"),
        };
        let path = route
            .path
            .split('/')
            .map(|segment| match segment {
                "{*path}" => "v1/sessions",
                segment if segment.starts_with('{') => "0198b27e",
                segment => segment,
            })
            .collect::<Vec<_>>()
            .join("/");
        (method, path)
    }

    fn schema_routes(section: &str) -> std::collections::BTreeSet<String> {
        shaman_pairing_wire::pairing_wire()[section]
            .as_object()
            .expect("the schema holds its routes")
            .keys()
            .cloned()
            .collect()
    }

    /// Every route this Server's API serves is classed one way: named for a
    /// Peer with the Capability it takes, which the Pairing wire's schema then
    /// holds, or its administration. One added and left out of both fails
    /// here, and reads to a Peer as no route at all.
    #[test]
    fn every_route_served_is_a_peers_by_a_capability_on_the_pairing_wire_or_administration() {
        use std::collections::BTreeSet;

        let named: BTreeSet<String> = peer_access::PEER_ROUTES
            .iter()
            .map(|(method, path, _)| format!("{method} {path}"))
            .collect();
        assert_eq!(
            named.len(),
            peer_access::PEER_ROUTES.len(),
            "each route is named once"
        );

        let mut asked_by_peers = BTreeSet::new();
        for route in crate::server::served_api_routes() {
            let (method, path) = asked(route);
            match peer_route_class(&method, &path) {
                PeerRouteClass::Api(access) => {
                    let own = peer_access::PEER_ROUTES
                        .iter()
                        .find(|(method, path, _)| format!("{method} {path}") == route.named());
                    assert_eq!(
                        own.map(|(_, _, access)| *access),
                        Some(access),
                        "{} is judged as itself, and as no other route",
                        route.named()
                    );
                    asked_by_peers.insert(route.named());
                }
                PeerRouteClass::Administration => {}
                class @ (PeerRouteClass::LoopbackOnly | PeerRouteClass::Unserved) => panic!(
                    "{} is {class:?}: name it in src/serving/peer_access.rs with the Capability \
                     it takes of a Peer, or as this Server's administration",
                    route.named()
                ),
            }
        }
        assert_eq!(asked_by_peers, named, "the Server serves what is named");
        assert_eq!(
            schema_routes("api"),
            named,
            "the Pairing wire's schema holds each; give one added its entry in \
             crates/shaman-pairing-wire/src/pairing.rs"
        );
    }

    /// How many routes take each Capability, as ADR-0106 and ADR-0114 count
    /// them: a route acting on a Session through GitHub takes two.
    #[test]
    fn each_capability_lets_a_peer_ask_the_routes_it_is_known_by() {
        let taking = |capability| {
            peer_access::PEER_ROUTES
                .iter()
                .filter(|(_, _, takes)| takes.takes(capability))
                .count()
        };
        let enrolled = peer_access::PEER_ROUTES
            .iter()
            .filter(|(_, _, takes)| *takes == PeerAccess::Enrolled)
            .count();
        assert_eq!(enrolled, 1);
        for (capability, routes) in [
            (PeerCapability::SessionsRead, 28),
            (PeerCapability::FilesystemRead, 2),
            (PeerCapability::UsageRead, 2),
            (PeerCapability::ForgeRead, 24),
            (PeerCapability::ForgeWrite, 8),
            (PeerCapability::SessionsOperate, 41),
            (PeerCapability::AgentsRemote, 6),
        ] {
            assert_eq!(taking(capability), routes, "{capability:?}");
        }
        let both = peer_access::PEER_ROUTES
            .iter()
            .filter(|(_, _, takes)| matches!(takes, PeerAccess::RequiresBoth(..)))
            .count();
        assert_eq!(both, 7);
    }

    /// Every route of pull requests — a Worktree's status and its branch's
    /// pull request, resolving and checking one out, a Session's links, and
    /// many pull requests read together — is the Session API a Peer asks as
    /// its own Client does, served and held to the Pairing wire's schema.
    #[test]
    fn a_peer_asks_of_pull_requests_as_its_own_client_does() {
        use crate::protocol::{
            GIT_BRANCH_PR_STATUS_PATH, GIT_CHECKOUT_PR_PATH, GIT_RESOLVE_PR_PATH,
            GIT_WORKING_TREE_STATUS_PATH, PULL_REQUEST_CI_LOGS_PATH,
            PULL_REQUEST_LINKED_SESSIONS_PATH, PULL_REQUEST_LIST_PATH, PULL_REQUEST_READ_PATH,
            PULL_REQUEST_STATUSES_PATH,
        };
        let held = schema_routes("api");
        let served = crate::server::served_api_routes();
        let routes = [
            (Method::POST, GIT_WORKING_TREE_STATUS_PATH),
            (Method::POST, GIT_BRANCH_PR_STATUS_PATH),
            (Method::POST, GIT_RESOLVE_PR_PATH),
            (Method::POST, GIT_CHECKOUT_PR_PATH),
            (Method::POST, PULL_REQUEST_LINKED_SESSIONS_PATH),
            (Method::POST, PULL_REQUEST_STATUSES_PATH),
            (Method::POST, PULL_REQUEST_READ_PATH),
            (Method::POST, PULL_REQUEST_LIST_PATH),
            (Method::POST, PULL_REQUEST_CI_LOGS_PATH),
            (Method::POST, crate::protocol::WORKFLOW_READ_PATH),
            (Method::POST, "/v1/sessions/{session_id}/pull-requests"),
            (Method::DELETE, "/v1/sessions/{session_id}/pull-requests"),
            (
                Method::PUT,
                crate::protocol::SESSION_PULL_REQUEST_WATCH_PATH,
            ),
            (
                Method::DELETE,
                crate::protocol::SESSION_PULL_REQUEST_WATCH_PATH,
            ),
        ];
        for (method, path) in routes {
            let route = served
                .iter()
                .find(|route| route.path == path && asked(route).0 == method)
                .unwrap_or_else(|| panic!("{method} {path} is not served"));
            let (method, asked_path) = asked(route);
            assert!(
                matches!(
                    peer_route_class(&method, &asked_path),
                    PeerRouteClass::Api(_)
                ),
                "{method} {path}"
            );
            assert!(held.contains(&route.named()), "{route:?}");
        }
    }

    /// Every route of stacked git actions, and of the copy written for them,
    /// is the Session API a Peer asks as its own Client does, served and held
    /// to the Pairing wire's schema.
    #[test]
    fn a_peer_asks_for_git_actions_as_its_own_client_does() {
        use crate::protocol::{
            GIT_GENERATE_COMMIT_MESSAGE_PATH, GIT_GENERATE_PR_DRAFT_PATH,
            GIT_STACKED_ACTION_CANCEL_PATH, GIT_STACKED_ACTION_EVENTS_PATH,
            GIT_STACKED_ACTIONS_PATH,
        };
        let held = schema_routes("api");
        let served = crate::server::served_api_routes();
        for (method, path) in [
            (Method::POST, GIT_GENERATE_COMMIT_MESSAGE_PATH),
            (Method::POST, GIT_GENERATE_PR_DRAFT_PATH),
            (Method::POST, GIT_STACKED_ACTIONS_PATH),
            (Method::GET, GIT_STACKED_ACTION_EVENTS_PATH),
            (Method::POST, GIT_STACKED_ACTION_CANCEL_PATH),
        ] {
            let route = served
                .iter()
                .find(|route| route.path == path && asked(route).0 == method)
                .unwrap_or_else(|| panic!("{method} {path} is not served"));
            let (method, asked_path) = asked(route);
            assert!(
                matches!(
                    peer_route_class(&method, &asked_path),
                    PeerRouteClass::Api(_)
                ),
                "{method} {path}"
            );
            assert!(held.contains(&route.named()), "{route:?}");
        }
    }

    /// The five routes a Peer drives the remote brokered Subagents it owns
    /// here by (ADR-0095) are the Session API a Peer may ask: each is served,
    /// let through to a Peer, and held to the Pairing wire's schema.
    #[test]
    fn every_route_a_peer_drives_its_remote_subagents_by_is_served_to_it_and_on_the_pairing_wire() {
        use crate::protocol::{
            BROKERED_DELEGATIONS_PATH, BROKERED_EVENTS_PATH, BROKERED_READING_PATH,
            BROKERED_SUBAGENTS_PATH, REMOTE_PARENT_POSTURE_PATH,
        };

        let served = crate::server::served_api_routes();
        let held = schema_routes("api");
        for (method, path) in [
            (Method::POST, BROKERED_SUBAGENTS_PATH),
            (Method::GET, BROKERED_READING_PATH),
            (Method::POST, BROKERED_DELEGATIONS_PATH),
            (Method::PUT, REMOTE_PARENT_POSTURE_PATH),
            (Method::GET, BROKERED_EVENTS_PATH),
        ] {
            let named = format!("{method} {path}");
            let route = served
                .iter()
                .find(|route| route.named() == named)
                .unwrap_or_else(|| panic!("{named} is served"));
            assert!(
                held.contains(&named),
                "{named} is held in crates/shaman-pairing-wire/src/pairing.rs"
            );
            let (method, path) = asked(route);
            assert_eq!(
                peer_route_class(&method, &path),
                PeerRouteClass::Api(PeerAccess::Requires(PeerCapability::AgentsRemote)),
                "{method} {path}"
            );
        }
    }

    /// Which key a Server proves itself by is for its own machine alone to
    /// say: every route its API serves beneath `/v1/server/identity` is its
    /// administration, refused to a Peer, and so none is on the Pairing wire
    /// (ADR-0096).
    #[test]
    fn every_identity_route_the_server_serves_is_administration_off_the_pairing_wire() {
        let held = schema_routes("api");
        let identity: Vec<_> = crate::server::served_api_routes()
            .iter()
            .filter(|route| route.path.starts_with("/v1/server/identity"))
            .collect();
        for (method, path) in [
            ("GET", "/v1/server/identity"),
            ("POST", "/v1/server/identity/fallback"),
            ("DELETE", "/v1/server/identity/fallback"),
            ("POST", "/v1/server/identity/rotate"),
            ("POST", "/v1/server/identity/reset"),
            ("POST", "/v1/server/identity/software-notice-dismiss"),
        ] {
            assert!(
                identity
                    .iter()
                    .any(|route| route.method == method && route.path == path),
                "{method} {path} is served: {identity:?}"
            );
        }
        for route in identity {
            let (method, path) = asked(route);
            assert!(
                peer_route_class(&method, &path) == PeerRouteClass::Administration,
                "{method} {path}"
            );
            assert!(!held.contains(&route.named()), "{route:?}");
        }
    }

    /// Which Providers a Server hosts is set up on that Server alone: every
    /// route its API serves beneath `/v1/providers` is its administration,
    /// refused to a Peer, and so none is on the Pairing wire (ADR-0091).
    #[test]
    fn every_provider_route_the_server_serves_is_administration_off_the_pairing_wire() {
        let held = schema_routes("api");
        let providers: Vec<_> = crate::server::served_api_routes()
            .iter()
            .filter(|route| {
                route.path == "/v1/providers" || route.path.starts_with("/v1/providers/")
            })
            .collect();
        for (method, path) in [
            ("GET", "/v1/providers"),
            ("GET", "/v1/providers/registry"),
            ("POST", "/v1/providers/registry/{id}/install"),
            ("POST", "/v1/providers/registry/{id}/update"),
            ("DELETE", "/v1/providers/registry/{id}"),
            ("PUT", "/v1/providers/manual/{id}"),
            ("DELETE", "/v1/providers/manual/{id}"),
        ] {
            assert!(
                providers
                    .iter()
                    .any(|route| route.method == method && route.path == path),
                "{method} {path} is served: {providers:?}"
            );
        }
        for route in providers {
            let (method, path) = asked(route);
            assert!(
                peer_route_class(&method, &path) == PeerRouteClass::Administration,
                "{method} {path}"
            );
            assert!(!held.contains(&route.named()), "{route:?}");
        }
        assert!(
            !held.iter().any(|route| route.contains("/v1/providers")),
            "{held:?}"
        );
    }

    /// A Pairing reaches a Serving Server's own work and never its Remotes:
    /// the route to them is refused to a Peer, and so is not on the Pairing
    /// wire (ADR-0105).
    #[test]
    fn the_route_to_a_servers_own_remotes_is_administration_off_the_pairing_wire() {
        let remotes: Vec<_> = crate::server::served_api_routes()
            .iter()
            .filter(|route| route.path.starts_with("/v1/remotes"))
            .collect();
        assert!(!remotes.is_empty(), "a Client reaches a Remote by it");
        for route in remotes {
            let (method, path) = asked(route);
            assert!(
                peer_route_class(&method, &path) == PeerRouteClass::Administration,
                "{method} {path}"
            );
        }
        assert!(
            !schema_routes("api")
                .iter()
                .any(|route| route.contains("/v1/remotes"))
        );
    }

    /// An update replaces this machine's Shaman alone: every route its API
    /// serves beneath `/v1/update` is its administration, refused to a Peer
    /// however it is spelled, and so none is on the Pairing wire (ADR-0099).
    #[test]
    fn every_update_route_the_server_serves_is_administration_off_the_pairing_wire() {
        let held = schema_routes("api");
        let updates: Vec<_> = crate::server::served_api_routes()
            .iter()
            .filter(|route| route.path == "/v1/update" || route.path.starts_with("/v1/update/"))
            .collect();
        for (method, path) in [
            ("GET", "/v1/update"),
            ("POST", "/v1/update/check"),
            ("POST", "/v1/update/stage"),
            ("GET", "/v1/update/release-notes"),
            ("POST", "/v1/update/snooze"),
            ("POST", "/v1/update/apply"),
            ("POST", "/v1/update/rollback-notice/claim"),
        ] {
            assert!(
                updates
                    .iter()
                    .any(|route| route.method == method && route.path == path),
                "{method} {path} is served: {updates:?}"
            );
            let uri: axum::http::Uri = path.parse().unwrap();
            assert!(
                !a_peer_may_ask(&method.parse().unwrap(), &uri),
                "{method} {path}"
            );
        }
        assert_eq!(updates.len(), 7, "{updates:?}");
        for route in updates {
            let (method, path) = asked(route);
            assert!(
                peer_route_class(&method, &path) == PeerRouteClass::Administration,
                "{method} {path}"
            );
            assert!(!held.contains(&route.named()), "{route:?}");
        }
        for spelled in ["/v1/%75pdate/apply", "/V1/UPDATE", "//v1/update/./check"] {
            assert!(
                !a_peer_may_ask(&Method::POST, &spelled.parse().unwrap()),
                "{spelled}"
            );
        }
        assert!(
            !held.iter().any(|route| route.contains("/v1/update")),
            "{held:?}"
        );
    }

    /// A Peer reads how this Server's Forge Hosts stand, redacted, and the
    /// images they serve, with this Server's own credentials; everything of
    /// their configuration and credentials is this Server's administration,
    /// refused to a Peer however it is spelled, and none of it is on the
    /// Pairing wire (ADR-0109).
    #[test]
    fn a_peer_reads_forge_status_and_media_and_never_administers_a_forge_host() {
        let held = schema_routes("api");
        let forge: Vec<_> = crate::server::served_api_routes()
            .iter()
            .filter(|route| route.path.starts_with("/v1/forge"))
            .collect();
        let mut administered = 0;
        for route in &forge {
            let (method, path) = asked(route);
            let api = route.path == crate::protocol::FORGE_STATUS_PATH
                || route.path == crate::protocol::FORGE_MEDIA_PATH;
            if api {
                assert!(
                    matches!(peer_route_class(&method, &path), PeerRouteClass::Api(_)),
                    "{method} {path}"
                );
                assert!(held.contains(&route.named()), "{route:?}");
            } else {
                administered += 1;
                assert!(
                    peer_route_class(&method, &path) == PeerRouteClass::Administration,
                    "{method} {path}"
                );
                assert!(!held.contains(&route.named()), "{route:?}");
            }
        }
        assert_eq!(forge.len(), 9, "{forge:?}");
        assert_eq!(administered, 7);
        for (method, spelled) in [
            (Method::GET, "/v1/%66orge/hosts"),
            (Method::PUT, "/V1/FORGE/HOSTS/github.com/token"),
            (Method::GET, "/v1/forge/status/../hosts"),
            (Method::POST, "/v1/forge//hosts/github.com/recheck"),
            (Method::GET, "/v1/forge"),
        ] {
            assert!(
                peer_route_class(&method, spelled) == PeerRouteClass::Administration,
                "{method} {spelled}"
            );
        }
    }

    /// The schema names exactly the routes the Serving listener answers.
    #[test]
    fn the_pairing_wire_schema_holds_every_route_of_the_serving_listener() {
        let served: std::collections::BTreeSet<String> = listener_routes()
            .served()
            .iter()
            .map(crate::route_table::Served::named)
            .collect();
        assert_eq!(served, schema_routes("listener"));
    }

    /// However deep a path is encoded, deciding what it means takes a few passes:
    /// one still encoded past them is refused, whatever it would come to mean, so
    /// a route a Peer may ask spelled so is refused rather than decoded at length.
    #[test]
    fn a_path_still_encoded_past_a_few_passes_is_refused() {
        let encoded = |path: &str, passes: usize| {
            (0..passes).fold(path.to_owned(), |path, _| path.replace('%', "%25"))
        };
        let allowed = "/v1/workspace%73";
        assert!(
            peer_route_class(&Method::GET, &encoded(allowed, MOST_ROUTE_DECODES - 1))
                == PeerRouteClass::Unserved,
            "as far as a few passes go, it means no administration"
        );
        assert!(
            peer_route_class(&Method::GET, &encoded(allowed, MOST_ROUTE_DECODES))
                == PeerRouteClass::Administration,
            "a route a Peer may ask is refused, encoded past them"
        );
        // A long one at a Peer's reach, which would come to mean a route it may
        // ask if it were decoded to its end: at one layer for each pass, as many
        // passes as there are layers.
        let long = format!("/v1/workspace%{}73", "25".repeat(30_000));
        assert!(
            peer_route_class(&Method::GET, &long) == PeerRouteClass::Administration,
            "it is refused undecoded"
        );
    }

    /// The local Session API as the Serving listener forwards to it, which
    /// answers every request by recording the headers it arrived with.
    async fn recording_local_api() -> (String, tokio::sync::mpsc::UnboundedReceiver<HeaderMap>) {
        let (seen, arrived) = tokio::sync::mpsc::unbounded_channel();
        let app = axum::Router::new().fallback(move |request: Request<Body>| {
            let seen = seen.clone();
            async move {
                let _ = seen.send(request.headers().clone());
                StatusCode::OK
            }
        });
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind the local API");
        let address = listener.local_addr().expect("read the local API's address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}"), arrived)
    }

    /// What a Session API standing in for this Server's own answers a
    /// listing with.
    fn local_listing() -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "sessions": vec![serde_json::json!({"title": "Map the workspace"}); 200]
        }))
        .expect("encode a listing")
    }

    /// A Session API standing in for this Server's own, telling the headers
    /// of each request it is carried: a listing on `/v1/sessions`, an image's
    /// bytes on an Attachment, and on a Session's events an event stream of
    /// whatever pieces the test sends it.
    async fn answering_local_api() -> (
        String,
        tokio::sync::mpsc::UnboundedReceiver<HeaderMap>,
        tokio::sync::mpsc::UnboundedSender<Bytes>,
    ) {
        let (seen, arrived) = tokio::sync::mpsc::unbounded_channel();
        let (events, pieces) = tokio::sync::mpsc::unbounded_channel::<Bytes>();
        let pieces = Arc::new(StdMutex::new(Some(pieces)));
        let app = axum::Router::new().fallback(move |request: Request<Body>| {
            let seen = seen.clone();
            let pieces = pieces.clone();
            async move {
                let _ = seen.send(request.headers().clone());
                let path = request.uri().path();
                if path == "/v1/sessions" {
                    (
                        [(header::CONTENT_TYPE, "application/json")],
                        local_listing(),
                    )
                        .into_response()
                } else if path.starts_with("/v1/attachments/") {
                    ([(header::CONTENT_TYPE, "image/png")], b"\x89PNG".repeat(64)).into_response()
                } else {
                    let pieces = pieces
                        .lock()
                        .expect("the pieces lock is not poisoned")
                        .take()
                        .expect("one event stream is asked for");
                    let stream = stream::unfold(pieces, |mut pieces| async move {
                        let piece = pieces.recv().await?;
                        Some((Ok::<_, std::convert::Infallible>(piece), pieces))
                    });
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        Body::from_stream(stream),
                    )
                        .into_response()
                }
            }
        });
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind the local API");
        let address = listener.local_addr().expect("read the local API's address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}"), arrived, events)
    }

    /// A stop gives up a Peer's request whose rest does not arrive, whose
    /// connection to this Server's own API would hold the stop up, and leaves
    /// one that arrived whole to be answered.
    #[tokio::test]
    async fn a_stop_gives_up_a_request_yet_to_arrive_whole_and_no_other() {
        let (begun, mut asked) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (read, mut bodies) = tokio::sync::mpsc::unbounded_channel();
        let answer = Arc::new(tokio::sync::Notify::new());
        let held = answer.clone();
        let app = axum::Router::new().fallback(move |request: Request<Body>| {
            let (begun, read, held) = (begun.clone(), read.clone(), held.clone());
            async move {
                let _ = begun.send(());
                let body = axum::body::to_bytes(request.into_body(), usize::MAX).await;
                let whole = body.is_ok();
                let _ = read.send(body.ok());
                if whole {
                    held.notified().await;
                }
                StatusCode::OK
            }
        });
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind the local API");
        let address = listener.local_addr().expect("read the local API's address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let data = tempfile::tempdir().expect("create a data directory");
        let controller = ServingController::for_tests(
            data.path(),
            IdentityKey::new(data.path()),
            format!("http://{address}"),
        )
        .with_arrival_grace(std::time::Duration::from_millis(20));
        let carry = |body: Body| {
            let controller = controller.clone();
            tokio::spawn(async move {
                let request = Request::post("/v1/workspaces/resolve")
                    .header(header::CONTENT_LENGTH, 8)
                    .body(body)
                    .expect("a Peer's request");
                forward_to_local_api(
                    controller.local_api.as_ref().expect("a local API"),
                    request,
                    HeaderMap::new(),
                    false,
                    None::<std::future::Ready<()>>,
                    controller.arrival_overdue(),
                )
                .await
            })
        };
        let soon = std::time::Duration::from_secs(10);

        let whole = carry(Body::from("complete"));
        assert_eq!(
            tokio::time::timeout(soon, bodies.recv()).await.unwrap(),
            Some(Some(Bytes::from_static(b"complete")))
        );
        let half = carry(Body::from_stream(
            stream::iter([Ok::<_, std::convert::Infallible>(Bytes::from_static(
                b"half",
            ))])
            .chain(stream::pending()),
        ));
        for _ in 0..2 {
            tokio::time::timeout(soon, asked.recv()).await.unwrap();
        }
        assert!(!half.is_finished(), "nothing is given up before the stop");

        controller.stop_awaiting_requests();
        let given_up = tokio::time::timeout(soon, half)
            .await
            .expect("the stop gives it up")
            .unwrap()
            .expect_err("it was never answered");
        assert_eq!(given_up.code, SessionErrorCode::PairingConnectionFailed);
        assert_eq!(
            tokio::time::timeout(soon, bodies.recv())
                .await
                .expect("the local API hears that no more comes"),
            Some(None)
        );
        assert!(!whole.is_finished());
        answer.notify_one();
        let answered = tokio::time::timeout(soon, whole).await.unwrap().unwrap();
        assert_eq!(
            answered.map(|answer| answer.status()).ok(),
            Some(StatusCode::OK)
        );
    }

    /// The listener gzips what this Server's own API answers a Peer that asks
    /// — every JSON answer, and an event stream flushed after every piece,
    /// keep-alives included, so each arrives with nothing sent after it — and
    /// answers a Peer that does not ask, or an Attachment's bytes, as they
    /// came. The coding asked for is the listener's own: this Server's API
    /// never hears of it.
    #[tokio::test]
    async fn the_listener_gzips_what_a_peer_asks_for_and_takes_the_ask_for_itself() {
        let data = tempfile::tempdir().expect("create a data directory");
        let (base_url, mut arrived, events) = answering_local_api().await;
        let controller =
            ServingController::for_tests(data.path(), IdentityKey::new(data.path()), base_url);
        let pin = test_pin(b"the peer's public key");
        controller
            .peers
            .write()
            .push(enrolled("ab12cd34ef567890", pin, "laptop"));
        let state = ServingState {
            controller,
            hostname: "workstation".to_owned(),
            protocol: PairingProtocol::CURRENT,
        };
        let ask = |path: &str, accept_encoding: Option<&str>| {
            let mut request = Request::builder()
                .method(Method::GET)
                .uri(format!("{PEER_API_PREFIX}{path}"))
                .header(PAIRING_PROTOCOL_HEADER, crate::protocol::PROTOCOL_VERSION);
            if let Some(accept_encoding) = accept_encoding {
                request = request.header(header::ACCEPT_ENCODING, accept_encoding);
            }
            forward_peer_api(
                State(state.clone()),
                ConnectInfo(ServingConnectionInfo {
                    peer_pin: Some(pin),
                    peer_identity: None,
                    enrollment_token: None,
                    arrived_via_wsl: false,
                }),
                AxumPath(path.to_owned()),
                request.body(Body::empty()).expect("a Peer's request"),
            )
        };
        let gunzipped = |body: &[u8]| {
            let mut plain = Vec::new();
            std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(body), &mut plain)
                .expect("one whole gzip member");
            plain
        };
        let read = |response: Response| async move {
            axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("read the answer")
        };

        let listed = ask("/v1/sessions", Some("gzip, br")).await;
        assert!(
            !arrived
                .recv()
                .await
                .expect("the listing is asked of the Session API")
                .contains_key(header::ACCEPT_ENCODING),
            "the ask goes no further than the listener"
        );
        assert_eq!(listed.status(), StatusCode::OK);
        assert_eq!(listed.headers()[header::CONTENT_ENCODING], "gzip");
        assert!(!listed.headers().contains_key(header::CONTENT_LENGTH));
        let body = read(listed).await;
        assert!(
            body.len() < local_listing().len() / 10,
            "{} bytes",
            body.len()
        );
        assert_eq!(gunzipped(&body), local_listing());

        let listed = ask("/v1/sessions", None).await;
        assert!(
            !arrived
                .recv()
                .await
                .expect("the listing is asked")
                .contains_key(header::ACCEPT_ENCODING)
        );
        assert!(!listed.headers().contains_key(header::CONTENT_ENCODING));
        assert_eq!(
            read(listed).await,
            local_listing(),
            "a Peer that does not ask"
        );

        let image = ask(
            "/v1/attachments/0198b27e-26ec-7c4c-a83b-a83a4787453f",
            Some("gzip"),
        )
        .await;
        arrived.recv().await.expect("the image is asked");
        assert!(!image.headers().contains_key(header::CONTENT_ENCODING));
        assert_eq!(read(image).await, b"\x89PNG".repeat(64), "an image's bytes");

        let stream = ask(
            "/v1/sessions/0198b27e-26ec-7c4c-a83b-a83a4787453f/events",
            Some("gzip"),
        )
        .await;
        arrived.recv().await.expect("the events are asked");
        assert_eq!(stream.headers()[header::CONTENT_ENCODING], "gzip");
        let mut stream = compression::decoded(stream).into_body();
        for piece in [
            &b"event: snapshot\ndata: {\"session\":{}}\n\n"[..],
            b":\n\n",
            b"event: updated\ndata: {\"changes\":[]}\n\n",
        ] {
            events
                .send(Bytes::from_static(piece))
                .expect("the stream is open");
            let mut read = Vec::new();
            while read.len() < piece.len() {
                let frame = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    http_body_util::BodyExt::frame(&mut stream),
                )
                .await
                .expect("what was sent arrives with nothing sent after it")
                .expect("the stream goes on")
                .expect("the stream reads");
                read.extend_from_slice(&frame.into_data().expect("a piece of the stream"));
            }
            assert_eq!(read, piece);
        }
    }

    /// Every request a Peer makes reads the records, so none waits on a change
    /// to them being stored, however long that takes: they stand as they did
    /// until it is, and as they did after all where it cannot be.
    #[test]
    fn the_peers_records_are_read_while_a_change_to_them_is_stored() {
        let data = tempfile::tempdir().unwrap();
        let peer = |key: &[u8]| {
            let pin = test_pin(key);
            enrolled(&pin.to_hex(), pin, "")
        };
        let records = PeerRecords {
            file: data.path().join(PEERS_FILE),
            records: Arc::new(RwLock::new(vec![peer(b"first")])),
            changing: Arc::default(),
            behind: Arc::default(),
            activity: PeerActivity::default(),
            changes: Arc::new(watch::channel(0).0),
            ceilings: HeldCeilings::default(),
        };
        let keys = |records: &PeerRecords| {
            let reading = records.clone();
            let (told, hears) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let read = reading.read().iter().map(|peer| peer.id.clone()).collect();
                let _ = told.send(read);
            });
            hears
                .recv_timeout(std::time::Duration::from_secs(5))
                .map(|read: Vec<String>| read.len())
                .expect("the records are read meanwhile")
        };
        let added = records.change(|peers| {
            peers.push(peer(b"second"));
            assert_eq!(keys(&records), 1, "the change has yet to be stored");
            Ok(())
        });
        assert!(added.is_ok_and(|((), changed)| changed));
        assert_eq!(keys(&records), 2);

        // Where Windows holds the file from being replaced, for as long as it is waited for.
        #[cfg(windows)]
        {
            let held = std::fs::File::open(&records.file).unwrap();
            let changing = std::thread::spawn({
                let records = records.clone();
                let third = peer(b"third");
                move || {
                    records
                        .change(|peers| {
                            peers.push(third);
                            Ok(())
                        })
                        .is_ok()
                }
            });
            let mut reads = 0;
            while !changing.is_finished() {
                let began = std::time::Instant::now();
                assert_eq!(keys(&records), 2);
                assert!(began.elapsed() < std::time::Duration::from_millis(250));
                reads += 1;
            }
            assert!(!changing.join().unwrap(), "it cannot be stored");
            assert!(reads > 1, "it was waited for");
            assert_eq!(keys(&records), 2, "so nothing has changed");
            drop(held);
        }
        let refused = records.change(|peers| {
            peers.clear();
            Err::<(), _>(PairingFailure::new(SessionErrorCode::PeerNotFound, "no"))
        });
        assert!(refused.is_err());
        assert_eq!(keys(&records), 2);
    }

    /// A Peer noted behind is behind no longer once it is removed, withdraws
    /// or enrolls again, so one updated and paired anew is never listed as
    /// too old, and nothing is kept of a Peer that is gone.
    #[tokio::test]
    async fn removing_a_reviewed_peer_rejects_a_new_enrollment_of_the_same_key() {
        let data = tempfile::tempdir().unwrap();
        let controller = ServingController::for_tests(
            data.path(),
            IdentityKey::new(data.path()),
            "http://127.0.0.1:9",
        );
        let pin = test_pin(b"re-enrolled");
        let id = pin.to_hex();
        let mut peer = enrolled(&id, pin, "laptop");
        peer.paired_at = Some(crate::protocol::SessionTimestamp(42));
        controller.peers.write().push(peer);
        let before = controller.list_peers();
        let failure = controller.remove_reviewed_peer(&id, Some(41)).unwrap_err();
        assert_eq!(failure.code, SessionErrorCode::PeerNotFound);
        assert_eq!(controller.list_peers(), before);
        assert!(controller.remove_reviewed_peer(&id, Some(42)).is_ok());
        assert!(controller.list_peers().is_empty());
    }

    #[tokio::test]
    async fn a_peer_noted_behind_is_so_no_longer_once_removed_withdrawn_or_enrolled_again() {
        let data = tempfile::tempdir().expect("create a data directory");
        let controller = ServingController::for_tests(
            data.path(),
            IdentityKey::new(data.path()),
            "http://127.0.0.1:9",
        );
        let older = PairingProtocol {
            version: crate::protocol::PROTOCOL_FLOOR - 1,
            floor: crate::protocol::PROTOCOL_FLOOR - 1,
        }
        .stated();
        let pins = [
            test_pin(b"removed"),
            test_pin(b"withdrawn"),
            test_pin(b"enrolled"),
        ];
        for pin in pins {
            controller
                .peers
                .write()
                .push(enrolled(&pin.to_hex(), pin, ""));
            let refused = controller
                .peer_speaks(&pin.to_hex(), &older)
                .expect_err("an older Peer is refused");
            assert_eq!(refused.code, SessionErrorCode::PairingPeerBehind);
        }
        assert!(controller.list_peers().iter().all(|peer| peer.behind));

        controller
            .remove_peer(&pins[0].to_hex())
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        controller
            .withdraw_peer(pins[1])
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        let token = InviteToken::from_bytes([7_u8; 32]);
        controller
            .invites
            .lock()
            .expect("Invite ledger lock is not poisoned")
            .issued
            .push(IssuedToken {
                token: token.clone(),
                expires_at: tokio::time::Instant::now() + tokio::time::Duration::from_secs(60),
                state: TokenState::Outstanding,
                bound_to: None,
                grant: PeerGrantPreset::Operate.grant(),
                sharing: InviteSharingPolicy::default(),
            });
        controller
            .enroll(
                EnrollmentRequest {
                    protocol_version: PairingProtocol::CURRENT.version,
                    phase: EnrollmentPhase::Commit,
                    hostname: Some("laptop".to_owned()),
                    offer: None,
                    network_sharing: None,
                    network_sharing_seq: None,
                    acked_serving_share: None,
                    offer_network_read: None,
                    offer_network_sharing: None,
                    network_sharing_reviewed: false,
                    retained_identity: false,
                },
                pins[2],
                None,
                Some(token),
                false,
            )
            .unwrap_or_else(|failure| panic!("{}", failure.message));

        let listed = controller.list_peers();
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].behind, "the Peer enrolled again is not behind");
        assert!(
            controller
                .peers
                .behind
                .lock()
                .expect("behind Peer lock is not poisoned")
                .is_empty(),
            "nothing is kept of the Peers that are gone"
        );
    }

    /// However a Peer comes to hold a lower ceiling, what its Agents run here
    /// is to be brought down to it, and it is judged by the lower one by the
    /// time that is told; a Grant that leaves it as high tells nothing.
    #[tokio::test]
    async fn a_ceiling_lowered_by_an_edit_or_by_enrolling_again_is_told() {
        use crate::sessions::PeerCeilings as _;

        let data = tempfile::tempdir().expect("create a data directory");
        let controller = ServingController::for_tests(
            data.path(),
            IdentityKey::new(data.path()),
            "http://127.0.0.1:9",
        );
        let pin = test_pin(b"the laptop's key");
        let id = pin.to_hex();
        let held = controller.posture_ceilings();
        let mut lowered = controller.lowered_ceilings();
        let enroll = |ceiling: PostureCeiling| {
            let token = new_token();
            controller
                .invites
                .lock()
                .expect("Invite ledger lock is not poisoned")
                .issued
                .push(IssuedToken {
                    token: token.clone(),
                    expires_at: tokio::time::Instant::now() + tokio::time::Duration::from_secs(60),
                    state: TokenState::Outstanding,
                    bound_to: None,
                    grant: PeerGrant::new(PeerCapability::ALL, ceiling),
                    sharing: InviteSharingPolicy::default(),
                });
            controller
                .enroll(
                    EnrollmentRequest {
                        protocol_version: PairingProtocol::CURRENT.version,
                        phase: EnrollmentPhase::Commit,
                        hostname: Some("laptop".to_owned()),
                        offer: None,
                        network_sharing: None,
                        network_sharing_seq: None,
                        acked_serving_share: None,
                        offer_network_read: None,
                        offer_network_sharing: None,
                        network_sharing_reviewed: false,
                        retained_identity: false,
                    },
                    pin,
                    None,
                    Some(token),
                    false,
                )
                .unwrap_or_else(|failure| panic!("{}", failure.message));
        };
        let edit = |ceiling: PostureCeiling| {
            let edited = controller.update_peer(&id, &UpdatePeerRequest::reaching(ceiling));
            assert!(edited.is_ok());
        };

        assert_eq!(held.posture_ceiling(&id), None);
        enroll(PostureCeiling::Unrestricted);
        assert_eq!(
            held.posture_ceiling(&id),
            Some(PostureCeiling::Unrestricted)
        );
        edit(PostureCeiling::Unrestricted);
        assert!(lowered.try_recv().is_err());

        edit(PostureCeiling::Routine);
        assert_eq!(lowered.try_recv().ok().as_ref(), Some(&id));
        assert_eq!(held.posture_ceiling(&id), Some(PostureCeiling::Routine));
        edit(PostureCeiling::Contained);
        assert!(
            lowered.try_recv().is_err(),
            "raising one brings down nothing"
        );

        enroll(PostureCeiling::Ask);
        assert_eq!(lowered.try_recv().ok().as_ref(), Some(&id));
        assert_eq!(held.posture_ceiling(&id), Some(PostureCeiling::Ask));

        // An edit of its Capabilities in part leaves its ceiling, and one that
        // lowers that beside them is told as any other is.
        edit(PostureCeiling::Contained);
        for (removed, ceiling) in [
            (PeerCapability::UsageRead, None),
            (
                PeerCapability::FilesystemRead,
                Some(PostureCeiling::Routine),
            ),
        ] {
            let edited = controller.update_peer(
                &id,
                &UpdatePeerRequest {
                    grant: StatedGrant {
                        capabilities: None,
                        posture_ceiling: ceiling,
                    },
                    remove_capabilities: vec![removed],
                    ..UpdatePeerRequest::default()
                },
            );
            assert!(edited.is_ok());
            assert_eq!(
                held.posture_ceiling(&id),
                Some(ceiling.unwrap_or(PostureCeiling::Contained))
            );
            assert_eq!(lowered.try_recv().ok(), ceiling.map(|_| id.clone()));
        }

        assert!(controller.remove_peer(&id).is_ok());
        assert_eq!(held.posture_ceiling(&id), None);
        enroll(PostureCeiling::Unrestricted);
        assert!(controller.remove_every_peer().is_ok());
        assert_eq!(held.posture_ceiling(&id), None, "nor once all of them go");
        // And one read back as the Server starts is held from the first.
        enroll(PostureCeiling::Contained);
        let again = ServingController::for_tests(
            data.path(),
            IdentityKey::new(data.path()),
            "http://127.0.0.1:9",
        );
        assert_eq!(
            again.posture_ceilings().posture_ceiling(&id),
            Some(PostureCeiling::Contained)
        );
    }

    /// Nothing a Peer sends removes, shadows or forges the author the
    /// listener names its Sidekick's act by: not the headers it names
    /// hop-by-hop in `Connection`, in any case, nor a second author or a
    /// proof of its own. The local Session API is handed the authenticated
    /// Peer's Sidekick, proven, or the act is refused.
    #[tokio::test]
    async fn a_peers_act_reaches_the_session_api_authored_by_that_peer_whatever_it_sends() {
        let data = tempfile::tempdir().expect("create a data directory");
        let (base_url, mut arrived) = recording_local_api().await;
        let controller =
            ServingController::for_tests(data.path(), IdentityKey::new(data.path()), base_url);
        let pin = test_pin(b"the peer's public key");
        controller
            .peers
            .write()
            .push(enrolled("ab12cd34ef567890", pin, "laptop"));
        let state = ServingState {
            controller: controller.clone(),
            hostname: "workstation".to_owned(),
            protocol: PairingProtocol::CURRENT,
        };
        let claimed = author_header(&Author::Sidekick {
            session_id: crate::protocol::SessionId::new(),
            title: "Plan the week".to_owned(),
        });
        let path = "/v1/sessions/0198b27e-26ec-7c4c-a83b-a83a4787453f/prompts";
        for connection in [
            "x-shaman-author",
            "X-Shaman-Author, x-shaman-forwarded-author-proof",
            "keep-alive, X-SHAMAN-FORWARDED-AUTHOR-PROOF",
        ] {
            let request = Request::builder()
                .method(Method::POST)
                .uri(format!("{PEER_API_PREFIX}{path}"))
                .header(PAIRING_PROTOCOL_HEADER, crate::protocol::PROTOCOL_VERSION)
                .header(header::CONNECTION, connection)
                .header(AUTHOR_HEADER, claimed.clone())
                .header("X-Shaman-Author", claimed.clone())
                .header(FORWARDED_AUTHOR_PROOF_HEADER, "a proof of the Peer's own")
                .body(Body::empty())
                .expect("a Peer's request");
            let response = forward_peer_api(
                State(state.clone()),
                ConnectInfo(ServingConnectionInfo {
                    peer_pin: Some(pin),
                    peer_identity: None,
                    enrollment_token: None,
                    arrived_via_wsl: false,
                }),
                AxumPath(path.to_owned()),
                request,
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK, "{connection}");
            let headers = arrived
                .recv()
                .await
                .expect("the act reaches the Session API");
            assert_eq!(
                headers.get_all(AUTHOR_HEADER).iter().count(),
                1,
                "one author, the listener's: {connection}"
            );
            assert_eq!(
                controller.forwarded_author(&headers).ok().flatten(),
                Some(Author::PeerSidekick {
                    peer: "laptop".to_owned(),
                    fingerprint: "ab12cd34ef567890".to_owned(),
                    act: None,
                }),
                "the act stands as the authenticated Peer's Sidekick's, proven: {connection}"
            );
        }
    }

    /// Each stream a Peer follows ends as the Capability it takes is taken
    /// away, whatever becomes of what it follows, and no other edit ends it.
    #[tokio::test]
    async fn each_stream_a_peer_follows_ends_with_the_capability_it_takes() {
        // Every stream says one thing and then nothing, for as long as it is
        // read.
        let app = axum::Router::new().fallback(|| async {
            let said = stream::once(async {
                Ok::<_, std::convert::Infallible>(Bytes::from_static(b": connected\n\n"))
            });
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(said.chain(stream::pending())),
            )
        });
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind the local API");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let data = tempfile::tempdir().expect("create a data directory");
        let controller =
            ServingController::for_tests(data.path(), IdentityKey::new(data.path()), base_url);
        let pin = test_pin(b"the peer's public key");
        let id = "ab12cd34ef567890";
        controller.peers.write().push(enrolled(id, pin, "laptop"));
        let hold = |capabilities: Vec<PeerCapability>| {
            let edited = controller.update_peer(id, &UpdatePeerRequest::holding(capabilities));
            assert!(edited.is_ok());
        };
        let all_but = |taken: PeerCapability| {
            PeerCapability::ALL
                .into_iter()
                .filter(|capability| *capability != taken)
                .collect::<Vec<_>>()
        };

        let session = "/v1/sessions/0198b27e-26ec-7c4c-a83b-a83a4787453f";
        for (path, takes) in [
            (
                "/v1/session-events".to_owned(),
                PeerCapability::SessionsRead,
            ),
            (format!("{session}/events"), PeerCapability::SessionsRead),
            (
                format!("{session}/subagent-tree"),
                PeerCapability::SessionsRead,
            ),
            (
                format!("{session}/brokered-events"),
                PeerCapability::AgentsRemote,
            ),
            // A stacked git action's, followed as a Session's is.
            (
                "/v1/git/stacked-actions/0198b27e-26ec-7c4c-a83b-a83a4787453f/events".to_owned(),
                PeerCapability::SessionsRead,
            ),
        ] {
            hold(PeerCapability::ALL.to_vec());
            let answered = forward_peer_api(
                State(ServingState {
                    controller: controller.clone(),
                    hostname: "workstation".to_owned(),
                    protocol: PairingProtocol::CURRENT,
                }),
                ConnectInfo(ServingConnectionInfo {
                    peer_pin: Some(pin),
                    peer_identity: None,
                    enrollment_token: None,
                    arrived_via_wsl: false,
                }),
                AxumPath(path.clone()),
                Request::get(format!("{PEER_API_PREFIX}{path}"))
                    .header(PAIRING_PROTOCOL_HEADER, crate::protocol::PROTOCOL_VERSION)
                    .body(Body::empty())
                    .expect("a Peer's request"),
            )
            .await;
            assert_eq!(answered.status(), StatusCode::OK, "{path}");
            let mut following = answered.into_body().into_data_stream();
            assert!(following.next().await.is_some(), "{path} is followed");

            // Whether it may read GitHub turns one told by it, which the test
            // after this holds.
            let turns = peer_access::tells_of_forge(&Method::GET, &path);
            for other in PeerCapability::ALL {
                if other != takes && !(turns && other == PeerCapability::ForgeRead) {
                    hold(all_but(other));
                }
            }
            assert!(
                tokio::time::timeout(tokio::time::Duration::from_millis(20), following.next())
                    .await
                    .is_err(),
                "{path} goes on without every other"
            );

            hold(all_but(takes));
            let ended =
                tokio::time::timeout(tokio::time::Duration::from_secs(10), following.next())
                    .await
                    .unwrap_or_else(|_| panic!("{path} ends with {takes:?}"));
            assert!(ended.is_none(), "{path} has no more to say");
        }
    }

    /// A stream told otherwise as a Peer may read GitHub here or not ends as
    /// that turns, either way, so the Peer reads it afresh as it now stands:
    /// no more of what GitHub said once it may not, and none of it passed over
    /// once it may. A stream that tells nothing of GitHub goes on.
    #[tokio::test]
    async fn a_stream_told_by_whether_a_peer_reads_github_ends_as_that_turns() {
        let app = axum::Router::new().fallback(|| async {
            let said = stream::once(async {
                Ok::<_, std::convert::Infallible>(Bytes::from_static(b": connected\n\n"))
            });
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(said.chain(stream::pending())),
            )
        });
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind the local API");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let data = tempfile::tempdir().expect("create a data directory");
        let controller =
            ServingController::for_tests(data.path(), IdentityKey::new(data.path()), base_url);
        let pin = test_pin(b"the peer's public key");
        let id = "ab12cd34ef567890";
        controller.peers.write().push(enrolled(id, pin, "laptop"));
        let hold = |capabilities: Vec<PeerCapability>| {
            let edited = controller.update_peer(id, &UpdatePeerRequest::holding(capabilities));
            assert!(edited.is_ok());
        };
        let follow = |path: String| {
            forward_peer_api(
                State(ServingState {
                    controller: controller.clone(),
                    hostname: "workstation".to_owned(),
                    protocol: PairingProtocol::CURRENT,
                }),
                ConnectInfo(ServingConnectionInfo {
                    peer_pin: Some(pin),
                    peer_identity: None,
                    enrollment_token: None,
                    arrived_via_wsl: false,
                }),
                AxumPath(path.clone()),
                Request::get(format!("{PEER_API_PREFIX}{path}"))
                    .header(PAIRING_PROTOCOL_HEADER, crate::protocol::PROTOCOL_VERSION)
                    .body(Body::empty())
                    .expect("a Peer's request"),
            )
        };
        let reading = vec![PeerCapability::SessionsRead, PeerCapability::UsageRead];
        let with_github = || {
            let mut held = reading.clone();
            held.push(PeerCapability::ForgeRead);
            held
        };
        let session = "/v1/sessions/0198b27e-26ec-7c4c-a83b-a83a4787453f";
        async fn goes_on(following: &mut axum::body::BodyDataStream) -> bool {
            tokio::time::timeout(tokio::time::Duration::from_millis(20), following.next())
                .await
                .is_err()
        }
        async fn ends(following: &mut axum::body::BodyDataStream) -> bool {
            tokio::time::timeout(tokio::time::Duration::from_secs(10), following.next())
                .await
                .is_ok_and(|said| said.is_none())
        }
        for path in ["/v1/session-events".to_owned(), format!("{session}/events")] {
            for (opened, turned) in [
                (with_github(), reading.clone()),
                (reading.clone(), with_github()),
            ] {
                hold(opened.clone());
                let answered = follow(path.clone()).await;
                assert_eq!(answered.status(), StatusCode::OK, "{path}");
                let mut following = answered.into_body().into_data_stream();
                assert!(following.next().await.is_some(), "{path} is followed");
                // An edit leaving whether it reads GitHub as it was ends nothing.
                let mut unrelated = opened.clone();
                unrelated.retain(|held| *held != PeerCapability::UsageRead);
                hold(unrelated);
                assert!(goes_on(&mut following).await, "{path} goes on");
                hold(turned.clone());
                assert!(
                    ends(&mut following).await,
                    "{path} ends as {turned:?} is held"
                );
            }
        }

        hold(with_github());
        let tree = follow(format!("{session}/subagent-tree")).await;
        let mut following = tree.into_body().into_data_stream();
        assert!(following.next().await.is_some(), "the tree is followed");
        hold(reading.clone());
        assert!(
            goes_on(&mut following).await,
            "the tree tells nothing of GitHub"
        );
    }

    /// An edit undone before a Peer was told of either is told it all the same:
    /// refused in between, it waits to hear that it may ask again, and would
    /// hear nothing of a Grant that stands as it was last told.
    #[tokio::test]
    async fn a_peer_is_told_again_of_a_grant_edited_and_put_back_before_it_heard() {
        let directory = tempfile::tempdir().expect("create a data directory");
        let controller = ServingController::for_tests(
            directory.path(),
            IdentityKey::new(directory.path()),
            "http://127.0.0.1:9",
        );
        let pin = test_pin(b"the laptop's key");
        let id = pin.to_hex();
        controller.peers.write().push(enrolled(&id, pin, "laptop"));
        let mut headers = HeaderMap::new();
        headers.insert(
            PAIRING_PROTOCOL_HEADER,
            PairingProtocol::CURRENT.header_value(),
        );
        let telling = pairing_updates::tell_pairing_updates(
            None,
            State(ServingState {
                controller: controller.clone(),
                hostname: "workstation".to_owned(),
                protocol: PairingProtocol::CURRENT,
            }),
            ConnectInfo(ServingConnectionInfo {
                peer_pin: Some(pin),
                peer_identity: None,
                enrollment_token: None,
                arrived_via_wsl: false,
            }),
            headers,
        )
        .await;
        let mut telling = telling.into_body().into_data_stream();
        let first = telling.next().await.expect("told at once").unwrap();

        for capabilities in [Vec::new(), PeerCapability::ALL.to_vec()] {
            let edited = controller.update_peer(&id, &UpdatePeerRequest::holding(capabilities));
            assert!(edited.is_ok());
        }
        let again = tokio::time::timeout(tokio::time::Duration::from_secs(10), telling.next())
            .await
            .expect("told again in time")
            .expect("the telling goes on")
            .unwrap();
        assert_eq!(again, first, "its Grant stands as it did");

        // An edit that changes nothing says nothing.
        let unedited = controller.update_peer(
            &id,
            &UpdatePeerRequest::holding(PeerCapability::ALL.to_vec()),
        );
        assert!(unedited.is_ok());
        assert!(telling.next().now_or_never().is_none());
    }

    /// The version a Peer stated, once the listener judged it speaks with
    /// it, rides on to the Session API, which refuses a posture an older Peer
    /// sent back unread as that Peer's to update: one stated version, the
    /// Peer's, whatever else the Peer sent.
    #[tokio::test]
    async fn a_peers_stated_version_reaches_the_session_api() {
        let data = tempfile::tempdir().expect("create a data directory");
        let (base_url, mut arrived) = recording_local_api().await;
        let controller =
            ServingController::for_tests(data.path(), IdentityKey::new(data.path()), base_url);
        let pin = test_pin(b"the peer's public key");
        controller
            .peers
            .write()
            .push(enrolled("ab12cd34ef567890", pin, "laptop"));
        let state = ServingState {
            controller,
            hostname: "workstation".to_owned(),
            protocol: PairingProtocol::CURRENT,
        };
        let older = crate::protocol::PROTOCOL_FLOOR;
        let path = "/v1/sessions/0198b27e-26ec-7c4c-a83b-a83a4787453f/approval-posture";
        let request = Request::builder()
            .method(Method::POST)
            .uri(format!("{PEER_API_PREFIX}{path}"))
            .header(PAIRING_PROTOCOL_HEADER, older)
            .header(header::CONNECTION, "x-shaman-protocol-version")
            .body(Body::empty())
            .expect("a Peer's request");
        let response = forward_peer_api(
            State(state),
            ConnectInfo(ServingConnectionInfo {
                peer_pin: Some(pin),
                peer_identity: None,
                enrollment_token: None,
                arrived_via_wsl: false,
            }),
            AxumPath(path.to_owned()),
            request,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = arrived
            .recv()
            .await
            .expect("the command reaches the Session API");
        assert_eq!(
            headers
                .get_all(PAIRING_PROTOCOL_HEADER)
                .iter()
                .collect::<Vec<_>>(),
            vec![&header::HeaderValue::from(older)],
            "the Peer's stated version, once"
        );
    }

    /// A route a Peer may ask is carried on only where this Server's route
    /// table serves it: one served past the table, never held to the Pairing
    /// wire's schema, reads to a Peer as a route this Server lacks, and the
    /// Session API never hears of it.
    #[tokio::test]
    async fn a_route_served_past_the_route_table_is_no_peers_to_ask() {
        let data = tempfile::tempdir().expect("create a data directory");
        let (base_url, mut arrived) = recording_local_api().await;
        let controller =
            ServingController::for_tests(data.path(), IdentityKey::new(data.path()), base_url);
        let pin = test_pin(b"the peer's public key");
        controller
            .peers
            .write()
            .push(enrolled("ab12cd34ef567890", pin, "laptop"));
        let state = ServingState {
            controller,
            hostname: "workstation".to_owned(),
            protocol: PairingProtocol::CURRENT,
        };
        let ask = |method: Method, path: &str| {
            let request = Request::builder()
                .method(method)
                .uri(format!("{PEER_API_PREFIX}{path}"))
                .header(PAIRING_PROTOCOL_HEADER, crate::protocol::PROTOCOL_VERSION)
                .body(Body::empty())
                .expect("a Peer's request");
            forward_peer_api(
                State(state.clone()),
                ConnectInfo(ServingConnectionInfo {
                    peer_pin: Some(pin),
                    peer_identity: None,
                    enrollment_token: None,
                    arrived_via_wsl: false,
                }),
                AxumPath(path.to_owned()),
                request,
            )
        };
        for (method, path) in [
            (Method::GET, "/v1/sessions/0198b27e/secrets"),
            (Method::POST, "/v1/workspaces/plant"),
            (Method::DELETE, "/v1/workspaces"),
        ] {
            let response = ask(method.clone(), path).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
        }
        assert!(
            arrived.try_recv().is_err(),
            "nothing reached the Session API"
        );

        let response = ask(Method::GET, "/v1/sessions/0198b27e/context").await;
        assert_eq!(response.status(), StatusCode::OK);
        arrived
            .recv()
            .await
            .expect("a route the table serves reaches the Session API");
    }

    /// A refusal for want of an identity key the hardware refuses for good
    /// says so in kind beside its words, as an older reader would skip and a
    /// newer one acts on, and never what starting again with a new identity
    /// would end: a refusal here may reach a Peer, which is never told that.
    #[tokio::test]
    async fn a_refusal_for_a_key_refused_for_good_carries_the_problem_and_no_blast_radius() {
        let data = tempfile::tempdir().unwrap();
        let hardware = Arc::new(FakePqBackend::new());
        let identity = || {
            IdentityKey::kept_in(
                data.path(),
                IdentityKeeping {
                    store: Arc::new(crate::secret_store::FakeSecretStore::default()),
                    backend: hardware.clone(),
                    selection: Selection::ReleaseBuild,
                    strategy: None,
                    channel: "test".to_owned(),
                },
            )
        };
        identity().fingerprint_pin().await.unwrap();
        let pin1 = test_pin(b"peer-1").to_hex();
        let pin2 = test_pin(b"peer-2").to_hex();
        std::fs::write(
            data.path().join(PEERS_FILE),
            format!(r#"[{{"id":"one","pin":"{pin1}"}},{{"id":"two","pin":"{pin2}"}}]"#),
        )
        .unwrap();
        std::fs::write(
            data.path().join(crate::pairing::relay::RELAYS_FILE),
            r#"[{"address":"relay.example.com","logged_in":true},
                {"address":"other.example.com","logged_in":false}]"#,
        )
        .unwrap();
        hardware.fail_open(Some(|| {
            hardware::HardwareError::PermanentRefusal(
                hardware::PermanentLossReason::LinuxTpmIntegrity,
            )
        }));
        let serving =
            ServingController::for_tests(data.path(), identity(), "http://127.0.0.1:9".to_owned());
        serving
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: std::net::Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .expect_err("nothing Serves without the identity key");

        let Err(refused) = serving
            .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
                "127.0.0.1:1".parse().unwrap(),
            )]))
            .await
        else {
            panic!("no Invite is issued without the identity key");
        };
        assert_eq!(refused.code, SessionErrorCode::IdentityKeyUnavailable);
        let problem = refused
            .identity_problem
            .expect("the refusal says why in kind");
        assert_eq!(
            problem.disposition,
            crate::protocol::IdentityProblemDisposition::ConfirmedPermanentLoss
        );
        assert_eq!(
            problem.hardware_backend.as_deref(),
            Some(hardware::platform_hardware())
        );
        assert!(!problem.remediation.is_empty());
        assert_eq!(
            problem.blast_radius, None,
            "no Peer is told what it would end"
        );
    }

    /// Serving its Settings ask for that cannot start for want of its
    /// identity key says why where the listener's state is told, and an
    /// Invite asked for meanwhile is refused saying the same. Once the store
    /// answers, the next Invite asked for starts Serving and is issued.
    #[tokio::test]
    async fn serving_that_cannot_start_for_want_of_its_identity_key_says_why_and_starts_later() {
        let data = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::secret_store::FakeSecretStore::default());
        let controller = || {
            ServingController::for_tests(
                data.path(),
                IdentityKey::kept_in(
                    data.path(),
                    IdentityKeeping {
                        backend: std::sync::Arc::new(SoftwareOnlyIdentityBackend::new(
                            store.clone(),
                        )),
                        store: store.clone(),
                        selection: Selection::chosen(crate::runtime::IdentityStoreChoice::System),
                        strategy: None,
                        channel: "test".to_owned(),
                    },
                ),
                "http://127.0.0.1:9".to_owned(),
            )
        };
        controller().identity_key().fingerprint_pin().await.unwrap();
        let settings = ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            bind_address: std::net::Ipv4Addr::LOCALHOST.into(),
            relays: Vec::new(),
            ..ServingSettings::default()
        };

        store.set_available(false);
        let serving = controller();
        let not_serving = serving
            .adopt(settings.clone())
            .await
            .expect_err("nothing Serves without the identity key");
        let told = serving.listener().borrow().clone();
        let ListenerState::Failed { reason } = told else {
            panic!("the listener reads {told:?}");
        };
        assert_eq!(reason, not_serving.to_string());
        assert!(reason.contains("platform credential store"), "{reason}");
        let ask = || {
            serving.issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
                "127.0.0.1:1".parse().unwrap(),
            )]))
        };
        let Err(refused) = ask().await else {
            panic!("no Invite is issued without Serving");
        };
        assert_eq!(refused.code, SessionErrorCode::IdentityKeyUnavailable);
        assert_eq!(refused.message, reason);

        store.set_available(true);
        ask()
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert!(serving.address().is_some(), "Serving starts");

        serving
            .adopt(ServingSettings {
                enabled: false,
                ..settings.clone()
            })
            .await
            .unwrap();
        assert_eq!(*serving.listener().borrow(), ListenerState::Off);
        serving.shutdown().await;
    }

    /// An Invite (`shaman-v2-`) carrying a hostname that a hostile party could
    /// have put there.
    fn invite_from(hostname: &str) -> String {
        let invite = shaman_pairing::invite_v2::InviteV2 {
            ways: vec![Way::Relay("https://relay.example.com".to_owned())],
            serving_pin: test_pin(b"a key"),
            token: InviteToken::from_bytes([7_u8; 32]),
            hostname: hostname.to_owned(),
        };
        shaman_pairing::invite_v2::encode_invite_v2(&invite)
            .expect("encode v2 invite")
            .0
    }

    /// A pasted Invite does not trust the hostname string it carries: what
    /// could only mislead a reader is stripped from what is shown, and what
    /// is left is always a valid Remote name.
    #[tokio::test]
    async fn an_invites_hostname_is_shown_safely_however_it_came_and_refuses_nothing_more() {
        let data = tempfile::tempdir().unwrap();
        let serving = ServingController::for_tests(
            data.path(),
            IdentityKey::new(data.path()),
            "http://127.0.0.1:9".to_owned(),
        );
        let long = "n".repeat(255);
        let unseen_alone = "\u{202e}\u{200b}\u{2066}";
        for (hostname, shown_as) in [
            ("workstation", "workstation"),
            ("Büro-Rechner", "Büro-Rechner"),
            ("evil\u{202e}txt.exe", "eviltxt.exe"),
            ("\u{2066}laptop\u{2069}\u{200b}", "laptop"),
            (long.as_str(), "n".repeat(MAX_PEER_NAME_CHARS).leak()),
        ] {
            let invite = invite_from(hostname);
            let pasted = serving
                .preview_invite(&invite)
                .unwrap_or_else(|failure| panic!("{hostname:?}: {}", failure.message));
            assert_eq!(pasted.hostname, shown_as);
            validate_remote_name(&pasted.hostname)
                .unwrap_or_else(|failure| panic!("{hostname:?}: {}", failure.message));
        }

        // Nothing of it can be shown, so it goes by its fingerprint.
        let unseen = serving
            .preview_invite(&invite_from(unseen_alone))
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert!(
            unseen.hostname.starts_with("machine "),
            "{}",
            unseen.hostname
        );
        assert!(validate_remote_name(&unseen.hostname).is_ok());

        // Hostnames containing control characters or outer whitespace are
        // refused by v2 invite encoding/parsing.
        for rejected in ["a\nb", " outer "] {
            let bad = shaman_pairing::invite_v2::InviteV2 {
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
                serving_pin: test_pin(b"a key"),
                token: InviteToken::from_bytes([7_u8; 32]),
                hostname: rejected.to_owned(),
            };
            assert!(
                shaman_pairing::invite_v2::encode_invite_v2(&bad).is_err(),
                "{rejected:?} must be refused"
            );
        }
    }

    /// Redeeming an Invite while the platform credential store this
    /// Server's identity key is kept in does not answer fails, telling its
    /// user why, and nothing is made in the key's place; so does Serving.
    /// The controller knows its Server by its key all the while, and
    /// redeems the same Invite with it, and Serves, once the store answers
    /// again.
    #[tokio::test]
    async fn an_invite_redeemed_while_the_identity_store_does_not_answer_fails_visibly() {
        let (serving_data, redeeming_data) =
            (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let settings = ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            bind_address: std::net::Ipv4Addr::LOCALHOST.into(),
            relays: Vec::new(),
            ..ServingSettings::default()
        };
        let serving = ServingController::for_tests(
            serving_data.path(),
            IdentityKey::new(serving_data.path()),
            "http://127.0.0.1:9".to_owned(),
        );
        serving.adopt(settings.clone()).await.unwrap();
        let invite = serving
            .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
                serving.address().unwrap(),
            )]))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message))
            .invite;
        let store = Arc::new(crate::secret_store::FakeSecretStore::default());
        let redeeming = || {
            ServingController::for_tests(
                redeeming_data.path(),
                IdentityKey::kept_in(
                    redeeming_data.path(),
                    IdentityKeeping {
                        backend: std::sync::Arc::new(SoftwareOnlyIdentityBackend::new(
                            store.clone(),
                        )),
                        store: store.clone(),
                        selection: Selection::chosen(crate::runtime::IdentityStoreChoice::System),
                        strategy: None,
                        channel: "test".to_owned(),
                    },
                ),
                "http://127.0.0.1:9".to_owned(),
            )
        };
        let own = redeeming()
            .identity_key()
            .fingerprint_pin()
            .await
            .unwrap()
            .to_hex();

        store.set_available(false);
        let redeeming = redeeming();
        let redeem = || {
            redeeming.redeemer().redeem_invite(RedeemInviteRequest {
                invite: invite.clone(),
                name: Some("workstation".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
        };
        let failure = redeem()
            .await
            .expect_err("no Invite is redeemed without the identity key");
        assert_eq!(failure.code, SessionErrorCode::IdentityKeyUnavailable);
        assert_eq!(failure_status(&failure), StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            failure.message.contains("platform credential store")
                && failure.message.contains("did not answer")
                && failure.message.contains("no new key was made"),
            "{}",
            failure.message
        );
        let not_serving = redeeming
            .adopt(settings.clone())
            .await
            .expect_err("nothing Serves without the identity key");
        assert_eq!(not_serving.to_string(), failure.message);
        assert_eq!(redeeming.redeemer().own_fingerprint().unwrap(), own);
        assert!(!redeeming_data.path().join("server-identity.pk8").exists());

        store.set_available(true);
        let remote = redeem()
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert_eq!(
            remote.fingerprint,
            serving.redeemer().own_fingerprint().unwrap()
        );
        redeeming.adopt(settings).await.unwrap();
        assert!(redeeming.address().is_some(), "Serving starts");
        let peers = serving.peers.read().clone();
        assert_eq!(
            peers
                .iter()
                .map(|peer| peer.pin.to_hex())
                .collect::<Vec<_>>(),
            [own],
            "the Serving Server pins the key the redeeming one kept all along"
        );

        serving.shutdown().await;
        redeeming.shutdown().await;
    }

    /// A Pairing is made, and then asked over, by two Servers neither of
    /// which holds its identity key's bytes: each signs by calling back to
    /// a closure that holds its key, as a phone's core calls its app. Both
    /// prove their identities across the PQ mTLS 1.3 handshakes.
    #[tokio::test]
    async fn a_pairing_is_made_and_asked_over_by_servers_that_sign_through_callbacks() {
        use shaman_identity::{CallbackSigner, IdentitySigner, Signer as _, SoftwareMlDsa87Signer};
        use std::sync::atomic::AtomicUsize;

        let make_callback = || {
            let (inner, _seed) = SoftwareMlDsa87Signer::generate().unwrap();
            let identity = inner.identity().clone();
            let count = Arc::new(AtomicUsize::new(0));
            let count_for_cb = Arc::clone(&count);
            let signer = IdentitySigner::new(CallbackSigner::new(identity, move |message| {
                count_for_cb.fetch_add(1, Ordering::AcqRel);
                inner.sign_pure(message).map(|sig| sig.to_vec())
            }));
            (signer, count)
        };

        let (serving_data, redeeming_data) =
            (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let controller = |data: &Path, signer: IdentitySigner| {
            ServingController::for_tests(
                data,
                IdentityKey::given(data, signer).unwrap(),
                "http://127.0.0.1:9".to_owned(),
            )
        };
        let (serving_signer, serving_signed) = make_callback();
        let (redeeming_signer, redeeming_signed) = make_callback();
        let serving = controller(serving_data.path(), serving_signer);
        let redeeming = controller(redeeming_data.path(), redeeming_signer);
        serving
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: std::net::Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();
        let invite = serving
            .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
                serving.address().unwrap(),
            )]))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message))
            .invite;
        let (serving_before, redeeming_before) = (
            serving_signed.load(Ordering::Acquire),
            redeeming_signed.load(Ordering::Acquire),
        );

        let remote = redeeming
            .redeemer()
            .redeem_invite(RedeemInviteRequest {
                invite,
                name: Some("workstation".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        let health = redeeming
            .redeemer()
            .probe_remote(&remote.name)
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));

        assert_eq!(health.status, RemoteStatus::Available);
        assert_eq!(
            remote.fingerprint,
            serving.redeemer().own_fingerprint().unwrap()
        );
        let own = redeeming.identity_key().fingerprint_pin().await.unwrap();
        assert_eq!(
            serving
                .peers
                .read()
                .iter()
                .map(|peer| peer.pin)
                .collect::<Vec<_>>(),
            [own],
            "the Serving Server pins the key the callback signs with"
        );
        assert!(
            redeeming_signed.load(Ordering::Acquire) >= redeeming_before + 2,
            "the redeeming Server signs both handshakes through its callback"
        );
        assert!(
            serving_signed.load(Ordering::Acquire) >= serving_before + 2,
            "the Serving Server signs both handshakes through its callback"
        );

        serving.shutdown().await;
        redeeming.shutdown().await;
    }

    /// A redeemer stands alone, as a thin Client's does: with no Serving side
    /// beside it and nothing of a Server's attached, it redeems an Invite,
    /// keeps the Remote it formed in its own records, asks that Remote's
    /// Session API over the Pairing, and removes it, the Serving Server
    /// letting its Peer go. An offer to pair back it cannot make is refused
    /// before anything is dialled.
    #[tokio::test]
    async fn a_redeemer_with_nothing_attached_redeems_asks_and_removes_a_remote() {
        use bytes::Bytes;
        use http_body_util::{BodyExt as _, Full};

        use crate::pairing::{GivenIdentity, RedeemerTimings};

        let (serving_data, redeeming_data) =
            (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (base_url, mut seen) = recording_local_api().await;
        let serving = ServingController::for_tests(
            serving_data.path(),
            IdentityKey::new(serving_data.path()),
            base_url,
        );
        serving
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: std::net::Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();
        let invite = serving
            .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
                serving.address().unwrap(),
            )]))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message))
            .invite;
        let redeemer = Redeemer::new(
            redeeming_data.path(),
            crate::pairing::PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(IdentityMaterial::fresh())),
            RedeemerTimings {
                direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
                ..RedeemerTimings::default()
            },
        )
        .unwrap();
        let redeeming = |pair_back| RedeemInviteRequest {
            invite: invite.clone(),
            name: Some("workstation".to_owned()),
            ways: Vec::new(),
            pair_back,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        };

        let Err(refused) = redeemer.redeem_invite(redeeming(true)).await else {
            panic!("nothing is attached to make an offer to pair back");
        };
        assert_eq!(refused.code, SessionErrorCode::PairBackNotOfferable);
        assert!(
            serving.list_peers().is_empty(),
            "nothing was dialled for it"
        );

        let remote = redeemer
            .redeem_invite(redeeming(false))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert_eq!(redeemer.list_remotes(), std::slice::from_ref(&remote));
        assert!(
            std::fs::read_to_string(redeeming_data.path().join("remotes.json"))
                .unwrap()
                .contains("workstation"),
            "the redeemer keeps its Remotes in its own records"
        );
        assert_eq!(serving.list_peers().len(), 1);

        let asked = redeemer
            .ask_remote(
                &remote.name,
                http::Request::get("/v1/sessions")
                    .body(Full::<Bytes>::default())
                    .unwrap(),
                None,
                1024,
            )
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        let Carried::Answered(answer) = asked else {
            panic!("an empty body is never too large");
        };
        assert_eq!(answer.status(), StatusCode::OK);
        answer.into_body().collect().await.unwrap();
        let reached = seen.recv().await.expect("the Session API was asked");
        assert!(reached.contains_key(header::AUTHORIZATION));

        let removal = redeemer
            .remove_remote(&remote.name)
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert!(removal.acknowledged, "the Serving Server let its Peer go");
        assert!(serving.list_peers().is_empty());
        assert!(redeemer.list_remotes().is_empty());

        serving.shutdown().await;
        redeemer.shutdown().await;
    }

    /// Raising `PROTOCOL_FLOOR` (as Layer 1 does in #1177) refuses mixed-floor
    /// peers and servers in BOTH directions with update guidance free of
    /// "version"/"floor", preserves ALL FIVE state items on disk (pins, relay
    /// logins, grants, revocations, and standing pair-back offers), and heals
    /// automatically with zero second pairing ceremony once the remaining side
    /// upgrades (ADR-0078, ADR-0119, Spec #1168, #1169, #1177).
    #[tokio::test]
    async fn floor_cutover_refusal_and_trust_preserving_healing_in_both_directions() {
        use std::net::{Ipv4Addr, SocketAddr};

        use crate::pairing::{GivenIdentity, Redeemer, RedeemerTimings};
        use crate::protocol::{
            AnswerOfferRequest, RelayLoginStanding, RelayMachinesAnswer, RelayState, RemoteStatus,
            WorkspacePaths,
        };
        use crate::relays::{RelayController, RelayTimings};
        use http_body_util::{BodyExt, Full};
        use shaman_relay::{
            Admission, AdmissionRule, Identity as RelayIdentity, RelayConfig, ScriptedProvider,
        };
        use uuid::Uuid;

        let old_floor = PairingProtocol {
            version: crate::protocol::PROTOCOL_FLOOR,
            floor: crate::protocol::PROTOCOL_FLOOR,
        };
        let new_floor = PairingProtocol {
            version: crate::protocol::PROTOCOL_FLOOR + 1,
            floor: crate::protocol::PROTOCOL_FLOOR + 1,
        };

        let test_relay_timings = RelayTimings {
            answer_timeout: std::time::Duration::from_secs(5),
            retry_initial: std::time::Duration::from_millis(25),
            retry_max: std::time::Duration::from_millis(200),
            heartbeat_interval: std::time::Duration::from_secs(30),
            heartbeat_timeout: std::time::Duration::from_secs(5),
        };
        let log_in_at_relay = |relays: RelayController,
                               relay_addr: String,
                               provider: Arc<ScriptedProvider>| async move {
            relays
                .add(&relay_addr)
                .unwrap_or_else(|e| panic!("add relay: {}", e.message));
            let lead = relays
                .log_in(&relay_addr, false, None)
                .await
                .unwrap_or_else(|e| panic!("start relay login: {}", e.message));
            let user_code = match lead.standing {
                RelayLoginStanding::Begun { login } | RelayLoginStanding::UnderWay { login } => {
                    login.instructions.unwrap().user_code
                }
                RelayLoginStanding::Standing { .. } => return,
            };
            assert!(
                provider.approve(
                    &user_code,
                    RelayIdentity {
                        subject: "cutover-acct".to_owned(),
                        username: "cutover-user".to_owned(),
                    },
                ),
                "scripted relay provider must accept pending login"
            );
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if relays
                        .list()
                        .relays
                        .iter()
                        .any(|r| r.address == relay_addr && r.state == RelayState::LoggedIn)
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("relay login settles");
        };

        for upgrade_server_first in [true, false] {
            let serving_data = tempfile::tempdir().expect("serving data dir");
            let peer_data = tempfile::tempdir().expect("peer data dir");
            let revoked_peer_data = tempfile::tempdir().expect("revoked peer data dir");
            let relay_dir = tempfile::tempdir().expect("relay dir");
            let (base_url, mut seen) = recording_local_api().await;

            // Start an in-process unstable-3 relay so both nodes hold real
            // persisted relay logins across the cutover.
            let relay_provider = Arc::new(ScriptedProvider::new().standing_in_for("github"));
            let admission = Admission::by([relay_provider.clone() as Arc<dyn AdmissionRule>]);
            let relay_probe = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let relay_listen = SocketAddr::from((
                Ipv4Addr::LOCALHOST,
                relay_probe.local_addr().unwrap().port(),
            ));
            drop(relay_probe);
            let relay_addr = format!("http://{relay_listen}");
            let running_relay = shaman_relay::start(
                RelayConfig::new(
                    relay_listen,
                    relay_dir.path().join("relay.db"),
                    relay_addr.clone(),
                )
                .with_connection_log(std::io::sink())
                .with_admission(admission),
                relay_provider.clone(),
            )
            .await
            .expect("start local relay");

            // Bind explicit ephemeral loopback ports so restarting each
            // controller on its same data directory rebinds the exact way the
            // other side remembers.
            let srv_listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let srv_port = srv_listener.local_addr().unwrap().port();
            drop(srv_listener);
            let serving_settings = ServingSettings {
                enabled: true,
                listener: true,
                port: srv_port,
                bind_address: Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            };

            let peer_listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let peer_port = peer_listener.local_addr().unwrap().port();
            drop(peer_listener);
            let peer_serving_settings = ServingSettings {
                enabled: true,
                listener: true,
                port: peer_port,
                bind_address: Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            };

            // 1. Pair both sides at the current floor with:
            //    - custom grant (`operate` + `forge:read` + `contained`),
            //    - standing relay logins on both sides,
            //    - a standing pair-back offer (`pair_back: true`), and
            //    - a second revoked peer (tombstone in `revoked-peers.json`).
            let serving_before = ServingController::for_tests_with_protocol(
                serving_data.path(),
                IdentityKey::new(serving_data.path()),
                base_url.clone(),
                old_floor,
            );
            serving_before
                .adopt(serving_settings.clone())
                .await
                .unwrap();
            let srv_relays_before = RelayController::new(
                serving_data.path(),
                WorkspacePaths::default(),
                serving_before.clone(),
                test_relay_timings,
                Uuid::new_v4(),
            )
            .unwrap();
            srv_relays_before.start();

            let peer_serving_before = ServingController::for_tests_with_protocol(
                peer_data.path(),
                IdentityKey::new(peer_data.path()),
                "http://127.0.0.1:9",
                old_floor,
            )
            .offering_loopback(true);
            peer_serving_before
                .adopt(peer_serving_settings.clone())
                .await
                .unwrap();
            let peer_relays_before = RelayController::new(
                peer_data.path(),
                WorkspacePaths::default(),
                peer_serving_before.clone(),
                test_relay_timings,
                Uuid::new_v4(),
            )
            .unwrap();
            peer_relays_before.start();

            log_in_at_relay(
                srv_relays_before.clone(),
                relay_addr.clone(),
                relay_provider.clone(),
            )
            .await;
            log_in_at_relay(
                peer_relays_before.clone(),
                relay_addr.clone(),
                relay_provider.clone(),
            )
            .await;

            let original_server_pin = serving_before
                .identity()
                .await
                .unwrap()
                .fingerprint()
                .to_hex();
            let custom_grant = PeerGrant::new(
                [
                    PeerCapability::SessionsRead,
                    PeerCapability::SessionsOperate,
                    PeerCapability::ForgeRead,
                ],
                PostureCeiling::Contained,
            );
            let invite = serving_before
                .issue_invite(
                    IssueInviteRequest::offering(vec![Way::Direct(
                        serving_before.address().unwrap(),
                    )])
                    .granting(custom_grant.clone()),
                )
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message))
                .invite;

            let remote = peer_serving_before
                .redeemer()
                .redeem_invite(RedeemInviteRequest {
                    invite,
                    name: Some("workstation".to_owned()),
                    ways: Vec::new(),
                    pair_back: true,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                })
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert_eq!(remote.status, RemoteStatus::Available);
            assert_eq!(remote.fingerprint, original_server_pin);
            assert_eq!(serving_before.list_peers().len(), 1);
            let original_peer_pin = serving_before.list_peers()[0].fingerprint.clone();

            // Verify standing pair-back offer is recorded on BOTH sides.
            let offer_id = serving_before
                .offers()
                .borrow()
                .held
                .iter()
                .find(|offer| offer.fingerprint == original_peer_pin)
                .expect("standing held offer before cutover")
                .id;
            assert!(
                peer_serving_before
                    .offers()
                    .borrow()
                    .made
                    .iter()
                    .any(|offer| offer.id == offer_id && !offer.withdrawn),
                "standing made offer must exist on peer before cutover"
            );

            // Enroll a second peer, shut it down cleanly so it does not consume
            // the tombstone pre-cutover, then revoke it on the server.
            let revoked_material = IdentityMaterial::fresh();
            let revoked_identity = Arc::new(GivenIdentity(revoked_material.clone()));
            let revoked_invite = serving_before
                .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
                    serving_before.address().unwrap(),
                )]))
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message))
                .invite;
            let revoked_redeemer_before = Redeemer::new(
                revoked_peer_data.path(),
                old_floor,
                revoked_identity.clone(),
                RedeemerTimings {
                    direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
                    ..RedeemerTimings::default()
                },
            )
            .unwrap();
            let _ = revoked_redeemer_before
                .redeem_invite(RedeemInviteRequest {
                    invite: revoked_invite,
                    name: Some("workstation".to_owned()),
                    ways: Vec::new(),
                    pair_back: false,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                })
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            revoked_redeemer_before.shutdown().await;
            let revoked_peer_pin = revoked_material.fingerprint().to_hex();
            serving_before
                .remove_peer(&revoked_peer_pin)
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert_eq!(serving_before.list_peers().len(), 1);

            // 2. Upgrade ONE side to the raised floor on its SAME data directory.
            let (
                serving_mid,
                srv_relays_mid,
                peer_serving_mid,
                peer_relays_mid,
                expected_status,
                expected_code,
                expected_side,
            ) = if upgrade_server_first {
                srv_relays_before.shutdown();
                serving_before.shutdown().await;
                let upgraded = ServingController::for_tests_with_protocol(
                    serving_data.path(),
                    IdentityKey::new(serving_data.path()),
                    base_url.clone(),
                    new_floor,
                );
                upgraded.adopt(serving_settings.clone()).await.unwrap();
                let upgraded_relays = RelayController::new(
                    serving_data.path(),
                    WorkspacePaths::default(),
                    upgraded.clone(),
                    test_relay_timings,
                    Uuid::new_v4(),
                )
                .unwrap();
                upgraded_relays.start();
                (
                    upgraded,
                    upgraded_relays,
                    peer_serving_before,
                    peer_relays_before,
                    RemoteStatus::Ahead,
                    SessionErrorCode::PairingPeerBehind,
                    "here",
                )
            } else {
                peer_relays_before.shutdown();
                peer_serving_before.shutdown().await;
                let upgraded = ServingController::for_tests_with_protocol(
                    peer_data.path(),
                    IdentityKey::new(peer_data.path()),
                    "http://127.0.0.1:9",
                    new_floor,
                )
                .offering_loopback(true);
                upgraded.adopt(peer_serving_settings.clone()).await.unwrap();
                let upgraded_relays = RelayController::new(
                    peer_data.path(),
                    WorkspacePaths::default(),
                    upgraded.clone(),
                    test_relay_timings,
                    Uuid::new_v4(),
                )
                .unwrap();
                upgraded_relays.start();
                (
                    serving_before,
                    srv_relays_before,
                    upgraded,
                    upgraded_relays,
                    RemoteStatus::Behind,
                    SessionErrorCode::PairingServerBehind,
                    "there",
                )
            };

            let refused_health = peer_serving_mid
                .redeemer()
                .probe_remote("workstation")
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert_eq!(
                refused_health.status, expected_status,
                "upgrade_server_first={upgrade_server_first}"
            );

            let (refusal_code, refusal_message) = match peer_serving_mid
                .redeemer()
                .ask_remote(
                    "workstation",
                    http::Request::get("/v1/sessions")
                        .body(Full::<Bytes>::default())
                        .unwrap(),
                    None,
                    1024,
                )
                .await
            {
                Err(failure) => (failure.code, failure.message),
                Ok(Carried::Answered(answer)) => {
                    assert_eq!(
                        answer.status(),
                        StatusCode::CONFLICT,
                        "incompatible floor refusal must return 409 Conflict"
                    );
                    let bytes = answer.into_body().collect().await.unwrap().to_bytes();
                    let err: SessionError =
                        serde_json::from_slice(&bytes).expect("refusal body is SessionError");
                    (err.code, err.message)
                }
                Ok(Carried::TooLarge) => {
                    panic!("proxied request across raised floor must be refused")
                }
            };
            assert_eq!(refusal_code, expected_code);
            let lower = refusal_message.to_ascii_lowercase();
            assert!(
                lower.contains(&format!("update shaman {expected_side}"))
                    && !lower.contains("version")
                    && !lower.contains("floor"),
                "refusal guidance must name the side to update without version/floor: {refusal_message:?}"
            );

            // Verify ALL FIVE items survived refusal on BOTH sides:
            // (1) pins
            assert_eq!(peer_serving_mid.redeemer().list_remotes().len(), 1);
            assert_eq!(
                peer_serving_mid.redeemer().list_remotes()[0].fingerprint,
                original_server_pin
            );
            // (2) relay logins
            assert!(
                srv_relays_mid
                    .list()
                    .relays
                    .iter()
                    .any(|r| r.address == relay_addr && r.state == RelayState::LoggedIn),
                "server relay login must survive refusal"
            );
            assert!(
                peer_relays_mid
                    .list()
                    .relays
                    .iter()
                    .any(|r| r.address == relay_addr && r.state == RelayState::LoggedIn),
                "peer relay login must survive refusal"
            );
            // (3) grants & (4) revocations
            let peers_mid = serving_mid.list_peers();
            assert_eq!(peers_mid.len(), 1);
            assert_eq!(peers_mid[0].fingerprint, original_peer_pin);
            assert_eq!(peers_mid[0].grant.grant(), Some(custom_grant.clone()));
            assert!(
                !peers_mid.iter().any(|p| p.fingerprint == revoked_peer_pin),
                "revoked peer must not be resurrected during refusal"
            );
            let tombstones_mid: Vec<String> = serde_json::from_str(
                &std::fs::read_to_string(serving_data.path().join(REVOKED_PEERS_FILE)).unwrap(),
            )
            .unwrap();
            assert!(
                tombstones_mid.contains(&revoked_peer_pin),
                "revocation tombstone must stay on disk during refusal"
            );
            if upgrade_server_first {
                assert!(peers_mid[0].behind, "upgraded server must note peer behind");
            }
            // (5) standing pair-back offers
            assert!(
                serving_mid
                    .offers()
                    .borrow()
                    .held
                    .iter()
                    .any(|offer| offer.id == offer_id),
                "held pair-back offer must survive refusal"
            );
            assert!(
                peer_serving_mid
                    .offers()
                    .borrow()
                    .made
                    .iter()
                    .any(|offer| offer.id == offer_id && !offer.withdrawn),
                "made pair-back offer must survive refusal"
            );

            // 3. Upgrade the REMAINING side to the raised floor on its SAME data
            //    dir: trust-preserving healing with zero second ceremony.
            let (serving_healed, srv_relays_healed, peer_serving_healed, peer_relays_healed) =
                if upgrade_server_first {
                    peer_relays_mid.shutdown();
                    peer_serving_mid.shutdown().await;
                    let upgraded_peer = ServingController::for_tests_with_protocol(
                        peer_data.path(),
                        IdentityKey::new(peer_data.path()),
                        "http://127.0.0.1:9",
                        new_floor,
                    )
                    .offering_loopback(true);
                    upgraded_peer.adopt(peer_serving_settings).await.unwrap();
                    let upgraded_peer_relays = RelayController::new(
                        peer_data.path(),
                        WorkspacePaths::default(),
                        upgraded_peer.clone(),
                        test_relay_timings,
                        Uuid::new_v4(),
                    )
                    .unwrap();
                    upgraded_peer_relays.start();
                    (
                        serving_mid,
                        srv_relays_mid,
                        upgraded_peer,
                        upgraded_peer_relays,
                    )
                } else {
                    srv_relays_mid.shutdown();
                    serving_mid.shutdown().await;
                    let upgraded_server = ServingController::for_tests_with_protocol(
                        serving_data.path(),
                        IdentityKey::new(serving_data.path()),
                        base_url.clone(),
                        new_floor,
                    );
                    upgraded_server.adopt(serving_settings).await.unwrap();
                    let upgraded_srv_relays = RelayController::new(
                        serving_data.path(),
                        WorkspacePaths::default(),
                        upgraded_server.clone(),
                        test_relay_timings,
                        Uuid::new_v4(),
                    )
                    .unwrap();
                    upgraded_srv_relays.start();
                    (
                        upgraded_server,
                        upgraded_srv_relays,
                        peer_serving_mid,
                        peer_relays_mid,
                    )
                };

            // (1) pins preserved
            assert_eq!(
                serving_healed
                    .identity()
                    .await
                    .unwrap()
                    .fingerprint()
                    .to_hex(),
                original_server_pin,
                "server identity must be preserved across upgrade"
            );
            let healed_health = peer_serving_healed
                .redeemer()
                .probe_remote("workstation")
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert_eq!(healed_health.status, RemoteStatus::Available);
            assert_eq!(healed_health.protocol_version, Some(new_floor.version));

            // (2) relay logins survive healing and remain usable against the relay
            let srv_machines = srv_relays_healed
                .machines(&relay_addr)
                .await
                .unwrap_or_else(|e| panic!("server relay machines after heal: {}", e.message));
            assert!(
                matches!(srv_machines.answer, RelayMachinesAnswer::Listed { .. }),
                "server relay login must remain usable after heal: {:?}",
                srv_machines.answer
            );
            let peer_machines = peer_relays_healed
                .machines(&relay_addr)
                .await
                .unwrap_or_else(|e| panic!("peer relay machines after heal: {}", e.message));
            assert!(
                matches!(peer_machines.answer, RelayMachinesAnswer::Listed { .. }),
                "peer relay login must remain usable after heal: {:?}",
                peer_machines.answer
            );

            // (3) grants preserved and behind cleared
            let peers_healed = serving_healed.list_peers();
            assert_eq!(peers_healed.len(), 1);
            assert_eq!(peers_healed[0].fingerprint, original_peer_pin);
            assert!(!peers_healed[0].behind, "healed peer is no longer behind");
            assert_eq!(peers_healed[0].grant.grant(), Some(custom_grant));

            // (4) revocation tombstone survived upgrade: revoked peer at new_floor
            //     is still refused with RemoteStatus::Revoked!
            let revoked_redeemer_healed = Redeemer::new(
                revoked_peer_data.path(),
                new_floor,
                revoked_identity,
                RedeemerTimings {
                    direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
                    ..RedeemerTimings::default()
                },
            )
            .unwrap();
            let revoked_health = revoked_redeemer_healed
                .probe_remote("workstation")
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert_eq!(
                revoked_health.status,
                RemoteStatus::Revoked,
                "revoked peer tombstone must still refuse peer after floor upgrade"
            );
            revoked_redeemer_healed.shutdown().await;

            // (5) standing pair-back offer survived refusal + healing and settles
            //     cleanly once accepted on the healed server!
            assert!(
                serving_healed
                    .offers()
                    .borrow()
                    .held
                    .iter()
                    .any(|offer| offer.id == offer_id),
                "held pair-back offer must survive healing"
            );
            assert!(
                peer_serving_healed
                    .offers()
                    .borrow()
                    .made
                    .iter()
                    .any(|offer| offer.id == offer_id && !offer.withdrawn),
                "made pair-back offer must survive healing"
            );
            serving_healed
                .answer_offer(
                    offer_id,
                    AnswerOfferRequest::Accept {
                        name: "laptop".to_owned(),
                        network_sharing: None,
                    },
                )
                .unwrap_or_else(|failure| panic!("accept surviving offer: {}", failure.message));
            let _ = peer_serving_healed
                .redeemer()
                .probe_remote("workstation")
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if serving_healed
                        .redeemer()
                        .committed_remotes()
                        .iter()
                        .any(|r| {
                            r.name == "laptop"
                                && r.fingerprint == original_peer_pin
                                && r.status == RemoteStatus::Available
                        })
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("surviving pair-back offer settles into live reverse pairing after heal");
            assert!(
                peer_serving_healed
                    .list_peers()
                    .iter()
                    .any(|p| p.fingerprint == original_server_pin),
                "peer must enroll server when surviving pair-back offer settles"
            );

            let asked = peer_serving_healed
                .redeemer()
                .ask_remote(
                    "workstation",
                    http::Request::get("/v1/sessions")
                        .body(Full::<Bytes>::default())
                        .unwrap(),
                    None,
                    1024,
                )
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            let Carried::Answered(answer) = asked else {
                panic!("expected answered response after trust-preserving heal");
            };
            assert_eq!(answer.status(), StatusCode::OK);
            answer.into_body().collect().await.unwrap();
            assert!(seen.recv().await.is_some());

            srv_relays_healed.shutdown();
            peer_relays_healed.shutdown();
            serving_healed.shutdown().await;
            peer_serving_healed.shutdown().await;
            running_relay.shutdown().await.unwrap();
        }
    }

    /// End-to-end server test exercising real `ServingController::enroll`
    /// atomic spend, fresh Prepare + Commit connections, lost reply right after
    /// spend (with a second live way available), zero `/health` inference,
    /// provisional remote + pair-back rollback, previous pairing preservation on
    /// failed replacement, double redemption, and stale tokens.
    #[tokio::test]
    async fn serving_controller_enroll_lost_reply_replacement_double_redemption_and_stale_tokens() {
        use std::{
            net::Ipv4Addr,
            sync::atomic::{AtomicBool, AtomicU64, Ordering},
        };

        use hyper_util::service::TowerToHyperService;
        use tokio::net::TcpListener;

        let serving_data = tempfile::tempdir().unwrap();
        let serving = Arc::new(ServingController::for_tests(
            serving_data.path(),
            IdentityKey::new(serving_data.path()),
            "http://127.0.0.1:9",
        ));
        serving
            .adopt(crate::protocol::ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();
        let server_identity = serving.identity().await.unwrap();

        let drop_after_spend = Arc::new(AtomicBool::new(false));
        let commit_count = Arc::new(AtomicU64::new(0));
        let health_count = Arc::new(AtomicU64::new(0));
        let connection_count = Arc::new(AtomicU64::new(0));

        // Bind two real PQ mTLS 1.3 + HTTP/2 listeners backed by the SAME real
        // `ServingController`, injecting a deterministic connection drop
        // immediately after `ServingController::enroll` atomically spends Commit.
        let acceptor = serving.serving_tls(&server_identity).unwrap().listener;

        let mut addrs = Vec::new();
        let mut tasks = Vec::new();
        for _ in 0..2 {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            addrs.push(listener.local_addr().unwrap());
            let acceptor = acceptor.clone();
            let serving = Arc::clone(&serving);
            let drop_after_spend = Arc::clone(&drop_after_spend);
            let commit_count = Arc::clone(&commit_count);
            let health_count = Arc::clone(&health_count);
            let connection_count = Arc::clone(&connection_count);
            tasks.push(tokio::spawn(async move {
                while let Ok((socket, _)) = listener.accept().await {
                    let acceptor = acceptor.clone();
                    let serving = Arc::clone(&serving);
                    let drop_after_spend = Arc::clone(&drop_after_spend);
                    let commit_count = Arc::clone(&commit_count);
                    let health_count = Arc::clone(&health_count);
                    let connection_count = Arc::clone(&connection_count);
                    tokio::spawn(async move {
                        let Ok(stream) = acceptor.accept(socket).await else {
                            return;
                        };
                        let Ok(auth) =
                            shaman_pairing::pq::AuthenticatedPeerConnection::from_server_connection(
                                stream.get_ref().1,
                                false,
                            )
                        else {
                            return;
                        };
                        connection_count.fetch_add(1, Ordering::AcqRel);
                        let drop_now = Arc::new(tokio::sync::Notify::new());
                        let drop_signal = Arc::clone(&drop_now);
                        let info = ServingConnectionInfo {
                            peer_pin: Some(auth.fingerprint()),
                            peer_identity: Some(auth.identity().clone()),
                            enrollment_token: auth.enrollment_token().cloned(),
                            arrived_via_wsl: false,
                        };
                        let router = Router::new()
                            .route(
                                "/v1/pairing/enroll",
                                axum::routing::post({
                                    let serving = Arc::clone(&serving);
                                    let drop_after_spend = Arc::clone(&drop_after_spend);
                                    let commit_count = Arc::clone(&commit_count);
                                    let drop_signal = Arc::clone(&drop_signal);
                                    move |ConnectInfo(conn): ConnectInfo<ServingConnectionInfo>,
                                          Json(req): Json<EnrollmentRequest>| {
                                        let serving = Arc::clone(&serving);
                                        let drop_after_spend = Arc::clone(&drop_after_spend);
                                        let commit_count = Arc::clone(&commit_count);
                                        let drop_signal = Arc::clone(&drop_signal);
                                        async move {
                                            let is_commit =
                                                matches!(req.phase, EnrollmentPhase::Commit);
                                            if is_commit {
                                                commit_count.fetch_add(1, Ordering::AcqRel);
                                            }
                                            let peer_pin = conn.peer_pin.unwrap();
                                            match serving.enroll(
                                                req,
                                                peer_pin,
                                                conn.peer_identity,
                                                conn.enrollment_token,
                                                conn.arrived_via_wsl,
                                            ) {
                                                Ok(grant) => {
                                                    if is_commit
                                                        && drop_after_spend
                                                            .load(Ordering::Acquire)
                                                    {
                                                        drop_signal.notify_one();
                                                        std::future::pending::<()>().await;
                                                    }
                                                    let phase = if is_commit {
                                                        EnrollmentPhase::Commit
                                                    } else {
                                                        EnrollmentPhase::Prepare
                                                    };
                                                    Json(serving.staged_enrollment_response(
                                                        phase,
                                                        peer_pin,
                                                        "serving-host".to_owned(),
                                                        grant,
                                                    ))
                                                    .into_response()
                                                }
                                                Err(err) => failure_response(err),
                                            }
                                        }
                                    }
                                }),
                            )
                            .route(
                                "/health",
                                axum::routing::get({
                                    let health_count = Arc::clone(&health_count);
                                    move || {
                                        let health_count = Arc::clone(&health_count);
                                        async move {
                                            health_count.fetch_add(1, Ordering::AcqRel);
                                            StatusCode::OK
                                        }
                                    }
                                }),
                            )
                            .layer(axum::Extension(ConnectInfo(info)));
                        let service = TowerToHyperService::new(router);
                        let h2 = hyper::server::conn::http2::Builder::new(TokioExecutor::new());
                        tokio::select! {
                            _ = h2.serve_connection(TokioIo::new(stream), service) => {}
                            () = drop_now.notified() => {}
                        }
                    });
                }
            }));
        }

        let peer_a_data = tempfile::tempdir().unwrap();
        let peer_a = ServingController::for_tests(
            peer_a_data.path(),
            IdentityKey::new(peer_a_data.path()),
            "http://127.0.0.1:9",
        )
        .offering_loopback(true);
        // Turn Serving on for peer_a so it can offer pair-back during redemption.
        peer_a
            .adopt(crate::protocol::ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();

        let peer_b_data = tempfile::tempdir().unwrap();
        let peer_b = ServingController::for_tests(
            peer_b_data.path(),
            IdentityKey::new(peer_b_data.path()),
            "http://127.0.0.1:9",
        );

        let ways = vec![Way::Direct(addrs[0]), Way::Direct(addrs[1])];

        // 1. Lost reply immediately after atomic spend on new pairing with pair_back=true.
        drop_after_spend.store(true, Ordering::Release);
        let first_invite = serving
            .issue_invite(IssueInviteRequest::offering(ways.clone()))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message))
            .invite;
        let err = peer_a
            .redeemer()
            .redeem_invite(RedeemInviteRequest {
                invite: first_invite.clone(),
                name: Some("workstation".to_owned()),
                ways: Vec::new(),
                pair_back: true,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .await
            .expect_err("lost Commit reply must surface PairingOutcomeUnknown");
        assert_eq!(err.code, SessionErrorCode::PairingOutcomeUnknown);
        assert_eq!(
            connection_count.load(Ordering::Acquire),
            2,
            "fresh Prepare + fresh Commit"
        );
        assert_eq!(
            commit_count.load(Ordering::Acquire),
            1,
            "exactly one Commit across both ways"
        );
        assert_eq!(
            health_count.load(Ordering::Acquire),
            0,
            "no /health inference"
        );
        assert!(
            peer_a.redeemer().list_remotes().is_empty(),
            "provisional remote discarded"
        );
        assert!(
            peer_a.offers().borrow().made.is_empty(),
            "provisional pair-back offer discarded"
        );
        assert_eq!(
            serving.list_peers().len(),
            1,
            "server spent token atomically once"
        );

        // Reusing the spent invite fails with InviteSpent.
        drop_after_spend.store(false, Ordering::Release);
        let reuse_err = peer_a
            .redeemer()
            .redeem_invite(RedeemInviteRequest {
                invite: first_invite,
                name: Some("workstation".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .await
            .expect_err("spent invite must be rejected");
        assert_eq!(reuse_err.code, SessionErrorCode::InviteSpent);

        // 2. Fresh invite succeeds for new pairing.
        let second_invite = serving
            .issue_invite(IssueInviteRequest::offering(ways.clone()))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message))
            .invite;
        let paired = peer_a
            .redeemer()
            .redeem_invite(RedeemInviteRequest {
                invite: second_invite,
                name: Some("workstation".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .await
            .unwrap_or_else(|e| panic!("fresh invite pairs cleanly: {}", e.message));
        assert_eq!(paired.name, "workstation");

        // 3. Replacement with lost reply preserves previous `"workstation"` pairing.
        commit_count.store(0, Ordering::Release);
        health_count.store(0, Ordering::Release);
        drop_after_spend.store(true, Ordering::Release);
        let replace_invite = serving
            .issue_invite(IssueInviteRequest::offering(ways.clone()))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message))
            .invite;
        let reviewed = peer_a
            .redeemer()
            .verify_invite(crate::protocol::PrepareInviteRequest {
                invite: replace_invite.clone(),
                ways: vec![],
            })
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(reviewed.previous.len(), 1);
        let replace_err = peer_a
            .redeemer()
            .accept_review(
                reviewed.reference,
                RedeemInviteRequest::unreviewed(
                    replace_invite,
                    Some("studio".into()),
                    vec![],
                    true,
                ),
            )
            .unwrap_or_else(|e| panic!("{}", e.message))
            .await
            .expect_err("lost replacement reply surfaces uncertainty");
        assert_eq!(replace_err.code, SessionErrorCode::PairingOutcomeUnknown);
        assert_eq!(commit_count.load(Ordering::Acquire), 1);
        // A standing check may now run, but even a healthy previous
        // connection cannot turn this outcome into success.
        assert_eq!(
            peer_a
                .redeemer()
                .list_remotes()
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            ["workstation"],
            "previous pairing preserved after failed replacement"
        );
        assert!(peer_a.offers().borrow().made.is_empty());

        // 4. Stale (superseded) token and double redemption.
        drop_after_spend.store(false, Ordering::Release);
        let superseded_invite = serving
            .issue_invite(IssueInviteRequest::offering(ways.clone()))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message))
            .invite;
        let live_invite = serving
            .issue_invite(IssueInviteRequest::offering(ways))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message))
            .invite;
        let stale_err = peer_b
            .redeemer()
            .redeem_invite(RedeemInviteRequest {
                invite: superseded_invite,
                name: Some("desk".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .await
            .expect_err("superseded invite rejected");
        assert_eq!(stale_err.code, SessionErrorCode::InviteSuperseded);

        let (r1, r2) = tokio::join!(
            peer_a.redeemer().redeem_as(
                crate::pairing::parse_invite(&live_invite)
                    .unwrap_or_else(|e| panic!("{}", e.message)),
                RedeemInviteRequest {
                    invite: String::new().into(),
                    name: Some("studio".to_owned()),
                    ways: Vec::new(),
                    pair_back: false,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
                crate::pairing::Redemption {
                    peer_name: Some("laptop".to_owned()),
                    replacing: true,
                    ..Default::default()
                },
            ),
            peer_b.redeemer().redeem_invite(RedeemInviteRequest {
                invite: live_invite,
                name: Some("desk".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            }),
        );
        match (r1, r2) {
            (Ok(_), Err(err)) | (Err(err), Ok(_)) => {
                assert_eq!(err.code, SessionErrorCode::InviteSpent);
            }
            (Ok(_), Ok(_)) => panic!("double redemption must never succeed twice"),
            (Err(a), Err(b)) => panic!(
                "expected one winner, got errors: {:?} ({}) and {:?} ({})",
                a.code, a.message, b.code, b.message
            ),
        }

        for task in tasks {
            task.abort();
        }
        peer_a.shutdown().await;
        peer_b.shutdown().await;
        serving.shutdown().await;
    }

    #[tokio::test]
    async fn standard_serving_skips_ineligible_manual_ways_normalizes_mapped_ipv4_and_enforces_limit()
     {
        use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};

        let data = tempfile::tempdir().unwrap();
        // Production DirectAddressPolicy::STANDARD (no loopback opt-in).
        let serving = ServingController::new(
            IdentityKey::new(data.path()),
            |identity| {
                Redeemer::new(
                    data.path(),
                    PairingProtocol::CURRENT,
                    identity,
                    crate::pairing::RedeemerTimings::default(),
                )
            },
            tokio::time::Duration::from_secs(60),
            "http://127.0.0.1:9".to_owned(),
            "token".to_owned(),
        )
        .unwrap();
        serving
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();
        let port = serving.address().unwrap().port();

        // Mixed manual ways: ineligible direct entries (link-local v4 & v6,
        // loopback, unspecified, multicast, broadcast, interface-scoped IPv6,
        // port zero) are skipped without discarding eligible LAN / VPN / ULA /
        // mapped-IPv4 / global ways.
        let scoped = SocketAddr::V6(SocketAddrV6::new(
            "2001:db8::9".parse::<Ipv6Addr>().unwrap(),
            port,
            0,
            2,
        ));
        let issued = serving
            .issue_invite(IssueInviteRequest::offering(vec![
                Way::Direct(SocketAddr::new("fe80::1".parse().unwrap(), port)),
                Way::Direct(SocketAddr::new("169.254.1.2".parse().unwrap(), port)),
                Way::Direct(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)),
                Way::Direct(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port)),
                Way::Direct(SocketAddr::new("224.0.0.1".parse().unwrap(), port)),
                Way::Direct(SocketAddr::new("255.255.255.255".parse().unwrap(), port)),
                Way::Direct(scoped),
                Way::Direct(SocketAddr::new("192.168.1.20".parse().unwrap(), 0)),
                Way::Direct(SocketAddr::new(
                    "::ffff:192.168.1.20".parse().unwrap(),
                    port,
                )),
                Way::Direct(SocketAddr::new("100.64.0.7".parse().unwrap(), port)),
                Way::Direct(SocketAddr::new("fd7a:115c::1".parse().unwrap(), port)),
            ]))
            .await
            .unwrap_or_else(|e| panic!("eligible ways survive: {}", e.message));
        assert_eq!(
            issued.ways,
            vec![
                Way::Direct(SocketAddr::new("192.168.1.20".parse().unwrap(), port)),
                Way::Direct(SocketAddr::new("100.64.0.7".parse().unwrap(), port)),
                Way::Direct(SocketAddr::new("fd7a:115c::1".parse().unwrap(), port)),
            ]
        );

        // Ineligible-only manual ways are refused cleanly.
        let refused = serving
            .issue_invite(IssueInviteRequest::offering(vec![
                Way::Direct(SocketAddr::new("fe80::1".parse().unwrap(), port)),
                Way::Direct(SocketAddr::new("169.254.1.2".parse().unwrap(), port)),
                Way::Direct(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)),
            ]))
            .await
            .expect_err("ineligible-only ways must be rejected");
        assert_eq!(refused.code, SessionErrorCode::InvalidInviteWays);

        // Exceeding 64 direct ways is rejected locally without truncating.
        let too_many: Vec<Way> = (0..=MAX_DIRECT_ADDRESSES)
            .map(|i| {
                let third = u8::try_from(i / 250).unwrap();
                let fourth = u8::try_from((i % 250) + 1).unwrap();
                Way::Direct(SocketAddr::V4(SocketAddrV4::new(
                    Ipv4Addr::new(10, 2, third, fourth),
                    port,
                )))
            })
            .collect();
        let overflow = serving
            .issue_invite(IssueInviteRequest::offering(too_many))
            .await
            .expect_err("65 direct ways must be rejected");
        assert_eq!(overflow.code, SessionErrorCode::InvalidInviteWays);
        assert!(overflow.message.contains("64"), "{}", overflow.message);

        // Previewing an invite with legacy link-local + loopback + mapped IPv4
        // skips ineligible entries and normalizes mapped IPv4.
        let mut raw = Vec::new();
        raw.extend_from_slice(test_pin(b"legacy").as_bytes());
        raw.extend_from_slice(&[9_u8; 32]);
        raw.push(4);
        raw.extend_from_slice(b"desk");
        // fe80::1:7777
        raw.push(shaman_pairing::invite_v2::WAY_TYPE_IPV6);
        raw.push(18);
        raw.extend_from_slice(&"fe80::1".parse::<Ipv6Addr>().unwrap().octets());
        raw.extend_from_slice(&7777_u16.to_be_bytes());
        // 169.254.1.2:7777
        raw.extend_from_slice(&[
            shaman_pairing::invite_v2::WAY_TYPE_IPV4,
            6,
            169,
            254,
            1,
            2,
            0x1e,
            0x61,
        ]);
        // 127.0.0.1:7777
        raw.extend_from_slice(&[
            shaman_pairing::invite_v2::WAY_TYPE_IPV4,
            6,
            127,
            0,
            0,
            1,
            0x1e,
            0x61,
        ]);
        // ::ffff:192.168.1.20:7777
        raw.push(shaman_pairing::invite_v2::WAY_TYPE_IPV6);
        raw.push(18);
        raw.extend_from_slice(&"::ffff:192.168.1.20".parse::<Ipv6Addr>().unwrap().octets());
        raw.extend_from_slice(&7777_u16.to_be_bytes());
        let encoded = format!(
            "{}{}",
            shaman_pairing::invite_v2::INVITE_V2_PREFIX,
            data_encoding_base32_nopad(&raw)
        );
        let preview = serving
            .preview_invite(&encoded)
            .unwrap_or_else(|e| panic!("preview should succeed: {}", e.message));
        assert_eq!(
            preview.ways,
            vec![Way::Direct("192.168.1.20:7777".parse().unwrap())]
        );

        serving.shutdown().await;
    }

    fn data_encoding_base32_nopad(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let mut out = String::new();
        let mut buffer = 0_u16;
        let mut bits = 0_u8;
        for &byte in bytes {
            buffer = (buffer << 8) | u16::from(byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(ALPHABET[usize::from((buffer >> bits) & 0x1f)] as char);
            }
        }
        if bits > 0 {
            out.push(ALPHABET[usize::from((buffer << (5 - bits)) & 0x1f)] as char);
        }
        out
    }

    async fn enroll_test_peer(
        serving: &ServingController,
        peer_pin: Fingerprint,
        peer_name: &str,
        grant: PeerGrant,
    ) -> shaman_pairing::EnrollmentResponse {
        let issued = serving
            .issue_invite(
                IssueInviteRequest::offering(vec![Way::Direct("192.0.2.1:7777".parse().unwrap())])
                    .granting(grant),
            )
            .await
            .unwrap_or_else(|e| panic!("issue invite failed: {}", e.message));
        let parsed = parse_invite(&issued.invite)
            .unwrap_or_else(|e| panic!("parse invite failed: {}", e.message));

        // Prepare MUST NEVER carry a discovery secret.
        let prepare_grant = serving
            .enroll(
                EnrollmentRequest {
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
                },
                peer_pin,
                None,
                Some(parsed.token.clone()),
                false,
            )
            .unwrap_or_else(|e| panic!("prepare failed: {}", e.message));
        let prepare_staged = serving.staged_enrollment_response(
            EnrollmentPhase::Prepare,
            peer_pin,
            "server".to_owned(),
            prepare_grant,
        );
        assert!(
            prepare_staged.discovery_secret.is_none(),
            "Prepare response must never carry a discovery secret"
        );
        assert!(
            !serde_json::to_string(&prepare_staged)
                .unwrap()
                .contains("discovery_secret"),
            "Prepare JSON must exclude discovery_secret"
        );

        let commit_grant = serving
            .enroll(
                EnrollmentRequest {
                    protocol_version: PairingProtocol::CURRENT.version,
                    phase: EnrollmentPhase::Commit,
                    hostname: Some(peer_name.to_owned()),
                    offer: None,
                    network_sharing: None,
                    network_sharing_seq: None,
                    acked_serving_share: None,
                    offer_network_read: None,
                    offer_network_sharing: None,
                    network_sharing_reviewed: false,
                    retained_identity: false,
                },
                peer_pin,
                None,
                Some(parsed.token),
                false,
            )
            .unwrap_or_else(|e| panic!("commit failed: {}", e.message));
        serving.staged_enrollment_response(
            EnrollmentPhase::Commit,
            peer_pin,
            "server".to_owned(),
            commit_grant,
        )
    }

    #[tokio::test]
    async fn discovery_secret_lifecycle_single_bulk_withdrawal_grants_pause_and_shutdown() {
        use std::net::Ipv4Addr;

        let dir = tempfile::tempdir().unwrap();
        let serving = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        );
        serving
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();
        let server_pin = serving.identity().await.unwrap().fingerprint();

        // Enroll active Peer A and PAUSED Peer B (empty capabilities).
        let peer_a = test_pin(b"peer-a-discovery");
        let peer_b = test_pin(b"peer-b-paused-discovery");
        let active_grant = PeerGrant::new(
            vec![
                PeerCapability::SessionsRead,
                PeerCapability::SessionsOperate,
            ],
            PostureCeiling::Ask,
        );
        let paused_grant = PeerGrant::new(Vec::<PeerCapability>::new(), PostureCeiling::Ask);

        let commit_a = enroll_test_peer(&serving, peer_a, "peer-a", active_grant.clone()).await;
        let s1 = commit_a
            .discovery_secret
            .clone()
            .expect("Commit includes discovery secret");
        let gen1 = serving.discovery_publication().generation();
        assert!(serving.can_publish_discovery(gen1));
        let mut pub_rx = serving.subscribe_discovery_publication();
        let mut upd_rx = serving.subscribe_discovery_updates();
        assert_eq!(pub_rx.borrow_and_update().secret(), Some(&s1));
        let _ = *upd_rx.borrow_and_update();

        let commit_b = enroll_test_peer(&serving, peer_b, "peer-b", paused_grant.clone()).await;
        assert_eq!(
            commit_b.discovery_secret,
            Some(s1.clone()),
            "paused enrolled peer receives the exact same serving discovery secret on Commit"
        );
        assert_eq!(
            serving
                .staged_pairing_update(peer_b)
                .unwrap()
                .discovery_secret,
            Some(s1.clone()),
            "paused enrolled peer receives the serving discovery secret in updates"
        );

        // UI / peer listings NEVER expose the discovery secret.
        let listed_json = serde_json::to_string(&serving.list_peers()).unwrap();
        assert!(!listed_json.contains(&s1.to_base64url()));

        // Grant edit and pause preserve the exact secret and generation!
        serving
            .update_peer(
                &peer_a.to_hex(),
                &UpdatePeerRequest {
                    grant: paused_grant.clone().into(),
                    add_capabilities: Vec::new(),
                    expected_revision: None,
                    remove_capabilities: Vec::new(),
                },
            )
            .unwrap_or_else(|e| panic!("pause peer A failed: {}", e.message));
        assert_eq!(
            serving.discovery_publication(),
            ServingDiscoveryPublication::Ready {
                serving_pin: server_pin,
                generation: gen1,
                secret: s1.clone(),
            }
        );

        // Serving shutdown + controller restart preserve the exact secret and generation!
        serving.shutdown().await;
        let restarted = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        );
        assert_eq!(
            restarted.discovery_publication(),
            ServingDiscoveryPublication::Ready {
                serving_pin: server_pin,
                generation: gen1,
                secret: s1.clone(),
            }
        );

        // Single removal of Peer A: stops old publication, durably invalidates, rotates to S2.
        let mut restarted_pub_rx = restarted.subscribe_discovery_publication();
        let restarted_upd_rx = restarted.subscribe_discovery_updates();
        restarted
            .remove_peer(&peer_a.to_hex())
            .unwrap_or_else(|e| panic!("remove peer A failed: {}", e.message));
        assert!(restarted_pub_rx.has_changed().unwrap());
        assert!(restarted_upd_rx.has_changed().unwrap());
        let s2 = restarted_pub_rx
            .borrow_and_update()
            .secret()
            .expect("rotated active secret")
            .clone();
        let gen2 = restarted.discovery_publication().generation();
        assert_ne!(s2, s1);
        assert!(gen2 > gen1);
        assert!(!restarted.can_publish_discovery(gen1));
        assert!(restarted.can_publish_discovery(gen2));
        // Removed Peer A gets None from staged updates; paused remaining Peer B gets S2!
        assert!(restarted.staged_pairing_update(peer_a).is_none());
        assert_eq!(
            restarted
                .staged_pairing_update(peer_b)
                .unwrap()
                .discovery_secret,
            Some(s2.clone())
        );

        // Accepted withdrawal of Peer B: stops publication, durably invalidates, rotates to S3.
        restarted
            .withdraw_peer(peer_b)
            .unwrap_or_else(|e| panic!("withdraw peer B failed: {}", e.message));
        let s3 = restarted
            .discovery_publication()
            .secret()
            .expect("rotated active secret after withdrawal")
            .clone();
        let gen3 = restarted.discovery_publication().generation();
        assert_ne!(s3, s2);
        assert!(gen3 > gen2);
        assert!(restarted.staged_pairing_update(peer_b).is_none());
        // Zero enrolled peers remain -> advertiser must NOT publish.
        assert!(!restarted.can_publish_discovery(gen3));

        // Re-enroll Peer C and Peer D, then bulk-remove: rotates to S4 and suppresses advertising.
        restarted
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();
        let peer_c = test_pin(b"peer-c-bulk");
        let peer_d = test_pin(b"peer-d-bulk");
        let commit_c = enroll_test_peer(&restarted, peer_c, "peer-c", active_grant.clone()).await;
        let commit_d = enroll_test_peer(&restarted, peer_d, "peer-d", active_grant).await;
        assert_eq!(commit_c.discovery_secret, Some(s3.clone()));
        assert_eq!(commit_d.discovery_secret, Some(s3.clone()));
        assert!(restarted.can_publish_discovery(gen3));

        let removed = restarted
            .remove_every_peer()
            .unwrap_or_else(|e| panic!("remove_every_peer failed: {}", e.message));
        assert_eq!(removed.removed, 2);
        let s4 = restarted
            .discovery_publication()
            .secret()
            .expect("rotated secret after bulk removal")
            .clone();
        let gen4 = restarted.discovery_publication().generation();
        assert_ne!(s4, s3);
        assert!(gen4 > gen3);
        assert!(!restarted.can_publish_discovery(gen3));
        assert!(!restarted.can_publish_discovery(gen4));
    }

    #[tokio::test]
    async fn discovery_secret_interrupted_writes_suppress_discovery_never_removal_and_fail_closed_on_restart()
     {
        use std::{
            net::Ipv4Addr,
            sync::atomic::{AtomicUsize, Ordering},
        };

        // Case 1: Invalidation write (Step A) fails during remove_peer.
        let dir1 = tempfile::tempdir().unwrap();
        let serving1 = ServingController::for_tests(
            dir1.path(),
            IdentityKey::new(dir1.path()),
            "http://127.0.0.1:9",
        );
        serving1
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();
        let peer_a = test_pin(b"interrupted-a");
        let peer_b = test_pin(b"interrupted-b");
        let grant = PeerGrant::new(vec![PeerCapability::SessionsRead], PostureCeiling::Ask);
        let _ = enroll_test_peer(&serving1, peer_a, "peer-a", grant.clone()).await;
        let _ = enroll_test_peer(&serving1, peer_b, "peer-b", grant.clone()).await;

        serving1.set_discovery_secret_hooks(
            Arc::new(|_, _| anyhow::bail!("simulated disk full on invalidation")),
            None,
        );
        serving1
            .remove_peer(&peer_a.to_hex())
            .unwrap_or_else(|e| panic!("unsafe discovery must never block removal: {}", e.message));
        assert_eq!(serving1.peer_count(), 1);
        assert!(serving1.discovery_publication().is_suppressed());
        assert!(
            serving1
                .staged_pairing_update(peer_b)
                .unwrap()
                .discovery_secret
                .is_none()
        );
        serving1.shutdown().await;

        // Restarting MUST detect peer_a disappeared from peers.json while old file still
        // authorized peer_a, and stay fail-closed!
        let restarted1 = ServingController::for_tests(
            dir1.path(),
            IdentityKey::new(dir1.path()),
            "http://127.0.0.1:9",
        );
        assert!(restarted1.discovery_publication().is_suppressed());
        // Removal from fail-closed unsafe state still works!
        restarted1
            .remove_peer(&peer_b.to_hex())
            .unwrap_or_else(|e| panic!("removal from unsafe state must succeed: {}", e.message));
        assert_eq!(restarted1.peer_count(), 0);

        // Case 2: Step A (invalidation) succeeds, Step C (new secret write) fails during withdrawal.
        let dir2 = tempfile::tempdir().unwrap();
        let serving2 = ServingController::for_tests(
            dir2.path(),
            IdentityKey::new(dir2.path()),
            "http://127.0.0.1:9",
        );
        serving2
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();
        let commit_a2 = enroll_test_peer(&serving2, peer_a, "peer-a", grant.clone()).await;
        let old_secret2 = commit_a2.discovery_secret.clone().unwrap();
        let _ = enroll_test_peer(&serving2, peer_b, "peer-b", grant).await;

        let writes = Arc::new(AtomicUsize::new(0));
        let writes_hook = Arc::clone(&writes);
        serving2.set_discovery_secret_hooks(
            Arc::new(move |path, bytes| {
                if writes_hook.fetch_add(1, Ordering::SeqCst) == 0 {
                    shaman_private_files::replace_private_file(path, bytes)
                } else {
                    anyhow::bail!("simulated crash before writing replacement secret")
                }
            }),
            None,
        );
        serving2.withdraw_peer(peer_a).unwrap_or_else(|e| {
            panic!(
                "withdrawal must succeed despite rekey failure: {}",
                e.message
            )
        });
        assert_eq!(serving2.peer_count(), 1);
        assert!(serving2.discovery_publication().is_suppressed());
        serving2.shutdown().await;

        // Restarting from durable `Invalidated` safely mints a fresh secret (distinct
        // from `old_secret2`) authorized ONLY for surviving `peer_b`!
        let restarted2 = ServingController::for_tests(
            dir2.path(),
            IdentityKey::new(dir2.path()),
            "http://127.0.0.1:9",
        );
        let recovered_secret = restarted2
            .discovery_publication()
            .secret()
            .expect("restart from durable Invalidated recovers cleanly with a fresh secret")
            .clone();
        assert_ne!(recovered_secret, old_secret2);
        assert!(restarted2.staged_pairing_update(peer_a).is_none());
        assert_eq!(
            restarted2
                .staged_pairing_update(peer_b)
                .unwrap()
                .discovery_secret,
            Some(recovered_secret)
        );
    }

    #[tokio::test]
    async fn discovery_secret_concurrent_removal_never_leaks_replacement_secret_or_stray_pin() {
        use std::{net::Ipv4Addr, sync::mpsc};

        let dir = tempfile::tempdir().unwrap();
        let serving = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        );
        serving
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();

        let peer_a = test_pin(b"toctou-peer-a");
        let peer_b = test_pin(b"toctou-peer-b");
        let grant = PeerGrant::new(vec![PeerCapability::SessionsRead], PostureCeiling::Ask);
        let commit_a = enroll_test_peer(&serving, peer_a, "peer-a", grant.clone()).await;
        let s1 = commit_a.discovery_secret.unwrap();
        let _ = enroll_test_peer(&serving, peer_b, "peer-b", grant.clone()).await;

        // Pause `remove_peer(peer_a)` midway through writing `Invalidated` while it holds
        // `peers.changing`, and concurrently invoke `staged_pairing_update(peer_a)` and
        // `staged_enrollment_response(Commit, peer_a, ...)`.
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(StdMutex::new(release_rx));
        let entered_tx = Arc::new(StdMutex::new(Some(entered_tx)));
        serving.set_discovery_secret_hooks(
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

        let serving_remove = serving.clone();
        let peer_a_id = peer_a.to_hex();
        let remove_thread = std::thread::spawn(move || serving_remove.remove_peer(&peer_a_id));

        // Wait until `remove_peer` is inside Step A invalidation under `peers.changing`.
        entered_rx.recv().unwrap();

        let serving_reader = serving.clone();
        let grant_reader = grant.clone();
        let reader_thread = std::thread::spawn(move || {
            let upd = serving_reader.staged_pairing_update(peer_a);
            let resp = serving_reader.staged_enrollment_response(
                EnrollmentPhase::Commit,
                peer_a,
                "server".to_owned(),
                EnrollmentOutcome {
                    grant: grant_reader,
                    serving_share: false,
                    server_retained_identity: false,
                    committed_sharing: None,
                },
            );
            (upd, resp)
        });

        // Release removal so it completes rotation to S2, then unblocks the reader.
        release_tx.send(()).unwrap();
        remove_thread
            .join()
            .unwrap()
            .unwrap_or_else(|e| panic!("remove_peer failed: {}", e.message));
        let (late_update, late_commit_resp) = reader_thread.join().unwrap();

        // Removed peer MUST NEVER observe the replacement secret or be re-added to authorized_pins!
        assert!(late_update.is_none());
        assert!(late_commit_resp.discovery_secret.is_none());
        let s2 = serving
            .discovery_publication()
            .secret()
            .expect("active S2")
            .clone();
        assert_ne!(s2, s1);

        let persisted =
            std::fs::read_to_string(dir.path().join(SERVING_DISCOVERY_SECRET_FILE)).unwrap();
        assert!(!persisted.contains(&peer_a.to_hex()));
        assert!(persisted.contains(&peer_b.to_hex()));

        // Restarting MUST stay Ready with S2 (no stray removed pin causing UnsafeState)!
        serving.shutdown().await;
        let restarted = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        );
        assert_eq!(restarted.discovery_publication().secret(), Some(&s2));
    }

    #[tokio::test]
    async fn discovery_secret_mutual_directions_independent_and_offline_catchup_without_fingerprint_fallback()
     {
        use std::net::Ipv4Addr;

        use shaman_pairing::{
            DiscoveryApplyOutcome, REMOTES_FILE, StoredRemote,
            discovery::{DiscoveryInstance, DiscoveryNonce},
        };

        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let dir_c = tempfile::tempdir().unwrap();

        let server_a = ServingController::for_tests(
            dir_a.path(),
            IdentityKey::new(dir_a.path()),
            "http://127.0.0.1:9",
        );
        let server_b = ServingController::for_tests(
            dir_b.path(),
            IdentityKey::new(dir_b.path()),
            "http://127.0.0.1:9",
        );
        let server_c = ServingController::for_tests(
            dir_c.path(),
            IdentityKey::new(dir_c.path()),
            "http://127.0.0.1:9",
        );
        for server in [&server_a, &server_b, &server_c] {
            server
                .adopt(ServingSettings {
                    enabled: true,
                    listener: true,
                    port: 0,
                    bind_address: Ipv4Addr::LOCALHOST.into(),
                    relays: Vec::new(),
                    ..ServingSettings::default()
                })
                .await
                .unwrap();
        }
        let pin_a = server_a.identity().await.unwrap().fingerprint();
        let pin_b = server_b.identity().await.unwrap().fingerprint();
        let pin_c = server_c.identity().await.unwrap().fingerprint();

        let grant = PeerGrant::new(vec![PeerCapability::SessionsRead], PostureCeiling::Ask);
        // Mutual pairing: A serves B & C; B serves A.
        let commit_b_on_a = enroll_test_peer(&server_a, pin_b, "server-b", grant.clone()).await;
        let _commit_c_on_a = enroll_test_peer(&server_a, pin_c, "server-c", grant.clone()).await;
        let commit_a_on_b = enroll_test_peer(&server_b, pin_a, "server-a", grant).await;

        let s_a1 = commit_b_on_a.discovery_secret.clone().unwrap();
        let s_b1 = commit_a_on_b.discovery_secret.clone().unwrap();
        assert_ne!(s_a1, s_b1);

        // Seed committed remote records in A's, B's, and C's redeemers.
        let make_stored = |name: &str, pin: Fingerprint| StoredRemote {
            remote: crate::protocol::Remote {
                edit_revision: Default::default(),
                name: name.to_owned(),
                fingerprint: pin.to_hex(),
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
                status: crate::protocol::RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: pin,
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: Default::default(),
        };
        let remote_b_on_a = make_stored("server-b", pin_b);
        let remote_a_on_b = make_stored("server-a", pin_a);
        let remote_a_on_c = make_stored("server-a", pin_a);
        write_private_json(
            &dir_a.path().join(REMOTES_FILE),
            &vec![remote_b_on_a.clone()],
        )
        .unwrap();
        write_private_json(
            &dir_b.path().join(REMOTES_FILE),
            &vec![remote_a_on_b.clone()],
        )
        .unwrap();
        write_private_json(
            &dir_c.path().join(REMOTES_FILE),
            &vec![remote_a_on_c.clone()],
        )
        .unwrap();

        // Reload controllers so their redeemers load the seeded remotes cleanly.
        server_a.shutdown().await;
        server_b.shutdown().await;
        server_c.shutdown().await;
        let server_a = ServingController::for_tests(
            dir_a.path(),
            IdentityKey::new(dir_a.path()),
            "http://127.0.0.1:9",
        );
        let server_b = ServingController::for_tests(
            dir_b.path(),
            IdentityKey::new(dir_b.path()),
            "http://127.0.0.1:9",
        );
        let server_c = ServingController::for_tests(
            dir_c.path(),
            IdentityKey::new(dir_c.path()),
            "http://127.0.0.1:9",
        );

        // A learns B's secret (direction B -> A); B learns A's secret (direction A -> B).
        // C has NOT learned A's secret yet (legacy/bootstrap peer).
        assert_eq!(
            server_a.redeemer().apply_staged_commit_discovery(
                &remote_b_on_a,
                server_a.redeemer().identity_epoch(),
                server_a.redeemer().next_discovery_update_seq(),
                &commit_a_on_b,
            ),
            DiscoveryApplyOutcome::Applied
        );
        assert_eq!(
            server_b.redeemer().apply_staged_commit_discovery(
                &remote_a_on_b,
                server_b.redeemer().identity_epoch(),
                server_b.redeemer().next_discovery_update_seq(),
                &commit_b_on_a,
            ),
            DiscoveryApplyOutcome::Applied
        );

        let nonce1 = DiscoveryNonce::from_bytes([0x11; 16]);
        let beacon_a1 = DiscoveryInstance::for_announcement(&s_a1, &pin_a, nonce1).encode();
        assert_eq!(
            server_b
                .redeemer()
                .match_discovery_instance(&beacon_a1)
                .len(),
            1
        );
        // C has no secret yet: NO fingerprint fallback!
        assert!(
            server_c
                .redeemer()
                .match_discovery_instance(&beacon_a1)
                .is_empty()
        );

        // C catches up over an authenticated update and now matches A's beacon!
        let update_for_c = server_a.staged_pairing_update(pin_c).unwrap();
        assert_eq!(
            server_c.redeemer().apply_staged_update_discovery(
                &remote_a_on_c,
                server_c.redeemer().identity_epoch(),
                server_c.redeemer().next_discovery_update_seq(),
                &update_for_c,
            ),
            DiscoveryApplyOutcome::Applied
        );
        assert_eq!(
            server_c
                .redeemer()
                .match_discovery_instance(&beacon_a1)
                .len(),
            1
        );

        // Direction independence: remove Peer C on Server A -> rotates A's serving secret
        // (S_A1 -> S_A2) while leaving A's redeemed secret for Remote B (S_B1) UNTOUCHED!
        server_a
            .remove_peer(&pin_c.to_hex())
            .unwrap_or_else(|e| panic!("remove C failed: {}", e.message));
        let s_a2 = server_a.discovery_publication().secret().unwrap().clone();
        assert_ne!(s_a2, s_a1);
        assert_eq!(
            server_a.redeemer().discovery_secret_for("server-b"),
            Some(s_b1.clone()),
            "rotating A's serving secret must not alter A's redeemed secret for B"
        );

        // Offline catch-up for B: B was offline during rotation, so its stale S_A1 rejects
        // A's new announcement under S_A2 (no fingerprint fallback!).
        let nonce2 = DiscoveryNonce::from_bytes([0x22; 16]);
        let beacon_a2 = DiscoveryInstance::for_announcement(&s_a2, &pin_a, nonce2).encode();
        assert!(
            server_b
                .redeemer()
                .match_discovery_instance(&beacon_a2)
                .is_empty(),
            "stale discovery secret must not match rotated announcement"
        );

        // B reconnects over a working authenticated way and receives the rotated secret S_A2.
        let catchup_for_b = server_a.staged_pairing_update(pin_b).unwrap();
        assert_eq!(catchup_for_b.discovery_secret, Some(s_a2.clone()));
        assert_eq!(
            server_b.redeemer().apply_staged_update_discovery(
                &remote_a_on_b,
                server_b.redeemer().identity_epoch(),
                server_b.redeemer().next_discovery_update_seq(),
                &catchup_for_b,
            ),
            DiscoveryApplyOutcome::Applied
        );
        assert_eq!(
            server_b
                .redeemer()
                .match_discovery_instance(&beacon_a2)
                .len(),
            1
        );
        assert!(
            server_b
                .redeemer()
                .match_discovery_instance(&beacon_a1)
                .is_empty()
        );

        // Local removal of Remote B on Server A (unreachable/without contacting B):
        // clears A's local secret for B while leaving BOTH A's serving secret (S_A2) and
        // B's serving secret (S_B1) untouched!
        server_a
            .redeemer()
            .delete_remote("server-b")
            .unwrap_or_else(|e| panic!("delete remote B failed: {}", e.message));
        assert!(
            server_a
                .redeemer()
                .discovery_secret_for("server-b")
                .is_none()
        );
        assert_eq!(server_a.discovery_publication().secret(), Some(&s_a2));
        assert_eq!(server_b.discovery_publication().secret(), Some(&s_b1));
    }

    #[tokio::test]
    async fn discovery_secret_identity_replacement_clears_both_directions_and_fails_closed_if_interrupted()
     {
        use std::net::Ipv4Addr;

        use shaman_pairing::{
            DiscoveryApplyOutcome, REMOTES_FILE, StoredRemote, discovery::DiscoverySecret,
        };

        let dir = tempfile::tempdir().unwrap();
        let serving = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        );
        serving
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();
        let old_pin = serving.identity().await.unwrap().fingerprint();

        // Populate both directions: an enrolled Peer and a committed Remote with secret.
        let peer_pin = test_pin(b"peer-before-replace");
        let remote_pin = test_pin(b"remote-before-replace");
        let grant = PeerGrant::new(vec![PeerCapability::SessionsRead], PostureCeiling::Ask);
        let commit = enroll_test_peer(&serving, peer_pin, "peer-x", grant.clone()).await;
        let old_serving_secret = commit.discovery_secret.clone().unwrap();

        let stored_remote = StoredRemote {
            remote: crate::protocol::Remote {
                edit_revision: Default::default(),
                name: "remote-y".to_owned(),
                fingerprint: remote_pin.to_hex(),
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
                status: crate::protocol::RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: remote_pin,
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: Default::default(),
        };
        write_private_json(&dir.path().join(REMOTES_FILE), &vec![stored_remote.clone()]).unwrap();
        serving.shutdown().await;

        let serving = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        );
        let old_epoch = serving.redeemer().identity_epoch();
        let remote_secret = DiscoverySecret::from_bytes([0xDD; 32]);
        assert_eq!(
            serving.redeemer().apply_staged_update_discovery(
                &stored_remote,
                old_epoch,
                serving.redeemer().next_discovery_update_seq(),
                &shaman_pairing::PairingUpdate {
                    direct: shaman_pairing::DirectListenerOffer::Closed,
                    relays: vec![],
                    offer: None,
                    grant: grant.clone().into(),
                    discovery_secret: Some(remote_secret.clone()),
                    transport_support: shaman_pairing::TransportSupport::empty(),
                    network_sharing: None,
                },
            ),
            DiscoveryApplyOutcome::Applied
        );
        assert_eq!(
            serving.redeemer().discovery_secret_for("remote-y"),
            Some(remote_secret.clone())
        );

        // Begin identity replacement: end_every_pairing stops publication, durably invalidates
        // serving-discovery-secret.json, and clears remote-discovery-secrets.json.
        let mut pause = serving.pause_for_identity().await;
        let ended = pause.end_every_pairing().await.unwrap();
        assert_eq!(ended.peers, 1);
        assert_eq!(ended.remotes, 1);
        assert!(serving.discovery_publication().is_suppressed());
        assert!(
            serving
                .redeemer()
                .discovery_secret_for("remote-y")
                .is_none()
        );

        // Late remote discovery update under old_epoch is rejected!
        assert_eq!(
            serving.redeemer().apply_staged_update_discovery(
                &stored_remote,
                old_epoch,
                serving.redeemer().next_discovery_update_seq(),
                &shaman_pairing::PairingUpdate {
                    direct: shaman_pairing::DirectListenerOffer::Closed,
                    relays: vec![],
                    offer: None,
                    grant: grant.into(),
                    discovery_secret: Some(remote_secret),
                    transport_support: shaman_pairing::TransportSupport::empty(),
                    network_sharing: None,
                },
            ),
            DiscoveryApplyOutcome::RejectedStaleIdentity
        );

        // Simulate failed marker replacement: resuming under the SAME old identity stays
        // fail-closed (Suppressed)!
        pause.resume(None).await.unwrap();
        assert!(
            serving.discovery_publication().is_suppressed(),
            "resuming under the old identity after invalidation must stay fail-closed"
        );

        // Now complete replacement with a genuinely NEW identity marker and restart:
        // gets a brand-new 32-byte serving discovery secret distinct from the old one!
        let new_dir_identity = tempfile::tempdir().unwrap();
        let new_identity = IdentityKey::new(new_dir_identity.path());
        let new_pin = new_identity.material().await.unwrap().fingerprint();
        assert_ne!(new_pin, old_pin);
        let restarted_new =
            ServingController::for_tests(dir.path(), new_identity, "http://127.0.0.1:9");
        let new_secret = restarted_new
            .discovery_publication()
            .secret()
            .expect("new identity starts cleanly with fresh serving discovery secret")
            .clone();
        assert_ne!(new_secret, old_serving_secret);
    }

    #[tokio::test]
    async fn invite_review_rechecks_selected_sources_without_dialling_or_replacing_on_failure() {
        use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
        struct Network(AtomicU8);
        impl InterfaceScanner for Network {
            fn scan(
                &self,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = std::io::Result<Vec<InterfaceAddress>>> + Send,
                >,
            > {
                let state = self.0.load(Ordering::SeqCst);
                Box::pin(async move {
                    match state {
                        0 => Ok(vec![]),
                        255 => Err(std::io::Error::other("scan failed")),
                        ip => Ok(vec![InterfaceAddress {
                            name: "lan".into(),
                            ip: std::net::Ipv4Addr::new(10, 1, 1, ip).into(),
                            is_up: true,
                            scope_id: None,
                        }]),
                    }
                })
            }
        }
        struct Login(AtomicBool);
        impl RelayWays for Login {
            fn served_through(&self, relay: &str) -> Option<String> {
                self.0.load(Ordering::SeqCst).then(|| relay.to_owned())
            }
            fn chosen(&self, _: &str) -> bool {
                true
            }
            fn join(
                &self,
                _: String,
                _: shaman_identity::Fingerprint,
                _: shaman_pairing::Wanted,
            ) -> shaman_pairing::RelayJoin {
                panic!("review and issuance must not probe a relay")
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let network = Arc::new(Network(AtomicU8::new(1)));
        let login = Arc::new(Login(AtomicBool::new(true)));
        let serving = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        )
        .with_direct_address_scanner(network.clone());
        serving.reach_relays_through(login.clone());
        serving
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: std::net::Ipv4Addr::UNSPECIFIED.into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let ListenerState::Open { address } = *serving.listener().borrow() else {
            panic!("listener")
        };
        let mut direct = IssueInviteRequest::offering(serving.offered_direct_ways().unwrap());
        direct.reviewed_network = Some(crate::protocol::ReviewedNetwork {
            listener: address,
            udp: serving
                .advertised_udp_listener()
                .map(|u| crate::protocol::InviteUdp {
                    address: u.address,
                    dual_stack: u.dual_stack,
                }),
            automatic: true,
        });
        let relay = IssueInviteRequest::offering(vec![Way::Relay("https://relay.example".into())]);
        assert!(serving.check_invite_sources(&relay).is_ok());
        login.0.store(false, Ordering::SeqCst);
        direct.reviewed_invite = Some(0);
        let live = serving
            .issue_invite(direct.clone())
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert!(serving.issue_invite(direct.clone()).await.is_err());
        assert_eq!(serving.invite_standing().borrow().serial, live.serial);
        assert!(!format!("{live:?}").contains(&live.invite.0));
        assert!(
            !serde_json::to_string(&*serving.invite_standing().borrow())
                .unwrap()
                .contains(&live.invite.0)
        );
        direct.reviewed_invite = Some(live.serial);
        assert!(serving.issue_invite(relay.clone()).await.is_err());
        network.0.store(255, Ordering::SeqCst);
        assert!(matches!(
            serving.refresh_direct_addresses().await,
            DirectAddressSnapshot::Open {
                last_error: Some(_),
                ..
            }
        ));
        assert_eq!(serving.offered_direct_ways().unwrap(), direct.ways);
        network.0.store(0, Ordering::SeqCst);
        assert!(serving.issue_invite(direct.clone()).await.is_err());
        assert!(serving.offered_direct_ways().unwrap().is_empty());
        network.0.store(2, Ordering::SeqCst);
        assert!(serving.issue_invite(direct).await.is_err());
        assert_eq!(
            serving.offered_direct_ways().unwrap(),
            [Way::Direct(SocketAddr::from((
                [10, 1, 1, 2],
                address.port()
            )))]
        );
        assert_eq!(serving.invite_standing().borrow().serial, live.serial);
        login.0.store(true, Ordering::SeqCst);
        network.0.store(3, Ordering::SeqCst);
        serving.refresh_direct_addresses().await;
        assert!(serving.issue_invite(relay).await.is_ok());
    }

    #[tokio::test]
    async fn issue_invite_granting_encodes_hostnames_manual_ips_automatic_provenance_and_refuses_overflow()
     {
        use std::net::{IpAddr, Ipv4Addr};

        use crate::serving::direct_addresses::{InterfaceAddress, InterfaceScanner};
        use shaman_pairing::{
            HostnameProvenance, IpProvenance, StagedDirectWay, StagedWay,
            invite_v2::parse_staged_user_invite_v2,
        };

        struct FixedScanner(Vec<InterfaceAddress>);
        impl InterfaceScanner for FixedScanner {
            fn scan(
                &self,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = std::io::Result<Vec<InterfaceAddress>>> + Send,
                >,
            > {
                let list = self.0.clone();
                Box::pin(async move { Ok(list) })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let active_ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10));
        let vanished_ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 11));
        let scanner = Arc::new(FixedScanner(vec![InterfaceAddress {
            name: "en0".to_owned(),
            ip: active_ip,
            is_up: true,
            scope_id: None,
        }]));
        let serving = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        )
        .with_direct_address_scanner(scanner);
        serving
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: Ipv4Addr::UNSPECIFIED.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();
        let port = match *serving.listener().borrow() {
            ListenerState::Open { address } => address.port(),
            ref other => panic!("expected open listener, got {other:?}"),
        };

        let udp_port = serving.advertised_udp_listener().unwrap().address.port();
        // 1. Structured extras: configured hostname (type 6), invite-only hostname
        //    (type 9), explicit manual IP (type 7), and automatic IP (type 1).
        let (issued, _) = serving
            .issue_invite_granting(IssueInviteRequest {
                reviewed_invite: None,
                reviewed_network: None,
                ways: vec![Way::Direct(SocketAddr::new(active_ip, port))],
                configured_hostnames: vec![
                    "home.example".to_owned(),
                    "dual.example:444 (udp 445)".into(),
                ],
                invite_only_hostnames: vec!["edge.example:8443 (udp 8444)".to_owned()],
                manual_addresses: vec![
                    "198.51.100.77:9443".to_owned(),
                    "198.51.100.78:443 (udp 443)".into(),
                    "[2001:db8::1]:443 (udp 444)".into(),
                ],
                grant: Default::default(),
                network_sharing_reviewed: false,
                network_sharing: None,
                network_sharing_explicit: false,
                network_read_explicit: false,
            })
            .await
            .unwrap_or_else(|e| panic!("structured invite issuance succeeds: {}", e.message));
        let decoded_direct = parse_staged_user_invite_v2(&issued.invite.0)
            .unwrap()
            .ways
            .into_iter()
            .filter_map(|way| match way {
                StagedWay::Direct(d) => Some(d),
                _ => None,
            })
            .collect::<Vec<_>>();
        // The invite carries origins and effective ports. Only local review
        // knows which hostname followed the listener.
        assert_eq!(issued.direct.len(), decoded_direct.len());
        for (local, encoded) in issued.direct.iter().zip(decoded_direct) {
            assert_eq!(local.key(), encoded.key());
            assert_eq!(local.is_manual(), encoded.is_manual());
        }
        assert!(issued.direct.iter().any(|d|matches!(d,StagedDirectWay::Hostname(h) if h.host.display()=="home.example" && h.follows_listener)));
        for (label, manual) in [
            ("dual.example:444 (udp 445)", false),
            ("198.51.100.78:443 (udp 443)", true),
            ("[2001:db8::1]:443 (udp 444)", true),
        ] {
            assert!(
                issued
                    .direct
                    .iter()
                    .any(|d| d.to_string() == label && d.is_manual() == manual),
                "{label}"
            );
        }
        let mut reviewed =
            IssueInviteRequest::offering(vec![Way::Direct(SocketAddr::new(vanished_ip, port))]);
        reviewed.reviewed_network = Some(crate::protocol::ReviewedNetwork {
            listener: SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port),
            udp: serving
                .advertised_udp_listener()
                .map(|u| crate::protocol::InviteUdp {
                    address: u.address,
                    dual_stack: u.dual_stack,
                }),
            automatic: true,
        });
        assert!(
            serving
                .issue_invite_granting(reviewed.clone())
                .await
                .is_err()
        );
        reviewed.ways = vec![Way::Direct(SocketAddr::new(active_ip, port))];
        reviewed.configured_hostnames.push("removed.example".into());
        assert!(
            serving
                .issue_invite_granting(reviewed.clone())
                .await
                .is_err()
        );
        reviewed.configured_hostnames.clear();
        assert!(serving.check_invite_sources(&reviewed).is_ok());
        let mut stale_udp = reviewed.clone();
        stale_udp.reviewed_network.as_mut().unwrap().udp = Some(crate::protocol::InviteUdp {
            address: "0.0.0.0:0".parse().unwrap(),
            dual_stack: false,
        });
        assert!(serving.issue_invite_granting(stale_udp).await.is_err());
        let mut stale_host = reviewed.clone();
        stale_host.ways.push(Way::Wsl { port: 50100 });
        assert!(serving.issue_invite_granting(stale_host).await.is_err());
        reviewed
            .reviewed_network
            .as_mut()
            .unwrap()
            .listener
            .set_port(0);
        assert!(serving.issue_invite_granting(reviewed).await.is_err());
        assert_eq!(serving.invite_standing().borrow().serial, issued.serial);
        let decoded = parse_staged_user_invite_v2(&issued.invite.0).expect("decode v2 invite");
        assert!(
            decoded.ways.iter().any(|way| matches!(
                way,
                StagedWay::Direct(StagedDirectWay::Ip(ep))
                    if ep.ip == active_ip
                        && ep.ports.tcp.get() == port
                        && ep.provenance == IpProvenance::Automatic
                        && ep.ports.udp.map(std::num::NonZeroU16::get) == Some(udp_port)
            )),
            "expected automatic IP with the bound UDP port in {:?}",
            decoded.ways
        );
        assert!(
            decoded.ways.iter().any(|way| matches!(
                way,
                StagedWay::Direct(StagedDirectWay::Ip(ep))
                    if ep.ip == IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77))
                        && ep.ports.tcp.get() == 9443
                        && ep.provenance == IpProvenance::Manual
                        && ep.ports.udp.is_none()
            )),
            "expected manual IP in {:?}",
            decoded.ways
        );
        assert!(
            decoded.ways.iter().any(|way| matches!(
                way,
                StagedWay::Direct(StagedDirectWay::Hostname(ep))
                    if ep.host.display() == "home.example"
                        && ep.ports.tcp.get() == port
                        && ep.ports.udp.map(std::num::NonZeroU16::get) == Some(udp_port)
                        && ep.provenance == HostnameProvenance::Persistent
            )),
            "expected persistent hostname with the bound UDP port in {:?}",
            decoded.ways
        );
        assert!(
            decoded.ways.iter().any(|way| matches!(
                way,
                StagedWay::Direct(StagedDirectWay::Hostname(ep))
                    if ep.host.display() == "edge.example"
                        && ep.ports.tcp.get() == 8443
                        && ep.ports.udp.map(std::num::NonZeroU16::get) == Some(8444)
                        && ep.provenance == HostnameProvenance::InviteOnly
                        && !ep.follows_listener
            )),
            "expected invite-only hostname in {:?}",
            decoded.ways
        );

        // 2. A non-loopback picker address that vanished between prepare_serving
        //    and issue_invite MUST stay Automatic (never reclassified as Manual).
        let (vanished_issued, _) = serving
            .issue_invite_granting(IssueInviteRequest {
                reviewed_invite: None,
                reviewed_network: None,
                ways: vec![Way::Direct(SocketAddr::new(vanished_ip, port))],
                configured_hostnames: Vec::new(),
                invite_only_hostnames: Vec::new(),
                manual_addresses: Vec::new(),
                grant: Default::default(),
                network_sharing_reviewed: false,
                network_sharing: None,
                network_sharing_explicit: false,
                network_read_explicit: false,
            })
            .await
            .unwrap_or_else(|e| panic!("vanished picker address still encodes: {}", e.message));
        let vanished_decoded = parse_staged_user_invite_v2(&vanished_issued.invite.0).unwrap();
        assert!(
            vanished_decoded.ways.iter().any(|way| matches!(
                way,
                StagedWay::Direct(StagedDirectWay::Ip(ep))
                    if ep.ip == vanished_ip
                        && ep.ports.tcp.get() == port
                        && ep.provenance == IpProvenance::Automatic
            )),
            "vanished automatic picker address must keep Automatic provenance, got {:?}",
            vanished_decoded.ways
        );

        // 3. Overflow: > 64 direct IPs is refused explicitly with remedy.
        let ips_65: Vec<Way> = (1..=65u8)
            .map(|octet| {
                Way::Direct(SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::new(192, 0, 2, octet)),
                    port,
                ))
            })
            .collect();
        let overflow_err = match serving
            .issue_invite_granting(IssueInviteRequest {
                reviewed_invite: None,
                reviewed_network: None,
                ways: ips_65,
                configured_hostnames: vec!["home.example".to_owned()],
                invite_only_hostnames: Vec::new(),
                manual_addresses: Vec::new(),
                grant: Default::default(),
                network_sharing_reviewed: false,
                network_sharing: None,
                network_sharing_explicit: false,
                network_read_explicit: false,
            })
            .await
        {
            Ok(_) => panic!("65 direct IPs must be refused"),
            Err(err) => err,
        };
        assert_eq!(overflow_err.code, SessionErrorCode::InvalidInviteWays);
        assert!(
            overflow_err.message.contains("64"),
            "expected 64-address limit in error: {}",
            overflow_err.message
        );

        serving.shutdown().await;
    }

    #[tokio::test]
    async fn network_read_preserves_upgraded_grants_stays_off_for_unreviewed_invites_and_never_resumes_paused_peers()
     {
        use std::net::{IpAddr, Ipv4Addr};

        // 1. Upgrading existing peers.json (including pre-1290 Full and pre-grants)
        //    never adds `network:read`.
        let tmp = tempfile::tempdir().expect("tempdir");
        let peers_file = tmp.path().join("peers.json");
        let old_full_pin = "11".repeat(32);
        let pre_grants_pin = "22".repeat(32);
        let existing_json = serde_json::json!([
            {
                "id": old_full_pin,
                "pin": old_full_pin,
                "name": "studio-full",
                "capabilities": [
                    "sessions:read",
                    "sessions:operate",
                    "filesystem:read",
                    "usage:read",
                    "forge:read",
                    "forge:write",
                    "agents:remote"
                ],
                "posture_ceiling": "unrestricted"
            },
            {
                "id": pre_grants_pin,
                "pin": pre_grants_pin,
                "name": "legacy-peer"
            }
        ]);
        std::fs::write(&peers_file, serde_json::to_vec(&existing_json).unwrap()).unwrap();
        let loaded = read_peers(&peers_file).expect("read upgraded peers.json");
        assert_eq!(loaded.len(), 2);
        assert!(
            !loaded[0].grant().allows(PeerCapability::NetworkRead),
            "existing Full grant must stay unchanged on upgrade"
        );
        assert!(
            !loaded[1].grant().allows(PeerCapability::NetworkRead),
            "pre-grants peer must not gain network:read on upgrade"
        );

        // 2. Unreviewed default invite excludes `network:read`.
        let serving_dir = tempfile::tempdir().expect("serving dir");
        let serving = ServingController::for_tests(
            serving_dir.path(),
            IdentityKey::new(serving_dir.path()),
            "http://127.0.0.1:9",
        );
        serving
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: Ipv4Addr::UNSPECIFIED.into(),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();
        let port = match *serving.listener().borrow() {
            ListenerState::Open { address } => address.port(),
            ref other => panic!("expected open listener, got {other:?}"),
        };
        let (_invite, default_grant) = serving
            .issue_invite_granting(IssueInviteRequest {
                reviewed_invite: None,
                reviewed_network: None,
                ways: vec![Way::Direct(SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                    port,
                ))],
                configured_hostnames: Vec::new(),
                invite_only_hostnames: Vec::new(),
                manual_addresses: Vec::new(),
                grant: Default::default(),
                network_sharing_reviewed: false,
                network_sharing: None,
                network_sharing_explicit: false,
                network_read_explicit: false,
            })
            .await
            .unwrap_or_else(|e| panic!("default invite issues: {}", e.message));
        assert_eq!(default_grant, PeerGrantPreset::Operate.unreviewed_grant());
        assert!(!default_grant.reads_network());

        // 3. Paused peer cannot read network observations and editing network:read
        //    alone is refused and never resumes it.
        let peer_pin = Fingerprint::from_bytes([0x44; 32]);
        let paused_grant = PeerGrant::new([], PostureCeiling::Routine);
        let _ = enroll_test_peer(&serving, peer_pin, "paused-peer", paused_grant.clone()).await;
        let peer_id = peer_pin.to_hex();

        let err = serving
            .update_peer(
                &peer_id,
                &UpdatePeerRequest {
                    grant: StatedGrant::default(),
                    add_capabilities: vec![PeerCapability::NetworkRead],
                    expected_revision: None,
                    remove_capabilities: Vec::new(),
                },
            )
            .expect_err("adding network:read alone to a paused peer must be refused");
        assert_eq!(err.code, SessionErrorCode::InvalidCommand);

        let err_whole = serving
            .update_peer(
                &peer_id,
                &UpdatePeerRequest::holding([PeerCapability::NetworkRead]),
            )
            .expect_err("replacing paused grant with network:read alone must be refused");
        assert_eq!(err_whole.code, SessionErrorCode::InvalidCommand);

        let listed = serving
            .list_peers()
            .into_iter()
            .find(|p| p.id == peer_id)
            .expect("paused peer still listed");
        assert!(listed.grant.grant().unwrap().is_paused());
        assert!(!listed.grant.grant().unwrap().reads_network());

        // 4. Explicitly granting network:read on an active peer stores and reports it.
        let resumed = serving
            .update_peer(
                &peer_id,
                &UpdatePeerRequest {
                    grant: PeerGrantPreset::Operate.grant().into(),
                    add_capabilities: Vec::new(),
                    expected_revision: None,
                    remove_capabilities: Vec::new(),
                },
            )
            .unwrap_or_else(|e| {
                panic!(
                    "explicitly applying Operate with network:read succeeds: {}",
                    e.message
                )
            });
        assert!(resumed.grant.grant().unwrap().reads_network());

        serving.shutdown().await;
    }
}
