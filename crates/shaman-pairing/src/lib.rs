//! Pairing, as both of its sides speak it, and the redeeming side whole.
//!
//! What both sides share is here: the Invite and the enrollment ceremony's
//! wire, [`PairingFailure`], the identity a Server proves itself by, the
//! liveness of a Pairing's connection on either side of it, and how this
//! Server reaches a Relay way ([`RelayWays`]). The redeeming side is the
//! [`Redeemer`]: it redeems Invites, keeps the Remotes they form in
//! `remotes.json`, dials their ways — directly first on every new dial,
//! through their Relays after a short head start — over the pinned-key
//! client, and keeps up with what each tells of the Relays it Serves
//! through. The redeeming half of the Relays — their entries, the logins
//! that form Logins there, forgetting one, and dialling, proving and joining
//! at them — is [`relay`]. The Serving side, the offer to pair back and the
//! short code stay in `shaman-server`'s `serving`, and the Serving layer of the
//! Relays in its `relays`, built over these.
//!
//! Nothing here names a web framework, a Server's storage or its Settings:
//! what crosses its seams is in the `http` crate's types, and what a Server
//! adds — the offer to pair back, its identity key's stores — attaches by
//! the interfaces it takes ([`RedeemerHooks`], [`Identity`]).

use std::{
    collections::HashSet,
    fs,
    future::Future,
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex, OnceLock},
    task::{Context as TaskContext, Poll, ready},
};

use anyhow::{Context, Result};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::{future::BoxFuture, task::AtomicWaker};
use http::{HeaderMap, Request, header};
use http_body_util::{BodyExt, Limited};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use shaman_identity::{CanonicalIdentity, Fingerprint, IdentitySigner};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::watch,
};
use uuid::Uuid;

use shaman_private_files::{protect_current_user_file, replace_private_file};
use shaman_protocol as protocol;
use shaman_text::shown_text;

use crate::protocol::{
    InviteText, OfferHeldUp, PeerGrant, SessionErrorCode, StatedGrant, UnreachableReason, Way,
};

mod client;
pub mod compression;
pub mod direct_address;
pub use shaman_invite::direct_hostname;
pub mod direct_quic;
pub mod direct_resolver;
pub mod discovery;
pub mod discovery_store;
pub use shaman_invite::invite_v2;
pub mod lan_discovery;
pub mod network_report;
mod peer_name;
pub mod pq;
pub mod probes;
pub mod reconnect;
mod redeemer;
pub mod relay;
mod speaking;
pub mod traversal;
pub mod updates;
pub mod wsl;

pub use client::DirectProxies;
#[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
pub use client::SOCKET_USER_TIMEOUT;
#[cfg(any(test, feature = "test-support"))]
pub use client::test_enrollment_stand_in::EnrollmentStandIn;
pub use client::{
    AttemptFailure, AttemptFailures, Carrier, ChangedOfferRetryRequest, ConnectionHealthResult,
    ConnectionUpgradedHook, DeliveryDecision, DeliveryPolicy, DirectRetrySuccessHook, Following,
    PairingHttpClient, PinnedTls, PrimaryUnreached, RequestBody, SOCKET_KEEPALIVE,
    SOCKET_KEEPALIVE_PROBES, StrongClient, WayAttempt, WayDialer, bind_udp_socket_on_interface,
    dial_enrollment_staged, enrollment_outcome_unknown, verify_connection_health,
};
pub use direct_address::{
    DirectAddressPolicy, DirectAddressRejection, MAX_DIRECT_ADDRESSES, is_local_network_direct_ip,
};
pub use direct_hostname::{
    DirectEndpointKey, DirectHostname, DirectHostnameEndpoint, DirectIpEndpoint, DirectPorts,
    EndpointParseError, HostnameKey, HostnamePortMode, HostnameProvenance, HostnameSpec,
    IpEndpointKey, IpProvenance, MAX_DIRECT_HOSTNAMES, MAX_RELAYS, MAX_WSL_WAYS, ManualEndpoint,
    ManualIpEndpoint, StagedDirectWay, StagedInvitePreview, StagedOffer, StagedOfferError,
    StagedOfferInput, StagedWay, StagedWayDisplay, deduplicate_for_dialling,
};
pub use direct_quic::{
    BoxAnswerBody, CarrierKind, CustomBackupObservation, CustomCarrier, CustomCarrierPaths,
    CustomPathPerformance, CustomUnanswered, DEFAULT_LATE_UPGRADE_TIMEOUT,
    DEFAULT_QUIC_TCP_HEAD_START, DEFAULT_QUIC_UPGRADE_BACKOFF, DEFAULT_UDP_SUPPRESSION_THRESHOLD,
    DEFAULT_UDP_SUPPRESSION_WINDOW, DirectQuicConfig, DirectQuicDialRequest, DirectQuicDialSuccess,
    DirectQuicDialer, MAX_UDP_SUPPRESSION_ENTRIES, ObservedBackupPath, PacketDemand, QuicDialError,
    QuicDialFailureKind, RelayStandby, UdpSuppressionDecision, UdpSuppressionKey,
    UdpSuppressionTable,
};
pub use direct_resolver::{
    DEFAULT_ADDRESS_ATTEMPT_STAGGER, DEFAULT_DIRECT_ATTEMPT_TIMEOUT, DEFAULT_DNS_LOOKUP_TIMEOUT,
    DirectDialLimits, HostResolver, MAX_CONCURRENT_DIRECT_ATTEMPTS, MAX_CONCURRENT_OS_DNS_LOOKUPS,
    MAX_RESOLVED_ADDRESSES_PER_NAME, OsHostResolver, PendingLateUpgrade, ResolveOutcome,
    StagedDialFailed, StagedDialInput, StagedDialResult, StagedDialWinner, dial_staged_input,
    dial_staged_input_with_permits, dial_staged_input_with_upgrade, dial_staged_ways,
    filter_dedup_interleave_resolved, resolve_hostname_for_dial,
};
pub use discovery_store::{
    DiscoveryApplyOutcome, DiscoveryFileWriter, MatchedRemoteDiscovery,
    REMOTE_DISCOVERY_SECRETS_FILE, clear_remote_discovery_secrets_file,
    default_discovery_file_writer,
};
pub use lan_discovery::{
    CrossInterfaceCorrelationPolicy, DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL,
    DEFAULT_DISCOVERY_CANDIDATE_MIN_TTL, DISCOVERY_QUIC_TXT_KEY, DiscoveryCandidateKey,
    DiscoveryInterface, DiscoveryInterfaceMetadata, GatewayLinkLayerEvidence,
    IdentifiedNetworkEvidence, InterfaceCorrelationEvidence, IpPrefix, LanCandidateRejection,
    LanDiscoveryCache, LanDiscoveryCandidate, LanDiscoveryIngestOutcome,
    MAX_CACHED_LAN_CANDIDATES_PER_REMOTE, MAX_CACHED_LAN_CANDIDATES_TOTAL, ObservedLanService,
    format_discovery_txt_records, parse_discovery_txt_quic_port,
};
pub use peer_name::{MAX_PEER_NAME_CHARS, PeerNameRefusal, shown_peer_name};
pub use reconnect::{
    JitteredBackoff, ReconnectFailure, ReconnectMetricsSnapshot, ReconnectTrigger,
    RelayRecoveryBackoff, RemoteReconnectCoordinator,
};
pub use redeemer::{
    AWAITED_AT_ONCE, Carried, ConnectionCheckOrReplaceOutcome, ConnectionRecoveryOutcome,
    ConnectionsChecked, ExistingTopologyDetailFetch, ExistingTopologyFetch,
    ExistingTopologyStreamOpen, Followed, LanProbeMode, LanRecoveryDispatch,
    LanSuspendedProbeOutcome, NetworkTopologyEventStream, NetworkTopologyStreamItem,
    PairingUpdateApplyOutcome, PairingUpdateFence, PhonePacketDemand, REMOTES_FILE, Redeemer,
    RedeemerHooks, RedeemerTimings, Redemption, RemoteProbe, StoredMadeOffer, StoredRemote,
    WayStanding,
};
pub use speaking::{Behind, PairingProtocol, stated_version};
pub use updates::{
    DirectHostnameOffer, DirectIpOffer, DirectListenerOffer, EncodedPairingUpdateLine,
    MAX_PAIRING_UPDATE_LINE_BYTES, NetworkSharingSyncRequest, NetworkSharingSyncResponse,
    PAIRING_NETWORK_SHARING_PATH, PAIRING_UPDATES_PATH, PairingNetworkSharing, PairingUpdate,
    PairingUpdateEncodeError, PairingUpdateStream, PairingUpdateStreamError,
    PairingUpdateValidationError, StoredDirectWays, StoredListenerState, TransportFeature,
    TransportSupport, encode_pairing_update_line, encode_pairing_update_line_with_limit,
    parse_pairing_update_line, parse_pairing_update_line_with_limit, validate_pairing_update,
};
pub use wsl::{
    UnsupportedWslTransport, VmId, WslAccept, WslDial, WslListener, WslTransport, is_wsl_from,
    platform_wsl_transport, running_in_wsl,
};

/// Any error a body or a connector gives, as `http` and `hyper` box one.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// What this Server proves itself by, wherever its identity key is kept: a
/// Server's key in its data directory or the platform credential store, a
/// phone's in its Secure Enclave.
pub trait Identity: Send + Sync {
    /// What proves the key, got from wherever it is kept; a failure is
    /// worded for whoever asked.
    fn material(&self) -> BoxFuture<'_, std::result::Result<IdentityMaterial, PairingFailure>>;

    /// The key's fingerprint, where it is known without getting the key.
    fn fingerprint(&self) -> Result<Option<String>>;
}

/// What a Server proves its post-quantum identity by: what signs with the
/// local identity key(s) and exposes the canonical tagged identity and full
/// 32-byte BLAKE3-256 fingerprint pin. RFC 9925 unsigned leaves are built on
/// demand without any self-signature (ADR-0115).
#[derive(Clone)]
pub struct IdentityMaterial {
    pub signer: IdentitySigner,
}

impl IdentityMaterial {
    /// Wraps `signer` as the identity material for pairing mTLS and Relay proofs.
    pub fn new(signer: IdentitySigner) -> Self {
        Self { signer }
    }

    /// The canonical tagged identity (`0x01 || strategy || DER SPKI`).
    pub fn identity(&self) -> &CanonicalIdentity {
        self.signer.identity()
    }

    /// The full 32-byte BLAKE3-256 identity pin.
    pub fn fingerprint(&self) -> Fingerprint {
        self.signer.fingerprint()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl IdentityMaterial {
    /// The material of a fresh software ML-DSA-87 key made for tests.
    pub fn fresh() -> Self {
        Self::new(shaman_identity::testing::fresh_signer(
            shaman_identity::IdentityKind::SoftwareMlDsa87,
        ))
    }

    /// The material of a fresh test key of the requested post-quantum kind.
    pub fn fresh_kind(kind: shaman_identity::IdentityKind) -> Self {
        Self::new(shaman_identity::testing::fresh_signer(kind))
    }
}

/// What proves the one key it holds, handed in rather than kept: how a thin
/// Client, whose key its app keeps, and a test give a redeemer its identity.
pub struct GivenIdentity(pub IdentityMaterial);

impl Identity for GivenIdentity {
    fn material(&self) -> BoxFuture<'_, std::result::Result<IdentityMaterial, PairingFailure>> {
        let material = self.0.clone();
        Box::pin(async move { Ok(material) })
    }

    fn fingerprint(&self) -> Result<Option<String>> {
        Ok(Some(self.0.fingerprint().to_hex()))
    }
}

/// What each side of a Pairing states the protocol version it speaks under:
/// a Peer on every request, a Serving Server on every answer (ADR-0078).
pub const PAIRING_PROTOCOL_HEADER: &str = "x-shaman-protocol-version";

/// What a Peer states the oldest protocol version it speaks with under, on
/// every request, so a Serving Server older than that refuses it before doing
/// anything it asks.
pub const PAIRING_FLOOR_HEADER: &str = "x-shaman-protocol-floor";

/// The longest key an Invite, or a Relay's list, is believed to name.
pub const MAX_INVITE_KEY: usize = 4096;

pub const PEER_API_PREFIX: &str = "/v1/pairing/proxy";

/// Where a Peer says it is withdrawing, so removing a Remote can end the
/// Pairing on the Serving side as well as this one.
pub const PAIRING_WITHDRAWAL_PATH: &str = "/v1/pairing/withdrawal";

/// The most this Server reads of an answer the Pairing's own exchanges give —
/// a health check, an enrollment, a refusal, a conflict the proxy looks into
/// — each a few small fields, so another Server saying more than this, faulty
/// or worse, is read no further rather than held in memory whole.
pub const PAIRING_ANSWER_BUDGET: usize = 64 * 1024;

/// What a Pairing's connection speaks inside the pinned-key TLS, agreed as
/// its handshake is: HTTP/2, so everything asked by one way travels together
/// over one connection — a direct way's, dialled once however much is open
/// to the Remote, or a Relay way's, costing its Relay one join. The Serving
/// listener still answers a connection that agrees nothing as HTTP/1.1.
pub const MULTIPLEXED: &[u8] = b"h2";

/// How many requests and streams a Pairing's connection carries at once
/// beside the one its Serving Server tells which Relays it Serves through
/// over; more wait their turn, each held meanwhile by whatever asked it of
/// this Server.
pub const STREAMS_AT_ONCE: u32 = 100;

/// How many such a connection carries at once in all: those, and the one the
/// Relays are told over, which so never waits behind what is asked.
pub const STREAMS_IN_ALL: u32 = STREAMS_AT_ONCE + 1;

/// How much of each request's or stream's body a Server lets the other send
/// it ahead of what reads it.
pub const STREAM_WINDOW: u32 = 256 * 1024;

/// How much of all of them together: room for every stream at once, so those
/// whose readers have stalled never hold back one that is read. The windows
/// bound only what the other Server may send ahead of this one's readers —
/// at most this much, a little over 25 MiB, on one connection. Beside it
/// are what a Server holds to send, up to [`STREAM_WINDOW`] for each
/// stream; each request's and answer's headers, up to the 16 KiB HTTP/2
/// here takes of a header list; the requests waiting their turn past
/// [`STREAMS_IN_ALL`], each with its body, which [`AWAITED_AT_ONCE`] and
/// [`redeemer::AWAITED_BODY_BYTES`] bound; and what the TLS and, on a joined stream,
/// the Relay's WebSocket buffer.
pub const CONNECTION_WINDOW: u32 = STREAMS_IN_ALL * STREAM_WINDOW;

/// How each Server on a Pairing's connection — dialled to a direct way, or
/// joined at a Relay — makes sure, inside the pinned-key TLS, that the other
/// still answers, and so that whatever lies between them still carries what
/// either says: once it has taken nothing in for `interval`, idle or not, it
/// asks with an HTTP/2 PING, and gives the connection up where that PING's
/// answer has not come within `timeout`. Once the PING is out, nothing else
/// taken in counts toward that: only its answer does.
///
/// A reader that pauses holds back its own stream alone, and the connection
/// goes on being read, so a Server or a Relay falling silent is what leaves
/// a PING unanswered in the main. But a healthy connection is given up too
/// where its PING, or the answer, waits behind more than `timeout`'s worth
/// of what is already on its way — up to [`CONNECTION_WINDOW`] in each
/// direction, as the windows allow — so `timeout` must let that much cross
/// the slowest link a connection is to survive. Giving up closes the
/// connection gracefully, and [`Liveness`] bounds how long that may take.
#[derive(Clone, Copy, Debug)]
pub struct Keepalive {
    pub interval: tokio::time::Duration,
    pub timeout: tokio::time::Duration,
}

/// What a redeeming Server calls the Serving Server it asks, wherever a name
/// is wanted: the name its identity certificate is minted for. A Serving
/// Server is known by its pinned key alone, so this tells no one apart, and
/// it is never sent in the clear.
pub const SERVING_IDENTITY_NAME: &str = "shaman-server";

/// A byte stream a Pairing connection runs over, whatever carries it: the
/// pinned-key TLS runs over it on both sides, and the Pairing's HTTP inside
/// that.
pub trait ByteStream: AsyncRead + AsyncWrite + Send + Unpin + std::any::Any + 'static {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin + std::any::Any + 'static> ByteStream for T {}

/// Wrapper carrying the actual connected remote `SocketAddr` and local `IpAddr`
/// observed on an unproxied live TCP socket, so passive Tailscale correlation
/// reads the live socket addresses rather than a saved way or hostname
/// (`#1288`, `#1289`).
pub struct ObservedSocketStream<S> {
    inner: S,
    remote_addr: std::net::SocketAddr,
    local_ip: Option<std::net::IpAddr>,
}

impl<S> ObservedSocketStream<S> {
    pub fn new(
        inner: S,
        remote_addr: std::net::SocketAddr,
        local_ip: Option<std::net::IpAddr>,
    ) -> Self {
        let local_ip = local_ip.filter(|ip| !ip.is_unspecified());
        Self {
            inner,
            remote_addr,
            local_ip,
        }
    }

    pub fn remote_addr(&self) -> std::net::SocketAddr {
        self.remote_addr
    }

    pub fn local_ip(&self) -> Option<std::net::IpAddr> {
        self.local_ip
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for ObservedSocketStream<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for ObservedSocketStream<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// This Server's Relays, as they are given to Serving once the Server has
/// them.
pub type GivenRelays = Arc<OnceLock<Arc<dyn RelayWays>>>;

/// This Server's Relays as Serving and the Pairings it redeemed use them
/// (ADR-0045): which it Serves through, so an Invite may offer them, and the
/// joins it asks at those it holds a Login at, so a Relay way reaches the
/// Serving Server it names.
pub trait RelayWays: Send + Sync {
    /// A selected relay with a current login. Admission is still checked at join.
    fn packet_login(&self, relay: &str) -> bool {
        self.chosen(relay)
    }

    /// Only used by a packet-capable transport. Byte-only relays skip this step.
    fn join_packet(&self, _relay: String, _server: Fingerprint, _wanted: Wanted) -> PacketJoin {
        Box::pin(async { None })
    }

    /// The address of the Relay `relay` names, written the one way a Relay's
    /// address is, where this Server Serves through it and holds a Login
    /// there not known to need renewing.
    fn served_through(&self, relay: &str) -> Option<String>;

    /// Whether this Server's user has chosen the Relay at `relay`, written
    /// the one way a Relay's address is: whether this Server holds an entry
    /// for it, added or pinned, logged in there or not. A Remote's Relay way at a Relay not
    /// chosen is listed with the Remote and never dialled.
    fn chosen(&self, relay: &str) -> bool;

    /// Joins this Server, at the Relay at `relay`, to the Serving Server
    /// whose full 32-byte identity pin is `server`: the bytes the join carries,
    /// which the Pairing's pinned-key PQ mTLS runs over as it does over a
    /// direct way's socket. The join is asked only while the connection is
    /// still `wanted`. A refusal its user can do something about travels in the
    /// error as a [`RelayRefusal`].
    fn join(&self, relay: String, server: Fingerprint, wanted: Wanted) -> RelayJoin;
}

/// Whether a connection being made to a Serving Server is still wanted:
/// whether anything is still asked of that Server by what it is made for.
#[derive(Clone)]
pub struct Wanted(pub watch::Receiver<()>);

impl Wanted {
    pub fn still(&self) -> bool {
        self.0.has_changed().is_ok()
    }

    /// A connection wanted for as long as `interest` stands.
    #[cfg(test)]
    pub fn while_held(interest: &watch::Sender<()>) -> Self {
        Self(interest.subscribe())
    }
}

/// The failure of a connection no longer wanted as it was being made.
pub fn no_longer_wanted() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Interrupted,
        "nothing is asked of the Serving Server any longer",
    )
}

pub type PacketJoin = Pin<Box<dyn Future<Output = Option<relay::PacketLeg>> + Send>>;

/// A join a Server asks at a Relay, as it comes to be made or not.
pub type RelayJoin = Pin<Box<dyn Future<Output = std::io::Result<Box<dyn ByteStream>>> + Send>>;

/// Why a Relay way reached no Serving Server where its user can do something
/// about it — this Server holds no Login at the Relay, or the Relay will not
/// join the two Servers — rather than the way failing as any may. It travels
/// inside the I/O error the way fails with, so redeeming an Invite no way of
/// which reached its Serving Server can say so.
#[derive(Clone, Debug)]
pub struct RelayRefusal {
    pub code: SessionErrorCode,
    pub message: String,
    /// Why the Serving Server cannot be reached by the Relay way, where its
    /// user can do something about it rather than wait.
    pub unreachable: Option<UnreachableReason>,
}

impl std::fmt::Display for RelayRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RelayRefusal {}

/// The [`RelayRefusal`] `error` carries, however deeply it is wrapped. I/O
/// errors' own `source` passes over what they wrap, so each is looked inside
/// as well as past.
pub fn relay_refusal<'error>(
    error: &'error (dyn std::error::Error + 'static),
) -> Option<&'error RelayRefusal> {
    if let Some(refusal) = error.downcast_ref::<RelayRefusal>() {
        return Some(refusal);
    }
    let wrapped = error
        .downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::get_ref);
    if let Some(refusal) = wrapped.and_then(|wrapped| relay_refusal(wrapped)) {
        return Some(refusal);
    }
    error.source().and_then(relay_refusal)
}

#[derive(Clone)]
pub struct ParsedInvite {
    pub ways: Vec<Way>,
    /// Full-provenance Phase 1 ways decoded from the v2 Invite (types `1..=15`,
    /// preserving automatic vs manual IPs, configured vs invite-only hostnames,
    /// cross-origin overlaps, and dual-port TCP+UDP metadata).
    pub staged_ways: Vec<StagedWay>,
    pub server_pin: Fingerprint,
    pub token: invite_v2::InviteToken,
    pub hostname: String,
}

impl From<invite_v2::StagedInviteV2> for ParsedInvite {
    fn from(invite: invite_v2::StagedInviteV2) -> Self {
        let ways = invite_v2::project_staged_ways(&invite.ways);
        Self {
            ways,
            staged_ways: invite.ways,
            server_pin: invite.serving_pin,
            token: invite.token,
            hostname: invite.hostname,
        }
    }
}

impl From<invite_v2::InviteV2> for ParsedInvite {
    fn from(invite: invite_v2::InviteV2) -> Self {
        let staged_ways = invite
            .ways
            .iter()
            .filter_map(way_to_default_staged_way)
            .collect();
        Self {
            ways: invite.ways,
            staged_ways,
            server_pin: invite.serving_pin,
            token: invite.token,
            hostname: invite.hostname,
        }
    }
}

/// Projects a [`Way`] to a default TCP-only [`StagedWay`] when explicit
/// per-origin provenance is not otherwise known.
pub fn way_to_default_staged_way(way: &Way) -> Option<StagedWay> {
    match way {
        Way::Direct(addr) => {
            let tcp = std::num::NonZeroU16::new(addr.port())?;
            Some(StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: addr.ip().to_canonical(),
                ports: DirectPorts::tcp_only(tcp),
                provenance: IpProvenance::Automatic,
            })))
        }
        Way::Hostname { host, port } => {
            let tcp = std::num::NonZeroU16::new(*port)?;
            let parsed = DirectHostname::parse_exact(host).ok()?;
            Some(StagedWay::Direct(StagedDirectWay::Hostname(
                DirectHostnameEndpoint {
                    host: parsed,
                    ports: DirectPorts::tcp_only(tcp),
                    provenance: HostnameProvenance::InviteOnly,
                    follows_listener: false,
                },
            )))
        }
        Way::Relay(relay) => Some(StagedWay::Relay(relay.clone())),
        Way::Wsl { port } => Some(StagedWay::Wsl { port: *port }),
        Way::Unknown => None,
    }
}

/// Enrolment request body sent on fresh mutual TLS 1.3 Prepare and Commit
/// connections (ADR-0115, ADR-0117).
///
/// Carries NO HTTP token: the ONLY authoritative enrolment token is extracted
/// server-side from the authenticated client RFC 9925 unsigned leaf CommonName
/// (`shaman-invite-<43 base64url chars>`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EnrollmentRequest {
    pub protocol_version: u32,
    pub phase: EnrollmentPhase,
    /// The name the redeeming Server gives itself — its machine's hostname —
    /// by which the Serving side attributes what a Sidekick on it sends.
    /// Said only when committing, so a preparation keeps the shape every
    /// version speaks and a Server of another version is told apart by its
    /// protocol version rather than by a request it cannot read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    /// The offer to pair back this ceremony ends by making, by its id. Taken
    /// only as a commit forms the Pairing: there is no other way to make one
    /// (ADR-0066).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<Uuid>,
    /// Whether the redeeming side is presenting an interactive network sharing
    /// review flow (`true` on reviewed `Prepare` and reviewed `Commit`; `false`
    /// for unreviewed CLI, unattended, or legacy redemptions; ADR-0078, #1292).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub network_sharing_reviewed: bool,
    /// Whether the redeeming side already retains a non-revoked Remote for
    /// this Serving Server's identity, so one-sided retained identity keeps
    /// missing choices private rather than applying fresh defaults (#1292).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retained_identity: bool,
    /// Redeeming side's reviewed local network sharing choice, sent ONLY on
    /// `Commit` when reviewed against a supporting server (`>= 162`; ADR-0078,
    /// #1274, #1292). Always omitted on `Prepare`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_sharing: Option<bool>,
    /// Monotonic local sequence number for [`Self::network_sharing`], sent
    /// ONLY on `Commit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_sharing_seq: Option<u64>,
    /// Serving side's `serving_share` observed during `Prepare`, sent ONLY on
    /// `Commit` so the Serving Server confirms receipt only if unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acked_serving_share: Option<bool>,
    /// Whether the redeeming side's reverse pair-back offer proposes
    /// `network:read`, sent ONLY on `Commit` alongside [`Self::offer`] when
    /// reviewed (`>= 162`; #1274, #1292).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer_network_read: Option<bool>,
    /// Redeeming side's reverse pair-back sharing preference, sent ONLY on
    /// `Commit` alongside [`Self::offer`] when reviewed (`>= 162`; #1274,
    /// #1292).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer_network_sharing: Option<bool>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentPhase {
    Prepare,
    Commit,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EnrollmentResponse {
    pub hostname: String,
    pub protocol_version: u32,
    /// What the Peer asking may do there, unsaid by a Serving Server older than
    /// Grants (ADR-0106).
    #[serde(flatten)]
    pub grant: StatedGrant,
    /// Private LAN discovery secret shared ONLY on successful `Commit` when
    /// serving discovery state is active; always omitted on `Prepare` and when
    /// serving discovery is suppressed (ADR-0120, #1177).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "discovery::opt_secret_base64url"
    )]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub discovery_secret: Option<discovery::DiscoverySecret>,
    /// Serving Server's proposed (`Prepare`) or committed (`Commit`) local
    /// network sharing choice for this directed pairing (`>= 162`; ADR-0078,
    /// #1274, #1292). `None` from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serving_share: Option<bool>,
    /// Whether the Serving Server already retains a Peer record for the
    /// redeeming identity, so one-sided retained identity keeps missing client
    /// choices private rather than applying fresh defaults (#1292).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub server_retained_identity: bool,
    /// Serving Server's committed per-pairing network sharing snapshot, sent
    /// ONLY on `Commit` (`>= 162`; #1274, #1292). Always omitted on `Prepare`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_sharing: Option<PairingNetworkSharing>,
}

impl EnrollmentResponse {
    /// Builds a `Prepare` response, which NEVER carries a discovery secret or
    /// committed sharing snapshot.
    pub fn prepare(hostname: String, protocol_version: u32, grant: StatedGrant) -> Self {
        Self::prepare_with_sharing(hostname, protocol_version, grant, None, false)
    }

    /// Builds a `Prepare` response carrying the Serving Server's proposed
    /// `serving_share` choice and whether the server already retains this peer.
    pub fn prepare_with_sharing(
        hostname: String,
        protocol_version: u32,
        grant: StatedGrant,
        serving_share: Option<bool>,
        server_retained_identity: bool,
    ) -> Self {
        Self {
            hostname,
            protocol_version,
            grant,
            discovery_secret: None,
            serving_share,
            server_retained_identity,
            network_sharing: None,
        }
    }

    /// Builds a `Commit` response carrying `discovery_secret` when active.
    pub fn commit(
        hostname: String,
        protocol_version: u32,
        grant: StatedGrant,
        discovery_secret: Option<discovery::DiscoverySecret>,
    ) -> Self {
        Self::commit_with_sharing(
            hostname,
            protocol_version,
            grant,
            discovery_secret,
            None,
            false,
            None,
        )
    }

    /// Builds a `Commit` response carrying `discovery_secret`, `serving_share`,
    /// `server_retained_identity`, and the committed `network_sharing` snapshot.
    pub fn commit_with_sharing(
        hostname: String,
        protocol_version: u32,
        grant: StatedGrant,
        discovery_secret: Option<discovery::DiscoverySecret>,
        serving_share: Option<bool>,
        server_retained_identity: bool,
        network_sharing: Option<PairingNetworkSharing>,
    ) -> Self {
        Self {
            hostname,
            protocol_version,
            grant,
            discovery_secret,
            serving_share,
            server_retained_identity,
            network_sharing,
        }
    }
}

impl std::fmt::Debug for EnrollmentResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrollmentResponse")
            .field("hostname", &self.hostname)
            .field("protocol_version", &self.protocol_version)
            .field("grant", &self.grant)
            .field(
                "discovery_secret",
                &self.discovery_secret.as_ref().map(|_| "[redacted]"),
            )
            .field("serving_share", &self.serving_share)
            .field("server_retained_identity", &self.server_retained_identity)
            .field("network_sharing", &self.network_sharing)
            .finish()
    }
}

/// What a Serving Server answers a Peer asking whether it answers: the
/// version it speaks, so the Peer judges it against its own floor, where it
/// has not refused the Peer as behind. Explicitly excludes ports, discovery
/// secrets, and temporary traversal candidates (Spec #1168).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PairingHealth {
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<shaman_protocol::RemoteHostInfo>,
    /// What the Peer asking may do there, unsaid by a Serving Server older than
    /// Grants (ADR-0106).
    #[serde(flatten)]
    pub grant: StatedGrant,
    /// Independent default-empty set of supported transport features, separate
    /// from grants (unknown entries skipped on deserialization; Spec #1168).
    #[serde(default)]
    pub transport_support: TransportSupport,
}

/// How a Peer's own offer to pair back stands, as the Server it made it to
/// tells it: plain data to a redeemer, which the offer to pair back reads.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ToldOffer {
    pub id: Uuid,
    pub accepted: bool,
}

/// What a Peer says of its own offer. Nothing here can make one, or name
/// another's: a word about an id that is not the caller's finds no offer.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum OfferWord {
    /// Its user withdrew it, or it knows nothing of it.
    Withdrawn { id: Uuid },
    /// It was accepted and cannot be met, for a reason from a closed set, so
    /// nothing a Peer chose reaches a reader here.
    CannotOffer { id: Uuid, why: CannotOffer },
    /// The Invite it was accepted for.
    Invite { id: Uuid, invite: InviteText },
}

/// Why the machine that made an offer cannot meet it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CannotOffer {
    ServingOff,
    NoWay,
}

impl From<CannotOffer> for OfferHeldUp {
    fn from(why: CannotOffer) -> Self {
        match why {
            CannotOffer::ServingOff => Self::ServingOff,
            CannotOffer::NoWay => Self::NoWay,
        }
    }
}

/// How a Server answers a [`OfferWord`].
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum OfferAnswer {
    /// Taken.
    Noted,
    /// It holds no such offer of the caller's, so whatever it was has ended.
    Gone,
    /// The Invite was not asked for: the offer has not been accepted.
    NotAccepted,
    /// The Invite names another key than the caller's, so it was refused.
    WrongKey,
    /// The last try came to nothing too lately to try again yet.
    TooSoon,
    /// A redemption of it is under way here now.
    Busy,
    /// It could not be taken just now, and may be said again.
    Failed,
    /// The Pairing has formed, and the offer has ended on this side.
    Formed,
    /// The Invite was redeemed to no Pairing, which this side says why of.
    NotFormed,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// The header the Serving listener proves, to this Server's own Session API,
/// that it set the [`AUTHOR_HEADER`](crate::protocol::AUTHOR_HEADER) beside
/// it — naming the Peer it authenticated — rather than a Client or a Peer:
/// its value is a secret this process mints and never shows anyone. A
/// redeemer strips it from whatever it carries to a Remote.
pub const FORWARDED_AUTHOR_PROOF_HEADER: &str = "x-shaman-forwarded-author-proof";

/// The header the Serving listener names the Peer it authenticated in, on
/// everything it carries to this Server's own Session API, proven as the
/// author is, by [`FORWARDED_AUTHOR_PROOF_HEADER`] beside it: so what only
/// the Peer owning a remote brokered Subagent may ask of it is known to be
/// asked by that Peer, and what any Peer or Client may ask is told apart from
/// it (ADR-0095). A request without it is a local Client's. A redeemer strips
/// it from whatever it carries to a Remote.
pub const FORWARDED_PEER_HEADER: &str = "x-shaman-forwarded-peer";

/// The Peer a Serving listener authenticated, as [`FORWARDED_PEER_HEADER`]
/// names it: by its key fingerprint, the name this Server knows it by, and
/// what it may do here as its request was carried.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ForwardedPeer {
    pub fingerprint: String,
    pub name: String,
    pub grant: PeerGrant,
}

impl ForwardedPeer {
    /// The Peer as [`FORWARDED_PEER_HEADER`] carries it: its JSON, encoded
    /// so that whatever its name is it stands in a header.
    pub fn header(&self) -> header::HeaderValue {
        let json = serde_json::to_vec(self).expect("a forwarded Peer always serializes");
        header::HeaderValue::from_str(&URL_SAFE_NO_PAD.encode(json))
            .expect("base64 is a valid header value")
    }

    /// The Peer `value` names, where it is a [`Self::header`] this build
    /// reads.
    pub fn read(value: &header::HeaderValue) -> Option<Self> {
        let json = URL_SAFE_NO_PAD.decode(value.as_bytes()).ok()?;
        serde_json::from_slice(&json).ok()
    }
}

/// `author` as the [`AUTHOR_HEADER`](crate::protocol::AUTHOR_HEADER)
/// carries it: its JSON, encoded so that whatever its words are it stands in
/// a header.
pub fn author_header(author: &crate::protocol::Author) -> header::HeaderValue {
    let json = serde_json::to_vec(author).expect("an author always serializes");
    header::HeaderValue::from_str(&URL_SAFE_NO_PAD.encode(json))
        .expect("base64 is a valid header value")
}

#[derive(Clone)]
pub struct PairingFailure {
    /// Local comparison only. Never populated from a peer failure.
    pub reverse_terms: Option<Box<protocol::OfferHeldUp>>,
    pub code: SessionErrorCode,
    pub message: String,
    /// Why the Remote could not be reached, where its user can do something
    /// about it rather than wait.
    pub unreachable: Option<UnreachableReason>,
    /// Whether the Server asked is who said this, its code among it, rather
    /// than this one having judged it for itself.
    pub said_by_the_other: bool,
    /// Why this Server's identity key, which what failed needed, could not
    /// be got, where that is why it failed.
    pub identity_problem: Option<Box<protocol::IdentityKeyProblem>>,
}

impl PairingFailure {
    pub fn new(code: SessionErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            unreachable: None,
            reverse_terms: None,
            said_by_the_other: false,
            identity_problem: None,
        }
    }

    /// This failure, which this Server's identity key not being got, as
    /// `problem` says, is why of.
    #[must_use]
    pub fn with_identity_problem(mut self, problem: protocol::IdentityKeyProblem) -> Self {
        self.identity_problem = Some(Box::new(problem));
        self
    }

    /// The failure the Server asked said, as it said it.
    pub fn said_by_the_other(code: SessionErrorCode, message: impl Into<String>) -> Self {
        Self {
            said_by_the_other: true,
            ..Self::new(code, message)
        }
    }

    /// The failure `refusal` says, a Relay way having been refused for it.
    pub fn refused(refusal: RelayRefusal) -> Self {
        Self {
            code: refusal.code,
            message: refusal.message,
            unreachable: refusal.unreachable,
            reverse_terms: None,
            said_by_the_other: false,
            identity_problem: None,
        }
    }
}

/// What the transport of a Pairing's connection — dialled to a direct way,
/// or a joined stream's — shows of the Server at its far end, as
/// the Server on either side watches it, and the transport itself, which is
/// given up — dropped there and then, whatever it was still sending — once
/// that Server is judged gone.
///
/// HTTP/2's keepalive judges the stream only once it is under way, so until
/// the other Server's HTTP/2 preface has come the stream is given up where
/// that has not come within the startup time it is given, or the transport has
/// ended without it. From then on the
/// keepalive judges it ([`Keepalive`]), but its verdict closes the
/// stream gracefully, flushing what is queued first, and a transport whose
/// far end takes nothing in never flushes. So the transport is given up
/// regardless once it has stalled — the other Server sending nothing, or
/// what is sent it going nowhere — for the keepalive's `interval` and
/// `timeout`, by when the keepalive has given the stream up, and `timeout`
/// again for the close.
pub struct Liveness<S> {
    pub transport: StdMutex<Option<S>>,
    /// Wakes whatever last used the transport, so it finds it given up.
    pub waker: AtomicWaker,
    /// Whether the other Server's HTTP/2 preface has all come.
    pub begun: watch::Sender<bool>,
    /// What has last moved over the transport.
    pub moved: StdMutex<Moved>,
    /// Whether the transport has gone: given up, or let go by what used it.
    pub gone: watch::Sender<bool>,
}

/// What has last moved over a connection's transport.
#[derive(Clone, Copy)]
pub struct Moved {
    /// When the other Server last sent anything.
    pub heard: tokio::time::Instant,
    /// Since when what is sent it has gone nowhere, while it has not.
    pub held_since: Option<tokio::time::Instant>,
}

impl<S> Liveness<S> {
    /// `transport` as HTTP/2 is run over it, the other Server's `preface`
    /// expected first, and what watches it.
    pub fn watch(transport: S, preface: Preface) -> (Watched<S>, Arc<Self>) {
        let liveness = Arc::new(Self {
            transport: StdMutex::new(Some(transport)),
            waker: AtomicWaker::new(),
            begun: watch::Sender::new(false),
            moved: StdMutex::new(Moved {
                heard: tokio::time::Instant::now(),
                held_since: None,
            }),
            gone: watch::Sender::new(false),
        });
        let watched = Watched {
            liveness: liveness.clone(),
            preface,
        };
        (watched, liveness)
    }

    /// Waits for the other Server to begin HTTP/2, giving the transport up
    /// where it has not within `startup`, or as soon as the transport has gone
    /// without it.
    pub async fn begun_within(&self, startup: tokio::time::Duration) -> std::io::Result<()> {
        let (mut begun, mut gone) = (self.begun.subscribe(), self.gone.subscribe());
        let failed = tokio::select! {
            biased;
            _ = begun.wait_for(|begun| *begun) => return Ok(()),
            _ = gone.wait_for(|gone| *gone) => std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "the connection ended before the other Server began HTTP/2 over it",
            ),
            () = tokio::time::sleep(startup) => std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the other Server did not begin HTTP/2 over the connection in time",
            ),
        };
        self.give_up();
        Err(failed)
    }

    /// Resolves once the stream is judged gone, having given its transport
    /// up, or once the transport has gone otherwise: the other Server not
    /// beginning HTTP/2 within `startup`, or, once it has, the transport
    /// stalling for as long as `keepalive` gives the stream and its close.
    pub async fn lost(&self, startup: tokio::time::Duration, keepalive: Keepalive) {
        self.lost_pausable(startup, keepalive, None).await;
    }

    /// [`Self::lost`], pausing stall expiry while `pause` says the app is
    /// backgrounded so primary connections survive naturally without background
    /// keepalive probes or spurious background tear-downs (ADR-0123).
    pub async fn lost_pausable(
        &self,
        startup: tokio::time::Duration,
        keepalive: Keepalive,
        pause: Option<Arc<KeepalivePause>>,
    ) {
        let judging = async {
            if self.begun_within(startup).await.is_err() {
                return;
            }
            let bound = keepalive.interval + keepalive.timeout * 2;
            loop {
                if let Some(ref gate) = pause
                    && gate.is_paused()
                {
                    gate.wait_resumed().await;
                    // Time spent suspended/backgrounded must never count as a
                    // stall on return; foreground `/health` validates the path.
                    self.reset_stall_anchor();
                    continue;
                }
                let given_up_at = self.stalled_since() + bound;
                if tokio::time::Instant::now() >= given_up_at {
                    self.give_up();
                    return;
                }
                match pause {
                    Some(ref gate) => {
                        tokio::select! {
                            () = tokio::time::sleep_until(given_up_at) => {}
                            () = gate.wait_paused() => {}
                        }
                    }
                    None => tokio::time::sleep_until(given_up_at).await,
                }
            }
        };
        let mut gone = self.gone.subscribe();
        tokio::select! {
            () = judging => {}
            _ = gone.wait_for(|gone| *gone) => {}
        }
    }

    /// Resets the liveness stall anchor to now (used when resuming from a
    /// background pause so background silence does not trigger false expiry).
    fn reset_stall_anchor(&self) {
        let mut moved = self
            .moved
            .lock()
            .expect("connection movement lock is not poisoned");
        let now = tokio::time::Instant::now();
        moved.heard = now;
        if moved.held_since.is_some() {
            moved.held_since = Some(now);
        }
    }

    /// Since when the transport has stalled, as far as can be told: since
    /// the other Server last sent anything, or since what is sent it last
    /// went anywhere, whichever is longer ago.
    pub fn stalled_since(&self) -> tokio::time::Instant {
        let moved = *self
            .moved
            .lock()
            .expect("connection movement lock is not poisoned");
        moved
            .held_since
            .map_or(moved.heard, |held_since| held_since.min(moved.heard))
    }

    /// Notes that what is sent the other Server is going nowhere just now
    /// where `held`, and that it is moving otherwise.
    pub fn note_sending(&self, held: bool) {
        let mut moved = self
            .moved
            .lock()
            .expect("connection movement lock is not poisoned");
        moved.held_since = held.then(|| moved.held_since.unwrap_or_else(tokio::time::Instant::now));
    }

    /// Drops the transport, and has whatever uses it find it gone.
    pub fn give_up(&self) {
        drop(
            self.transport
                .lock()
                .expect("connection transport lock is not poisoned")
                .take(),
        );
        self.waker.wake();
        self.gone.send_replace(true);
    }
}

/// Shared foreground/background pause gate used to stop HTTP/2 idle PING
/// keepalives and [`Liveness`] stall expiry while the app is backgrounded
/// without closing surviving primary connections (ADR-0123).
#[derive(Debug)]
pub struct KeepalivePause {
    paused: std::sync::atomic::AtomicBool,
    changed: Arc<tokio::sync::Notify>,
}

impl Default for KeepalivePause {
    fn default() -> Self {
        Self::new()
    }
}

impl KeepalivePause {
    pub fn new() -> Self {
        Self {
            paused: std::sync::atomic::AtomicBool::new(false),
            changed: Arc::new(tokio::sync::Notify::new()),
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Sets whether keepalives are paused, returning the previous state.
    pub fn set_paused(&self, paused: bool) -> bool {
        let prev = self
            .paused
            .swap(paused, std::sync::atomic::Ordering::AcqRel);
        if prev != paused {
            self.changed.notify_waiters();
        }
        prev
    }

    pub fn notified_owned(&self) -> tokio::sync::futures::OwnedNotified {
        Arc::clone(&self.changed).notified_owned()
    }

    pub async fn wait_paused(&self) {
        loop {
            let mut notified = std::pin::pin!(self.notified_owned());
            notified.as_mut().enable();
            if self.is_paused() {
                return;
            }
            notified.await;
        }
    }

    pub async fn wait_resumed(&self) {
        loop {
            let mut notified = std::pin::pin!(self.notified_owned());
            notified.as_mut().enable();
            if !self.is_paused() {
                return;
            }
            notified.await;
        }
    }
}

/// Gives a connection's transport up as it goes, unless it is kept.
pub struct GivenUpUnlessKept<S>(Option<Arc<Liveness<S>>>);

impl<S> GivenUpUnlessKept<S> {
    pub fn keep(mut self) {
        self.0 = None;
    }
}

impl<S> Drop for GivenUpUnlessKept<S> {
    fn drop(&mut self) {
        if let Some(liveness) = self.0.take() {
            liveness.give_up();
        }
    }
}

/// A connection's transport as HTTP/2 runs over it, watched as
/// [`Liveness`] says. Once given up, it fails whatever is asked of it.
pub struct Watched<S> {
    pub liveness: Arc<Liveness<S>>,
    /// What is still to come of the other Server's preface.
    pub preface: Preface,
}

impl<S> Drop for Watched<S> {
    /// The transport goes with what used it.
    fn drop(&mut self) {
        self.liveness.give_up();
    }
}

impl<S: Unpin> Watched<S> {
    /// Sends over the transport as `poll` does, noting whether what is sent
    /// is going anywhere.
    pub fn poll_send<T>(
        &self,
        context: &mut TaskContext<'_>,
        poll: impl FnOnce(Pin<&mut S>, &mut TaskContext<'_>) -> Poll<std::io::Result<T>>,
    ) -> Poll<std::io::Result<T>> {
        let sent = self.poll_transport(context, poll);
        self.liveness.note_sending(sent.is_pending());
        sent
    }

    /// Polls the transport as `poll` does, or fails where it has been given
    /// up.
    pub fn poll_transport<T>(
        &self,
        context: &mut TaskContext<'_>,
        poll: impl FnOnce(Pin<&mut S>, &mut TaskContext<'_>) -> Poll<std::io::Result<T>>,
    ) -> Poll<std::io::Result<T>> {
        self.liveness.waker.register(context.waker());
        let mut transport = self
            .liveness
            .transport
            .lock()
            .expect("connection transport lock is not poisoned");
        match transport.as_mut() {
            Some(transport) => poll(Pin::new(transport), context),
            None => Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "the connection was given up",
            ))),
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Watched<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buffer.filled().len();
        ready!(self.poll_transport(context, |transport, context| {
            transport.poll_read(context, buffer)
        }))?;
        let this = &mut *self;
        let read = &buffer.filled()[before..];
        if !read.is_empty() {
            this.liveness
                .moved
                .lock()
                .expect("connection movement lock is not poisoned")
                .heard = tokio::time::Instant::now();
        }
        if !this.preface.done() && this.preface.take_in(read) {
            this.liveness.begun.send_replace(true);
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Watched<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
        buffer: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        self.poll_send(context, |transport, context| {
            transport.poll_write(context, buffer)
        })
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
        buffers: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        self.poll_send(context, |transport, context| {
            transport.poll_write_vectored(context, buffers)
        })
    }

    fn is_write_vectored(&self) -> bool {
        self.liveness
            .transport
            .lock()
            .expect("connection transport lock is not poisoned")
            .as_ref()
            .is_some_and(AsyncWrite::is_write_vectored)
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        self.poll_send(context, |transport, context| transport.poll_flush(context))
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        self.poll_send(context, |transport, context| {
            transport.poll_shutdown(context)
        })
    }
}

/// What is still to come of the HTTP/2 connection preface the other Server
/// on a Pairing's connection sends first: from the redeeming Server, the client's
/// magic and a SETTINGS frame; from the Serving Server, a SETTINGS frame.
/// What it says is HTTP/2's to judge; this only counts it in.
pub struct Preface {
    /// How much of the client's magic is still to come.
    pub magic: usize,
    /// The SETTINGS frame's header, as much of it as has come.
    pub header: [u8; 9],
    pub header_read: usize,
    /// How much of the SETTINGS frame's payload is still to come, once its
    /// header has.
    pub payload: usize,
}

impl Preface {
    /// The redeeming Server's preface.
    pub fn of_client() -> Self {
        Self {
            magic: b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".len(),
            ..Self::of_server()
        }
    }

    /// The Serving Server's preface.
    pub fn of_server() -> Self {
        Self {
            magic: 0,
            header: [0; 9],
            header_read: 0,
            payload: 0,
        }
    }

    pub fn done(&self) -> bool {
        self.magic == 0 && self.header_read == self.header.len() && self.payload == 0
    }

    /// Counts in `read`, the next bytes the other Server sent: whether the
    /// preface has now all come.
    pub fn take_in(&mut self, mut read: &[u8]) -> bool {
        let magic = self.magic.min(read.len());
        self.magic -= magic;
        read = &read[magic..];
        if self.header_read < self.header.len() {
            let header = (self.header.len() - self.header_read).min(read.len());
            self.header[self.header_read..self.header_read + header]
                .copy_from_slice(&read[..header]);
            self.header_read += header;
            read = &read[header..];
            if self.header_read == self.header.len() {
                let [high, middle, low, ..] = self.header;
                self.payload =
                    usize::from(high) << 16 | usize::from(middle) << 8 | usize::from(low);
            }
        }
        if self.header_read == self.header.len() {
            self.payload -= self.payload.min(read.len());
        }
        self.done()
    }
}

/// `request` made safe to carry on: rid of every hop-by-hop header, and of
/// the host, credentials, Pairing protocol version and floor and the codings
/// it asked for that it came with, and with `added` set after all it
/// carries. A Pairing's coding is its own (see [`compression`]): whichever
/// side carries a request on asks for one itself, or for none.
pub fn passed_on<B>(request: Request<B>, added: HeaderMap) -> Request<B> {
    let (mut parts, body) = request.into_parts();
    remove_hop_by_hop_headers(&mut parts.headers);
    parts.headers.remove(header::HOST);
    parts.headers.remove(header::AUTHORIZATION);
    parts.headers.remove(PAIRING_PROTOCOL_HEADER);
    parts.headers.remove(PAIRING_FLOOR_HEADER);
    parts.headers.remove(header::ACCEPT_ENCODING);
    parts.headers.extend(added);
    Request::from_parts(parts, body)
}

/// The failure of a carried request that got no answer. A request that never
/// connected was never delivered; once connected, it may have been, whatever
/// went wrong after.
pub fn undelivered_or_lost(never_connected: bool) -> PairingFailure {
    if never_connected {
        PairingFailure::new(
            SessionErrorCode::PairingConnectionFailed,
            "Remote API request could not be delivered",
        )
    } else {
        PairingFailure::new(
            SessionErrorCode::PairingOutcomeUnknown,
            "Remote API request was delivered, and its answer was lost",
        )
    }
}

pub fn remove_hop_by_hop_headers(headers: &mut HeaderMap) {
    let named_by_connection = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| header::HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect::<Vec<_>>();
    for name in named_by_connection {
        headers.remove(name);
    }
    for name in [
        header::CONNECTION,
        header::HeaderName::from_static("keep-alive"),
        header::PROXY_AUTHENTICATE,
        header::PROXY_AUTHORIZATION,
        header::TE,
        header::TRAILER,
        header::TRANSFER_ENCODING,
        header::UPGRADE,
    ] {
        headers.remove(name);
    }
}

pub fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    shaman_tls::pq_pairing_provider()
}

/// Whether `text` has an Invite's form, `shaman-v<n>-…`, around which only
/// whitespace stands, whether or not its payload reads: what a scanner stops
/// at, so that an old v1 Invite, a malformed Invite, or one from a newer
/// Shaman is shown for what it is, while anything else it reads is passed over.
pub fn has_invite_form(text: &str) -> bool {
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix("shaman-v") else {
        return false;
    };
    let Some((version, _payload)) = rest.split_once('-') else {
        return false;
    };
    !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit())
}

/// Parses a user-supplied `shaman-v2-` Invite string (trimming surrounding
/// whitespace on user input only and enforcing the 32,768-byte limit before
/// decoding). Preserves the distinction between legacy `shaman-v1-` invites
/// (update Shaman on the other machine) and future versions (update Shaman on
/// this machine).
pub fn parse_invite(invite: &str) -> std::result::Result<ParsedInvite, PairingFailure> {
    invite_v2::parse_staged_user_invite_v2(invite)
        .map(ParsedInvite::from)
        .map_err(invite_v2_decode_failure)
}

/// Converts a version 2 Invite decode error into a [`PairingFailure`] with
/// canonical error code and user-facing update guidance.
pub fn invite_v2_decode_failure(error: invite_v2::InviteDecodeError) -> PairingFailure {
    let code = match error.kind() {
        invite_v2::InviteErrorKind::OlderVersion | invite_v2::InviteErrorKind::NewerVersion => {
            SessionErrorCode::UnsupportedInviteVersion
        }
        invite_v2::InviteErrorKind::Malformed => SessionErrorCode::InvalidInvite,
    };
    PairingFailure::new(code, error.to_string())
}

pub fn ways_are_unique_and_nonempty(ways: &[Way]) -> bool {
    !ways.is_empty() && ways.iter().collect::<HashSet<_>>().len() == ways.len()
}

/// Whether `way` is written as an Invite carries one: a direct way is an
/// eligible, unscoped, nonzero-port address, a Relay way names its Relay by
/// the one way a Relay's address is written, and a WSL way has a nonzero port.
pub fn well_formed(way: &Way) -> bool {
    match way {
        Way::Direct(address) => DirectAddressPolicy::STANDARD.is_eligible_socket_addr(*address),
        Way::Hostname { host, port } => *port != 0 && DirectHostname::parse_exact(host).is_ok(),
        Way::Relay(relay) => canonical_relay(relay),
        Way::Wsl { port } => *port != 0,
        Way::Unknown => false,
    }
}

/// Whether `relay` is a Relay's address written the one way one is: the only
/// kind anything is ever asked at. [`relay::undiallable`] says why another is
/// not.
pub fn canonical_relay(relay: &str) -> bool {
    shaman_relay_protocol::canonical_address(relay).as_deref() == Some(relay)
}

/// What `response` says, decoded as `T` — `None` where it says anything
/// else, or more than [`PAIRING_ANSWER_BUDGET`], which is read no further.
pub async fn small_answer<T: DeserializeOwned>(
    response: http::Response<impl http_body::Body<Error: Into<BoxError>>>,
) -> Option<T> {
    let read = Limited::new(response.into_body(), PAIRING_ANSWER_BUDGET)
        .collect()
        .await
        .ok()?
        .to_bytes();
    serde_json::from_slice(&read).ok()
}

/// Refuses a Remote's name with nothing in it, with anything around it, or
/// that is [`EVERYWHERE`](crate::protocol::EVERYWHERE) in any case — the word
/// that names every Server at once wherever an Origin is named, so a Remote
/// by that name, named back as its Origin, would name every Server instead.
pub fn validate_remote_name(name: &str) -> std::result::Result<(), PairingFailure> {
    use crate::protocol::RemoteNameError;
    crate::protocol::validate_remote_name(name).map_err(|error|{
 let message=match error{
 RemoteNameError::Blank|RemoteNameError::OuterWhitespace=>"A remote's name must contain non-whitespace characters without outer whitespace".to_owned(),
 RemoteNameError::Reserved=>format!("`{}` names every server at once, so no remote may be named so; choose another name",crate::protocol::EVERYWHERE)
 };
 PairingFailure::new(SessionErrorCode::InvalidRemoteName,message)
 })
}

pub fn internal_pairing_failure(_error: anyhow::Error) -> PairingFailure {
    // Credential-bearing inputs and filesystem contents are deliberately not
    // copied into an outward error which a caller might later Log.
    PairingFailure::new(
        SessionErrorCode::PairingConnectionFailed,
        "Pairing operation failed",
    )
}

pub fn generate_invite_token() -> Result<invite_v2::InviteToken, invite_v2::TokenGenerationError> {
    invite_v2::InviteToken::generate_with(|bytes| {
        crypto_provider()
            .secure_random
            .fill(bytes)
            .map_err(|_| invite_v2::TokenGenerationError)
    })
}

pub fn new_token() -> invite_v2::InviteToken {
    generate_invite_token().expect("OS cryptographic random source generates token")
}

/// The name this Server reports itself by: its machine's hostname.
pub fn machine_hostname() -> String {
    short_hostname(
        &hostname::get()
            .ok()
            .and_then(|name| name.into_string().ok())
            .unwrap_or_default(),
    )
}

/// `hostname` up to its first `.`, so a machine is named as its user knows it
/// — `laptop`, not `laptop.local` or a domain it happens to sit in — and
/// `remote` where that leaves nothing.
pub fn short_hostname(hostname: &str) -> String {
    let name = hostname.split('.').next().unwrap_or_default().trim();
    if name.is_empty() {
        "remote".to_owned()
    } else {
        name.to_owned()
    }
}

pub fn read_records<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read(path) {
        Ok(bytes) => {
            protect_current_user_file(path)?;
            serde_json::from_slice(&bytes).with_context(|| format!("read Pairing records {path:?}"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error).with_context(|| format!("read Pairing records {path:?}")),
    }
}

/// Stores `value` as the Pairing records at `path`, replacing what was there
/// whole or not at all.
pub fn write_private_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut records = serde_json::to_vec(value).context("encode Pairing records")?;
    records.push(b'\n');
    replace_private_file(path, &records)
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use http::StatusCode;
    use http_body_util::Full;

    use super::*;

    #[test]
    fn a_machine_is_named_by_its_hostname_up_to_the_first_dot() {
        assert_eq!(short_hostname("laptop"), "laptop");
        assert_eq!(short_hostname(" laptop.local\n"), "laptop");
        assert_eq!(short_hostname("build-7.ci.example.com"), "build-7");
        for nameless in ["", "  ", ".local", " .example.com"] {
            assert_eq!(short_hostname(nameless), "remote", "{nameless:?}");
        }
    }

    /// What has an Invite's form, `shaman-v<n>-…`, is one, however its
    /// payload reads; anything else, as a scanner may read, is not.
    #[test]
    fn an_invite_is_told_by_its_form_alone() {
        for invite in [
            "shaman-v1-eyJ3IjpbXX0",
            "shaman-v1-@@@",
            "shaman-v1-",
            "shaman-v12-eyJ3IjpbXX0",
            "  shaman-v1-eyJ3IjpbXX0\n",
        ] {
            assert!(has_invite_form(invite), "{invite:?}");
        }
        for other in [
            "",
            "eyJ3IjpbXX0",
            "https://example.com/shaman-v1-eyJ3IjpbXX0",
            "shaman-",
            "shaman-v-eyJ3IjpbXX0",
            "shaman-vx-eyJ3IjpbXX0",
            "shaman-is-cool",
            "WIFI:S:home;T:WPA;P:secret;;",
        ] {
            assert!(!has_invite_form(other), "{other:?}");
        }
    }

    /// An Invite without its start was most likely copied without its first
    /// characters, which is said rather than calling the whole of it malformed.
    #[test]
    fn an_invite_without_its_start_says_what_is_missing() {
        let refused = parse_invite("eyJ3IjpbXX0")
            .err()
            .map(|refused| (refused.code, refused.message));
        assert_eq!(
            refused,
            Some((
                SessionErrorCode::InvalidInvite,
                "Invite must start with `shaman-`; was all of it copied?".to_owned()
            ))
        );
    }

    #[test]
    fn a_legacy_v1_invite_asks_to_update_the_other_machine() {
        let refused = parse_invite("shaman-v1-eyJ3IjpbXX0")
            .err()
            .map(|refused| (refused.code, refused.message));
        assert_eq!(
            refused,
            Some((
                SessionErrorCode::UnsupportedInviteVersion,
                invite_v2::OLD_INVITE_MESSAGE.to_owned()
            ))
        );
    }

    #[test]
    fn a_future_v3_invite_asks_to_update_this_machine() {
        let refused = parse_invite("shaman-v3-AAAA")
            .err()
            .map(|refused| (refused.code, refused.message));
        assert_eq!(
            refused,
            Some((
                SessionErrorCode::UnsupportedInviteVersion,
                invite_v2::NEWER_INVITE_VERSION_MESSAGE.to_owned()
            ))
        );
    }

    #[test]
    fn no_remote_may_be_named_everywhere_in_any_case() {
        for reserved in ["everywhere", "Everywhere", "EVERYWHERE"] {
            let refusal = validate_remote_name(reserved).expect_err("the name is reserved");
            assert_eq!(refusal.code, SessionErrorCode::InvalidRemoteName);
            assert_eq!(
                refusal.message,
                "`everywhere` names every server at once, so no remote may be named so; choose \
                 another name"
            );
        }
        for named in ["workstation", "everywhere-else", "not everywhere"] {
            assert!(validate_remote_name(named).is_ok(), "{named}");
        }
    }

    fn answering(status: StatusCode, body: Vec<u8>) -> http::Response<Full<Bytes>> {
        http::Response::builder()
            .status(status)
            .body(Full::new(Bytes::from(body)))
            .expect("an answer")
    }

    /// What a newer side says as a Pairing is formed and kept is read as far
    /// as this build knows it, every field it adds passed over (ADR-0078):
    /// its Invite, its enrollment and the answer to it, its health, and the
    /// Relays it says it Serves through.
    #[tokio::test]
    async fn the_pairing_ceremony_from_a_newer_side_is_read_past_every_field_it_adds() {
        let invite = invite_v2::encode_invite_v2(&invite_v2::InviteV2 {
            serving_pin: Fingerprint::from_bytes([0x11; 32]),
            token: invite_v2::InviteToken::from_bytes([0x22; 32]),
            hostname: "workstation".to_owned(),
            ways: vec![Way::Direct("192.0.2.10:7443".parse().unwrap())],
        })
        .unwrap();
        let parsed = parse_invite(&invite).ok().expect("a v2 Invite is read");
        assert_eq!(parsed.hostname, "workstation");

        let enrollment: EnrollmentRequest = serde_json::from_value(serde_json::json!({
            "protocol_version": 900,
            "phase": "commit",
            "hostname": "laptop",
            "device": { "kind": "a field added since this build" },
        }))
        .expect("an enrollment from a newer Peer is read");
        assert_eq!(enrollment.hostname.as_deref(), Some("laptop"));
        let enrolled: EnrollmentResponse = serde_json::from_value(serde_json::json!({
            "hostname": "workstation",
            "protocol_version": 900,
            "floor": 117,
        }))
        .expect("an enrollment's answer from a newer Server is read");
        assert_eq!(enrolled.hostname, "workstation");

        let health =
            br#"{"protocol_version": 900, "floor": 117, "transport_support": ["future_h3"]}"#
                .to_vec();
        assert!(
            small_answer::<PairingHealth>(answering(StatusCode::OK, health))
                .await
                .is_some_and(|health| {
                    health.protocol_version == 900 && health.transport_support.is_empty()
                }),
            "a newer Server's health is read and unknown transport features are skipped"
        );

        let told = parse_pairing_update_line(
            br#"{"direct":{"state":"future_listener_state","extra":1},"relays":["https://relay.example.com"],"transport_support":["future_h3"],"weather":"clear"}"#,
        )
        .expect("a newer Server's PairingUpdate with unknown direct state and transport features is read");
        assert_eq!(told.direct, DirectListenerOffer::Unknown);
        assert_eq!(told.relays, ["https://relay.example.com"]);
        assert!(told.transport_support.is_empty());
    }

    /// What each answer says of a Peer's Grant: nothing, from a Server older
    /// than Grants, and from one newer than this build what it knows of it.
    #[test]
    fn every_answer_naming_a_grant_is_read_from_an_older_side_and_a_newer_one() {
        use crate::protocol::{PeerCapability, PostureCeiling};

        fn stated<T: DeserializeOwned>(
            mut answer: serde_json::Value,
            grant: serde_json::Value,
            read: impl Fn(&T) -> Option<PeerGrant>,
        ) -> Option<PeerGrant> {
            answer
                .as_object_mut()
                .unwrap()
                .extend(grant.as_object().unwrap().clone());
            read(&serde_json::from_value(answer).expect("the answer is read"))
        }
        let each = |grant: serde_json::Value| {
            [
                stated::<EnrollmentResponse>(
                    serde_json::json!({ "hostname": "workstation", "protocol_version": 900 }),
                    grant.clone(),
                    |said| said.grant.grant(),
                ),
                stated::<PairingHealth>(
                    serde_json::json!({ "protocol_version": 900 }),
                    grant.clone(),
                    |said| said.grant.grant(),
                ),
                stated::<PairingUpdate>(
                    serde_json::json!({ "direct": { "state": "closed" }, "relays": [] }),
                    grant,
                    |said| said.grant.grant(),
                ),
            ]
        };

        assert_eq!(each(serde_json::json!({})), [None, None, None]);
        let known = PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Unknown);
        assert_eq!(
            each(serde_json::json!({
                "capabilities": ["terminal:open", "sessions:read"],
                "posture_ceiling": "supervised",
            })),
            [Some(known.clone()), Some(known.clone()), Some(known)]
        );
        let paused = PeerGrant::new([], PostureCeiling::Ask);
        assert_eq!(
            each(serde_json::json!({ "capabilities": [], "posture_ceiling": "ask" })),
            [Some(paused.clone()), Some(paused.clone()), Some(paused)],
            "paused is not unsaid"
        );
    }

    #[tokio::test]
    async fn a_small_answer_is_read_no_further_than_the_budget() {
        let health = serde_json::to_vec(&PairingHealth {
            protocol_version: 7,
            host: None,
            grant: StatedGrant::default(),
            transport_support: TransportSupport::empty(),
        })
        .expect("encode a health answer");
        assert!(
            small_answer::<PairingHealth>(answering(StatusCode::OK, health))
                .await
                .is_some_and(|health| health.protocol_version == 7)
        );
        let mut padded = b"{\"protocol_version\": 7".to_vec();
        padded.extend(std::iter::repeat_n(b' ', PAIRING_ANSWER_BUDGET));
        padded.push(b'}');
        assert!(
            small_answer::<PairingHealth>(answering(StatusCode::OK, padded))
                .await
                .is_none(),
            "an answer past the budget is not read, however well it would decode"
        );
    }
}
