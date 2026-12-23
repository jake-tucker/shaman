//! The redeeming side of a Pairing: the [`Redeemer`], which redeems Invites
//! and owns the Remotes they form.
//!
//! It keeps each Remote's record in `remotes.json`, asks each through the
//! pinned-key client by whichever of its ways answers, and keeps its Relay
//! ways up with what it tells of the Relays it Serves through, its direct
//! ways staying as its Invite gave them. Beside them it keeps what the Remote
//! last said this Server may do there (ADR-0106), from every answer that says
//! so, and lets what the Remote refused wait, asking nothing, until it says
//! otherwise ([`Redeemer::allowed_again`]). A Relay way is dialled only at a
//! Relay this Server's user has chosen by adding it; one at any other is
//! listed with the Remote and nothing more.
//!
//! Nothing a Server alone does is here. The offer to pair back attaches by
//! [`RedeemerHooks`], its fields riding on each record as plain data, and a
//! thin Client passes none.

mod viewing;
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex as StdMutex, RwLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use anyhow::Context as _;
use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use serde::{Deserialize, Serialize};
use shaman_identity::{CanonicalIdentity, Fingerprint, IdentityAlgorithm, IdentityStrategy};
use tokio::sync::watch;
use uuid::Uuid;

use super::{
    Behind, BoxError, DirectAddressPolicy, DirectDialLimits, DirectEndpointKey, DirectIpOffer,
    EnrollmentPhase, EnrollmentRequest, EnrollmentResponse, FORWARDED_AUTHOR_PROOF_HEADER,
    FORWARDED_PEER_HEADER, GivenRelays, HostResolver, HostnameKey, Identity, IdentityMaterial,
    IpProvenance, Keepalive, NetworkSharingSyncRequest, NetworkSharingSyncResponse, OsHostResolver,
    PAIRING_ANSWER_BUDGET, PAIRING_NETWORK_SHARING_PATH, PAIRING_UPDATES_PATH,
    PAIRING_WITHDRAWAL_PATH, PEER_API_PREFIX, PairingFailure, PairingHealth, PairingProtocol,
    PairingUpdate, PairingUpdateStream, PairingUpdateStreamError, ParsedInvite, RelayWays,
    STREAMS_AT_ONCE, StagedDirectWay, StagedWay, StoredDirectWays, ToldOffer, TransportSupport,
    WslTransport, author_header,
    client::{
        Answer, AnswerBody, Answered, AttemptFailures, Carrier, CheckedConnection,
        DeliveryDecision, DeliveryPolicy, DirectProxies, Following, NoAnswer, PairingHttpClient,
        PinnedTls, PrimaryUnreached, RequestBody, StrongClient, Unanswered, WayAttempt, WayDialer,
        dial_enrollment_staged, first_answer, first_answer_staged_for_health,
        first_answer_staged_with_policy, next_observation,
    },
    compression::{self, Gunzipped},
    discovery::{DiscoveryInstance, DiscoverySecret},
    discovery_store::{DiscoveryApplyOutcome, MatchedRemoteDiscovery, RemoteDiscoveryStore},
    internal_pairing_failure,
    lan_discovery::{
        DiscoveryCandidateKey, LanDiscoveryCache, LanDiscoveryCandidate, LanDiscoveryIngestOutcome,
        ObservedLanService,
    },
    machine_hostname, parse_invite, passed_on, platform_wsl_transport,
    pq::AuthenticatedServerConnection,
    read_records, remove_hop_by_hop_headers, small_answer, stated_version, undelivered_or_lost,
    validate_pairing_update, validate_remote_name, way_to_default_staged_way, write_private_json,
};
use crate::protocol::{
    AUTHOR_HEADER, Author, DisclosedConnectionDetail, DisclosedConnectionDetailRequest,
    IdentityAlgorithmTag, IdentityStrategyTag, NETWORK_SHARING_SINCE,
    NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH, NETWORK_TOPOLOGY_EVENTS_PATH, NETWORK_TOPOLOGY_PATH,
    NetworkSharingState, NetworkTopologyEvent, NetworkTopologySnapshot,
    PAIRING_SHARING_REVIEW_SINCE, PeerCapability, PeerGrant, PrepareInviteRequest, PreparedInvite,
    RedeemInviteRequest, Remote, RemoteHealth, RemoteRemoval, RemoteStatus, SavedIdentityDetails,
    SessionError, SessionErrorCode, SessionTimestamp, StatedGrant, Way,
};

/// The file under its directory a redeemer keeps its Remotes' records in.
pub const REMOTES_FILE: &str = "remotes.json";

struct PrivateReview {
    epoch: u64,
    request: PrepareInviteRequest,
    verified: shaman_protocol::InviteVerification,
    offers: Vec<StoredMadeOffer>,
    expires: tokio::time::Instant,
}

struct ProvisionalRemote<'a> {
    remote: &'a Remote,
    server_pin: Fingerprint,
    offer: Option<StoredMadeOffer>,
    replaced: Option<Fingerprint>,
    epoch: u64,
    direct_ways: StoredDirectWays,
    review: Option<&'a PrivateReview>,
}

/// Converts a verified post-quantum [`CanonicalIdentity`] into saved offline
/// display details (ADR-0115).
fn saved_identity_details(identity: &CanonicalIdentity) -> SavedIdentityDetails {
    SavedIdentityDetails {
        strategy: match identity.strategy() {
            IdentityStrategy::Hardware => IdentityStrategyTag::Hardware,
            IdentityStrategy::Hybrid => IdentityStrategyTag::Hybrid,
            IdentityStrategy::Software => IdentityStrategyTag::Software,
        },
        algorithm: match identity.algorithm() {
            IdentityAlgorithm::MlDsa87 => IdentityAlgorithmTag::MlDsa87,
            IdentityAlgorithm::MlDsa65 => IdentityAlgorithmTag::MlDsa65,
            IdentityAlgorithm::MlDsa65EcdsaP256Sha512 => {
                IdentityAlgorithmTag::MlDsa65EcdsaP256Sha512
            }
        },
        unknown_attempt: false,
    }
}

/// Identifies one Pairing instance across maps keyed by pairing lifetime:
/// its pinned full 32-byte Serving fingerprint and its local generation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct PairingKey(pub(crate) Fingerprint, pub(crate) u64);

impl PairingKey {
    pub(crate) fn of(remote: &StoredRemote) -> Self {
        Self(remote.server_pin, remote.generation)
    }
}

/// What each of `remotes` is called, the first of any that share a Pairing.
fn names_of(remotes: &[StoredRemote]) -> HashMap<PairingKey, String> {
    let mut names = HashMap::new();
    for stored in remotes {
        names
            .entry(PairingKey::of(stored))
            .or_insert_with(|| stored.remote.name.clone());
    }
    names
}

/// App activity for one pairing across all phone windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhonePacketDemand {
    Suspended,
    LowData,
    Listing,
    Viewing,
}

enum PacketInterest {
    Local(bool),
    Phone(PhonePacketDemand),
}

struct DemandFlags {
    foreground: bool,
    paired: bool,
    upgrades: bool,
}

/// A Remote this Server is removing, from asking it to withdraw until its
/// record has gone, however that ends. Keyed by [`PairingKey`] with a
/// reference count so overlapping removals or a replacement pairing cannot
/// interfere with each other.
struct Withdrawing<'a> {
    owner: &'a Redeemer,
    key: PairingKey,
}

impl<'a> Withdrawing<'a> {
    fn begin(owner: &'a Redeemer, remote: &StoredRemote) -> Self {
        let key = PairingKey::of(remote);
        let mut active = owner
            .withdrawing
            .lock()
            .expect("withdrawing Remote lock is not poisoned");
        let count = active.entry(key).or_default();
        *count += 1;
        if *count == 1 {
            drop(active);
            if let Some(client) = owner.client_of(&remote.remote.name)
                && client.pins(remote.server_pin, remote.generation)
            {
                client.cancel_relay_upgrade();
            }
            owner.packet_changes.send_replace(());
        }
        Self { owner, key }
    }
}

impl Drop for Withdrawing<'_> {
    fn drop(&mut self) {
        let mut active = self
            .owner
            .withdrawing
            .lock()
            .expect("withdrawing Remote lock is not poisoned");
        if let Some(count) = active.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                active.remove(&self.key);
                drop(active);
                // A cancelled removal may leave this exact pairing live.
                // Followers reread the record and current app policy.
                self.owner.packet_changes.send_replace(());
            }
        }
    }
}

/// How long a redeemer gives each part of reaching a Remote, and how it keeps
/// what it reached: its own, so whatever holds a redeemer — a Server or a
/// thin Client — sets them as it needs and a test injects milliseconds.
#[derive(Clone, Copy, Debug)]
pub struct RedeemerTimings {
    pub invite_review_ttl: tokio::time::Duration,
    /// How long a connection to a Serving Server may take to finish its TLS
    /// handshake, and then to begin HTTP/2, before it is dropped; and how
    /// long a Remote is given to first tell which Relays it Serves through.
    pub handshake_timeout: tokio::time::Duration,
    /// How long each new dial of a Serving Server tries its direct ways
    /// alone before starting its Relay ways beside them.
    pub direct_head_start: tokio::time::Duration,
    /// How long, at least, a Serving Server whose requests ride a joined
    /// stream goes between tries of its direct ways in the background.
    pub direct_retry_interval: tokio::time::Duration,
    /// How the redeemer makes sure the Serving Server on a connection still
    /// answers.
    pub keepalive: Keepalive,
    /// How long removing a Remote waits for that Remote to drop its Peer
    /// record.
    pub withdrawal_timeout: tokio::time::Duration,
    /// How often, at most, what Remotes tell of the Relays they Serve
    /// through is stored.
    pub told_relays_store_interval: tokio::time::Duration,
    /// Eligibility policy enforced for direct `SocketAddr` ways. Production
    /// defaults to [`DirectAddressPolicy::STANDARD`].
    pub direct_address_policy: DirectAddressPolicy,
}

impl Default for RedeemerTimings {
    fn default() -> Self {
        Self {
            invite_review_ttl: tokio::time::Duration::from_secs(
                shaman_protocol::INVITE_REVIEW_SECONDS,
            ),
            handshake_timeout: tokio::time::Duration::from_secs(10),
            direct_head_start: tokio::time::Duration::from_millis(250),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: Keepalive {
                interval: tokio::time::Duration::from_secs(15),
                timeout: tokio::time::Duration::from_secs(30),
            },
            withdrawal_timeout: tokio::time::Duration::from_secs(5),
            told_relays_store_interval: tokio::time::Duration::from_secs(5),
            direct_address_policy: DirectAddressPolicy::STANDARD,
        }
    }
}

/// How a redemption names its redeemer to the Serving Server, and what it
/// does with a Remote of that Server already paired.
#[derive(Clone, Debug, Default)]
pub struct Redemption {
    /// The name the redeemer gives itself as it commits: its machine's
    /// hostname where none is given. A thin Client gives the name its user
    /// chose for the device.
    pub peer_name: Option<String>,
    /// Whether the new Pairing replaces every Remote of the Invite's key,
    /// taking its name where it asks for it, rather than standing beside
    /// them: a thin Client holds one Remote for each Server.
    pub replacing: bool,
    /// Explicitly reviewed local network sharing choice for this pairing
    /// (`Some(true)` = owner reviewed and agreed to share, `Some(false)` =
    /// owner reviewed and declined sharing, `None` = unreviewed flow that
    /// stays private for fresh pairings and preserves existing local choice
    /// on retained re-pairing). Clamped to private whenever the serving server
    /// does not support network sharing (#1274, #1294).
    pub reviewed_network_sharing: Option<bool>,
    /// Whether the redeemer explicitly completed authenticated `Prepare` and
    /// reviewed proposed access and sharing choices before commit (#1292).
    pub network_sharing_reviewed: bool,
    /// Serving Server's `serving_share` observed during `Prepare`, echoed on
    /// `Commit` so mutual agreement confirms only if it did not change (#1292).
    pub acked_serving_share: Option<bool>,
}

/// Computes the persisted [`NetworkSharingState`] for a newly committed or
/// re-enrolled pairing, applying an explicitly reviewed choice only when the
/// serving server supports reviewed network sharing during pairing, and
/// preserving retained local choices unless explicitly changed (#1274, #1292,
/// #1294).
fn apply_redemption_sharing(
    base: Option<NetworkSharingState>,
    reviewed: Option<bool>,
    server_protocol_version: u32,
) -> NetworkSharingState {
    let supports_sharing = server_protocol_version >= NETWORK_SHARING_SINCE;
    let supports_review = server_protocol_version >= PAIRING_SHARING_REVIEW_SINCE;
    if !supports_sharing {
        let mut state = NetworkSharingState::default();
        state.mark_remote_supported(false);
        return state;
    }
    match base {
        Some(existing) => {
            // Retained identity: preserve existing local choice unless
            // explicitly changed in review. When the server lacks pairing-time
            // review support, never expand a previously private retained choice
            // from pairing defaults.
            let applied = match reviewed {
                Some(true) if !existing.local_share && !supports_review => None,
                other => other,
            };
            existing.for_reenrollment(applied)
        }
        None => {
            // Fresh pairing: only enable sharing when reviewed AND the server
            // supports pairing-time sharing review (#1274, #1292).
            if supports_review {
                NetworkSharingState::default().for_reenrollment(reviewed)
            } else {
                NetworkSharingState::default()
            }
        }
    }
}

/// Shared default Phase 1 Check connectivity concurrency limit for direct
/// attempts (Spec #1168 Phase 1, ADR-0119).
pub const DEFAULT_CHECK_MAX_CONCURRENT_DIRECT: usize = 4;

/// Shared default Phase 1 Check connectivity total deadline (Spec #1168 Phase 1).
pub const DEFAULT_CHECK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

struct CheckEvidence {
    at: std::time::Instant,
    outcomes: Vec<shaman_protocol::WayCheck>,
}

struct WayResults {
    standings: Vec<(Way, WayStanding)>,
    unreachable: Option<shaman_protocol::UnreachableReason>,
}

struct PendingCheck {
    // Dropping the entry invalidates the task even if HTTP callers remain.
    _cancel: tokio::sync::oneshot::Sender<()>,
    network: u64,
    ways: Vec<Way>,
    /// None yet, and none ever where the check is overtaken by a change.
    answer: tokio::sync::watch::Receiver<Option<Result<RemoteHealth, PairingFailure>>>,
}

/// How one way of a Remote stood when it was last asked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WayStanding {
    /// It answered as the Serving Server paired with.
    Answering,
    /// It was dialled and did not answer.
    NotAnswering,
    /// It answered TLS, but with a server identity pin other than the saved
    /// pairing's pin. This fails the attempt alone without revoking or
    /// replacing the saved pairing (ADR-0120, #1176).
    WrongPin,
    /// It is not dialled: a Relay way at a Relay this redeemer holds no
    /// entry for.
    NotDialled,
}

/// What a Server's offer to pair back attaches to its redeemer by (ADR-0066).
/// Each is told the redeemer it acts for, so whatever implements these holds
/// none. A thin Client offers nothing, so no redemption it makes asks to: it
/// attaches hooks only to hear that a Remote refused its key.
pub trait RedeemerHooks: Send + Sync {
    /// The offer to make the Serving Server whose full pin is `server_pin`, asked
    /// as a redemption that asks to make one begins, before anything is
    /// dialled; refused where none can be made.
    fn offer(
        &self,
        redeemer: &Redeemer,
        server_pin: Fingerprint,
        ways: &[Way],
    ) -> std::result::Result<StoredMadeOffer, PairingFailure>;

    /// The Pairing with `remote` stands by redeeming its Invite as this
    /// Server's user asked.
    fn redeemed(&self, redeemer: &Redeemer, remote: &Remote);

    /// The Remote `remote` told, over `client`, how the offer this Server made
    /// it stands — `None` where it holds none of this Server's.
    fn told(
        &self,
        redeemer: &Redeemer,
        remote: &StoredRemote,
        client: &StrongClient,
        offer: Option<ToldOffer>,
    );

    /// The Remote whose full pin is `pin` refused this Server's identity, proving
    /// its own: it ended the Pairing from its side.
    fn refused(&self, redeemer: &Redeemer, pin: Fingerprint);

    /// The Remote whose full pin is `pin` dropped this Server's Peer record as its
    /// user removed it here.
    fn withdrawn(&self, redeemer: &Redeemer, pin: Fingerprint);

    /// The record `remote` is gone, and its Pairing with it.
    fn forgotten(&self, redeemer: &Redeemer, remote: &StoredRemote);

    /// The Remotes' records changed and are stored.
    fn changed(&self, redeemer: &Redeemer);
}

/// Attempt-scoped outcome of probing a paired Remote: the wire [`RemoteHealth`]
/// together with whether a `Way::Wsl` attempt observed a wrong server pin so
/// WSL wake supervision can fail fast on a recreated distro without marking the
/// Pairing revoked and without tripping on stale non-WSL direct addresses.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteProbe {
    pub health: RemoteHealth,
    /// Whether a `Way::Wsl` attempt during this probe observed a valid identity
    /// whose full 32-byte pin differed from the paired Server's pinned key (and
    /// no eligible way succeeded).
    pub wrong_pin_on_wsl: bool,
}

impl RemoteProbe {
    /// A probe that reached the pinned Server (or has no WSL wrong-pin flag to
    /// attach).
    pub const fn answered(health: RemoteHealth) -> Self {
        Self {
            health,
            wrong_pin_on_wsl: false,
        }
    }
}

/// Outcome of handling a path or network change for a paired Remote
/// (Spec #1168 Phase 2, ADR-0121, #1187).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectionRecoveryOutcome {
    /// A surviving validated path on the same connection remains usable; no
    /// connection replacement, publisher fencing, or resubscription occurred.
    SameConnectionSurvived,
    /// The Remote exists and is active, but holds no live health-validated
    /// standing connection on a currently permitted way; callers must perform
    /// ordinary connection replacement rather than assuming survival.
    NoSurvivingConnection,
    /// An ordinary connection replacement proved a fresh connection (fresh
    /// pinned PQ mTLS 1.3 + compatible authenticated `GET /health` on that
    /// exact connection), fenced old publishers locally (including the pairing
    /// feed), retired old standing connections while keeping in-flight requests
    /// where started, and notified attached subscriptions to reopen.
    Replaced {
        epoch: u64,
        way: Way,
        health: Box<PairingHealth>,
    },
    /// The replacement attempt was fenced as superseded (identity epoch,
    /// network generation, pairing/client change, revocation, or disabled way)
    /// and its candidate connection was released cleanly.
    StaleSuperseded,
}

/// Outcome of concurrent survivor validation + alternative preparation with an
/// injectable promotion threshold (ADR-0123, Spec #1168 Phase 2, #1188).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectionCheckOrReplaceOutcome {
    /// A surviving connection answered compatible authenticated `GET /health`
    /// before promotion; any speculative alternative dial was cancelled and
    /// released, and any returned live grant was applied.
    Survived {
        checked: ConnectionsChecked,
        health: Option<Box<PairingHealth>>,
    },
    /// Either all surviving connections were confirmed failed (promoting
    /// immediately without waiting out `promote_after`) or `promote_after`
    /// elapsed without progress on the suspect path and a freshly verified
    /// replacement connection was fenced-promoted.
    Replaced {
        epoch: u64,
        way: Way,
        health: Box<PairingHealth>,
    },
    /// The recovery attempt was superseded by a newer network, identity, or
    /// pairing generation before promotion.
    StaleSuperseded,
}

/// What checking the connections a Remote is asked over found: how many
/// answered and are kept, how many stood silent and were given up, and how
/// many were still being made and were abandoned, each failing whatever
/// waited on it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ConnectionsChecked {
    pub answered: usize,
    pub given_up: usize,
    pub abandoned: usize,
}

/// The pinned-key PQ mTLS 1.3 config kept for one Remote, and the Pairing and
/// local identity fingerprint it was made for.
struct KeptTls {
    server_pin: Fingerprint,
    identity_pin: Fingerprint,
    generation: u64,
    tls: PinnedTls,
}

/// An offer to pair back as the Server that made it records it on the Remote
/// it was made to: plain data a redeemer stores and does not read, which the
/// offer to pair back reads and writes (ADR-0066).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StoredMadeOffer {
    pub id: Uuid,
    pub made_at: SessionTimestamp,
    /// Whether this Server's user withdrew it, for the Remote to hear of next.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withdrawn: bool,
    /// Independently chosen reverse grant for this pair-back offer (`None` for
    /// legacy/unreviewed offers, which default to `Operate.unreviewed_grant()`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<StatedGrant>,
    /// Independently chosen reverse local sharing preference (`None` for
    /// legacy/unreviewed offers, which stay private).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_sharing: Option<bool>,
    /// Whether the reverse choices were explicitly reviewed when the offer was
    /// made (`false` for legacy offers, keeping them private across upgrades).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reviewed: bool,
}

/// The redeeming side of Pairing: what redeems Invites, and owns the Remotes
/// they form, their records in `remotes.json` under its directory. Cloning
/// it shares the one redeemer.
#[derive(Clone)]
pub struct Redeemer {
    data_dir: PathBuf,
    protocol: PairingProtocol,
    identity: Arc<dyn Identity>,
    timings: RedeemerTimings,
    remotes: Arc<RwLock<Vec<StoredRemote>>>,
    /// What each Remote is called now, for a connection to be recorded under.
    /// Connections are recorded with `remotes` held, and by whoever holds a
    /// lock its holder waits on, so recording one never waits on `remotes`.
    /// Nothing else is locked while this is held.
    remote_names: Arc<StdMutex<HashMap<PairingKey, String>>>,
    /// Held by the one change to the records under way, from what it reads to
    /// what it leaves, and taken before any other lock here.
    changing: Arc<StdMutex<()>>,
    /// Moves on with every change to the Remotes paired — one paired,
    /// removed, or rolled back — so what follows a Remote under one Pairing
    /// hears at once that it may no longer stand.
    pairing_changes: Arc<watch::Sender<u64>>,
    /// Moves on each time what a Remote told of the Relays it Serves through
    /// changes its ways, or what it lets this Server do changes, so what shows
    /// either shows it anew.
    told_changes: Arc<watch::Sender<u64>>,
    /// Moves on each time a Remote says what this Server may do there, whether
    /// or not that changes what it last said.
    grants_said: Arc<watch::Sender<u64>>,
    /// How many times each Pairing has told its Grant over the live stream
    /// (`PAIRING_UPDATES_PATH`): a `/health` probe begun before a live update
    /// cannot overwrite what that stream told.
    grants_told: Arc<StdMutex<HashMap<PairingKey, u64>>>,
    /// Monotonic observation clock shared with every [`PairingHttpClient`] made
    /// by this redeemer, used to fence obsolete status writes.
    observations: Arc<AtomicU64>,
    /// Latest `(observation_seq, status)` recorded for each Pairing so delayed
    /// or obsolete responses from earlier requests cannot overwrite newer
    /// status observations.
    status_seq: Arc<StdMutex<HashMap<PairingKey, (u64, RemoteStatus)>>>,
    /// Moves on with every change to what the Remotes' records hold — one
    /// paired, renamed, removed, its Icon chosen, its status or its ways
    /// changed — so what lists them to a reader lists them anew.
    listing_changes: Arc<watch::Sender<u64>>,
    /// How many Pairings were made since the redeemer started: the last one
    /// made's generation.
    pairings_made: Arc<AtomicU64>,
    /// Moves on each time every Remote is forgotten, as a Server giving up
    /// its identity key forgets them: a redemption begun before then, under
    /// the key given up, keeps nothing of what it made.
    #[cfg(any(test, feature = "test-support"))]
    fail_confirmed_writes: Arc<std::sync::atomic::AtomicBool>,

    // Reverse enrolments may be overtaken by an explicit manual pairing.
    reverse_commits: Arc<StdMutex<HashSet<Uuid>>>,
    reviews: Arc<StdMutex<HashMap<Uuid, PrivateReview>>>,
    identity_epoch: Arc<AtomicU64>,
    /// Moves on with each meaningful network change (interface switch, VPN,
    /// wake, path transition) so stale callbacks and superseded update streams
    /// from an earlier network generation are fenced (Spec #1168, #507).
    network_generation: Arc<AtomicU64>,
    network_observations: crate::network_report::NetworkObservations,
    // The viewing task can probe a standby as soon as this generation is
    // published, before recovery starts polling its health request.
    network_change: Arc<StdMutex<Option<(u64, std::time::Instant)>>>,
    /// Monotonic per-pairing stream generation for staged `PairingUpdate`
    /// streams: once a newer stream opens for a pairing, delayed lines from an
    /// earlier stream cannot overwrite ways, suspension, grant, or discovery.
    update_stream_generations: Arc<StdMutex<HashMap<PairingKey, u64>>>,
    /// Per-pairing monotonic ordinary connection-replacement epoch watched by
    /// attached subscriptions (`PairingTransport`) so every subscription fences
    /// its old publisher locally before resubscribing on the replacement
    /// connection (Spec #1168, #1187).
    connection_changes: Arc<StdMutex<HashMap<PairingKey, watch::Sender<u64>>>>,
    /// Latest independent [`TransportSupport`] advertised per pairing over
    /// authenticated `PairingUpdate` snapshots (memory-only, separate from
    /// grants, cleared on removal/replacement/identity reset).
    latest_transport_support: Arc<StdMutex<HashMap<PairingKey, TransportSupport>>>,
    remote_clients: Arc<StdMutex<HashMap<String, Weak<PairingHttpClient>>>>,
    /// The pinned-key TLS each Remote is asked through, by the Remote's
    /// name, kept from one client to the next rather than built for each.
    remote_tls: Arc<StdMutex<HashMap<String, KeptTls>>>,
    /// Pairings for which `hooks.refused` has already fired so concurrent or
    /// repeated authenticated 401s on the same pairing never double-notify.
    revoked_notified: Arc<StdMutex<HashSet<PairingKey>>>,
    /// The Pairings this Server is removing: asked to withdraw, their records
    /// yet to go. What such a Remote refuses meanwhile is its having done as
    /// asked, and never its removing this Server.
    withdrawing: Arc<StdMutex<HashMap<PairingKey, usize>>>,
    /// What awaits each Remote's answer, by the Remote's name, for as long as
    /// anything does.
    awaiting: Arc<StdMutex<HashMap<String, Weak<Awaiting>>>>,
    /// How many requests may await one Remote's answer at once.
    awaited_at_once: usize,
    /// How many bytes the bodies of the requests awaiting one Remote's answer
    /// may hold between them.
    awaited_body_bytes: usize,
    /// Which proxy, if any, each direct way of a Remote is dialled through.
    direct_proxies: DirectProxies,
    /// Injectable OS hostname resolver for per-dial hostname resolution
    /// (defaults to [`OsHostResolver`], never caching DNS answers across dials).
    host_resolver: Arc<dyn HostResolver>,
    /// Injectable bounds for concurrent direct attempts, stagger, per-attempt
    /// timeout, and DNS lookup limits.
    direct_dial_limits: DirectDialLimits,
    /// Optional direct QUIC / HTTP/3 dialer (attached by default on shipping
    /// servers and thin clients; `None` in TCP-only compatibility tests).
    direct_quic_dialer: Arc<StdMutex<Option<Arc<dyn crate::DirectQuicDialer>>>>,
    /// Shared per-network and per-destination in-memory UDP suppression table
    /// (Spec #1168, ADR-0121, #1189).
    udp_suppression: Arc<crate::UdpSuppressionTable>,
    /// Whether what it carries to a Remote asks for its answer gzipped.
    asks_gzip: bool,
    /// The Relays a Relay way of a Remote is reached through, once given.
    relays: GivenRelays,
    /// Host-only Hyper-V / vsock transport used for `Way::Wsl` connections.
    wsl_transport: Arc<dyn WslTransport>,
    /// How what Remotes tell of the Relays they Serve through is stored.
    told: Arc<ToldStore>,
    /// Monotonic sequence counter for fencing staged discovery secret updates.
    discovery_update_seq: Arc<AtomicU64>,
    /// Private per-remote LAN discovery secrets persisted separately from
    /// `remotes.json` and independently from any serving discovery secret.
    discovery: Arc<StdMutex<RemoteDiscoveryStore>>,
    /// Memory-only interface-scoped cache of fresh matched LAN discovery
    /// candidates (never persisted to disk; evicted on wake, expiry, network,
    /// policy, or membership change).
    lan_discovery_cache: Arc<LanDiscoveryCache>,
    /// Strong references keeping freshly proven ephemeral LAN recovery clients
    /// alive (for `Closed` remotes recovered via `LanBrowser`) until wake,
    /// network/interface/policy change, removal, revocation, or shutdown.
    recovered_lan_clients: Arc<StdMutex<HashMap<PairingKey, StrongClient>>>,
    /// Moves on whenever a remote gains, rotates, or loses a discovery secret
    /// or its pairing membership changes so LAN browsers can start/stop
    /// immediately without polling.
    discovery_eligibility_changes: Arc<watch::Sender<u64>>,
    /// What the offer to pair back attaches by, where anything does.
    hooks: Arc<RwLock<Option<Arc<dyn RedeemerHooks>>>>,
    /// Shared Low Data Mode flag (ADR-0123): suppresses speculative direct
    /// upgrades and standby while allowing necessary recovery.
    low_data_mode: Arc<AtomicBool>,
    /// Shared background pause gate (ADR-0123): suppresses speculative
    /// upgrades, standby, HTTP/2 idle keepalive PINGs, and `Liveness` stall
    /// expiry while backgrounded without closing primary connections.
    backgrounded: Arc<crate::KeepalivePause>,
    /// Bounded memory-only redacted connectivity history (15 min TTL, 32 per
    /// remote, 512 total; ADR-0124, #1190, #1281). Cleared on removal or
    /// identity replacement.
    connectivity_history: Arc<StdMutex<shaman_protocol::ConnectivityHistory>>,
    /// Injectable monotonic millisecond clock used to stamp and expire
    /// connectivity history entries without exposing wall-clock dates or
    /// sleeping in tests (`#1281`).
    history_clock: Arc<StdMutex<Arc<dyn Fn() -> u64 + Send + Sync>>>,
    /// Monotonic timestamp of the latest explicit `Check connectivity`
    /// completion per pairing, expired automatically on network, pairing, or
    /// way changes (ADR-0124, #1190).
    checks: Arc<StdMutex<HashMap<PairingKey, PendingCheck>>>,
    completed_checks: Arc<StdMutex<HashMap<PairingKey, CheckEvidence>>>,
    /// Latest typed diagnostic reason observed per pairing (never raw error
    /// strings; ADR-0124, #1190).
    last_diagnostic_reason:
        Arc<StdMutex<HashMap<PairingKey, shaman_protocol::RemoteDiagnosticReason>>>,
    /// Moves on whenever a connectivity transition, check result, or
    /// connection replacement changes passive connectivity details so UI
    /// watchers refresh without polling (ADR-0124, #1190).
    connectivity_changes: Arc<watch::Sender<u64>>,
    apps: Arc<StdMutex<viewing::Apps>>,
    packet_changes: watch::Sender<()>,
}

#[derive(Clone, Copy)]
struct PromotionFence {
    key: PairingKey,
    identity_epoch: u64,
    network_generation: u64,
    browse_generation: u64,
}

impl Redeemer {
    /// The redeemer whose Remotes' records are under `data_dir`, speaking the
    /// Pairing protocol `protocol`, proving itself as `identity`.
    pub fn new(
        data_dir: &Path,
        protocol: PairingProtocol,
        identity: Arc<dyn Identity>,
        timings: RedeemerTimings,
    ) -> anyhow::Result<Self> {
        let mut remotes: Vec<StoredRemote> = read_records(&data_dir.join(REMOTES_FILE))?;
        for stored in &mut remotes {
            stored.sanitize_ways(timings.direct_address_policy);
        }
        let local_identity_pin = identity
            .fingerprint()
            .ok()
            .flatten()
            .and_then(|hex| Fingerprint::from_hex(&hex).ok());
        let committed_remotes: Vec<(String, PairingKey)> = remotes
            .iter()
            .filter(|stored| !stored.uncommitted && stored.remote.status != RemoteStatus::Revoked)
            .map(|stored| (stored.remote.name.clone(), PairingKey::of(stored)))
            .collect();
        let discovery =
            RemoteDiscoveryStore::load(data_dir, local_identity_pin, &committed_remotes);
        let mut direct_dial_limits = DirectDialLimits::default();
        direct_dial_limits.direct_attempt_timeout = direct_dial_limits
            .direct_attempt_timeout
            .min(timings.handshake_timeout);
        direct_dial_limits.address_attempt_stagger = direct_dial_limits
            .address_attempt_stagger
            .min(timings.direct_head_start);
        Ok(Self {
            data_dir: data_dir.to_path_buf(),
            protocol,
            identity,
            timings,
            remote_names: Arc::new(StdMutex::new(names_of(&remotes))),
            remotes: Arc::new(RwLock::new(remotes)),
            changing: Arc::default(),
            pairing_changes: Arc::new(watch::channel(0).0),
            told_changes: Arc::new(watch::channel(0).0),
            grants_said: Arc::new(watch::channel(0).0),
            grants_told: Arc::default(),
            observations: Arc::new(AtomicU64::new(0)),
            status_seq: Arc::default(),
            listing_changes: Arc::new(watch::channel(0).0),
            pairings_made: Arc::default(),
            reviews: Arc::default(),
            reverse_commits: Arc::default(),
            #[cfg(any(test, feature = "test-support"))]
            fail_confirmed_writes: Arc::default(),

            identity_epoch: Arc::default(),
            network_generation: Arc::default(),
            network_observations: Default::default(),
            network_change: Arc::default(),
            update_stream_generations: Arc::default(),
            connection_changes: Arc::default(),
            latest_transport_support: Arc::default(),
            remote_clients: Arc::default(),
            remote_tls: Arc::default(),
            revoked_notified: Arc::default(),
            withdrawing: Arc::default(),
            awaiting: Arc::default(),
            awaited_at_once: AWAITED_AT_ONCE,
            awaited_body_bytes: AWAITED_BODY_BYTES,
            direct_proxies: DirectProxies::from_environment(),
            host_resolver: Arc::new(OsHostResolver::default()),
            direct_dial_limits,
            direct_quic_dialer: Arc::new(StdMutex::new(None)),
            udp_suppression: Arc::new(crate::UdpSuppressionTable::default()),
            asks_gzip: true,
            relays: GivenRelays::default(),
            wsl_transport: platform_wsl_transport(),
            told: Arc::new(ToldStore::every(timings.told_relays_store_interval)),
            discovery_update_seq: Arc::new(AtomicU64::new(0)),
            discovery: Arc::new(StdMutex::new(discovery)),
            lan_discovery_cache: Arc::new(LanDiscoveryCache::new()),
            recovered_lan_clients: Arc::default(),
            discovery_eligibility_changes: Arc::new(watch::channel(0).0),
            hooks: Arc::default(),
            low_data_mode: Arc::default(),
            backgrounded: Arc::default(),
            connectivity_history: Arc::default(),
            history_clock: {
                let epoch = std::time::Instant::now();
                let default_clock: Arc<dyn Fn() -> u64 + Send + Sync> =
                    Arc::new(move || epoch.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
                Arc::new(StdMutex::new(default_clock))
            },
            checks: Arc::default(),
            completed_checks: Arc::default(),
            last_diagnostic_reason: Arc::default(),
            connectivity_changes: Arc::new(watch::channel(0).0),
            apps: Arc::default(),
            packet_changes: watch::Sender::new(()),
        })
    }

    /// Sets how many requests may await one Remote's answer at once, and how
    /// many bytes their bodies may hold between them.
    pub fn with_awaited(mut self, requests: usize, body_bytes: usize) -> Self {
        self.awaited_at_once = requests;
        self.awaited_body_bytes = body_bytes;
        self
    }

    /// Sets which proxy, if any, each direct way of a Remote is dialled
    /// through.
    pub fn with_direct_proxies(mut self, proxies: DirectProxies) -> Self {
        self.direct_proxies = proxies;
        self
    }

    /// Sets the [`HostResolver`] used for per-dial hostname resolution during
    /// staged direct retries (defaults to [`OsHostResolver`]).
    pub fn with_host_resolver(mut self, resolver: Arc<dyn HostResolver>) -> Self {
        self.host_resolver = resolver;
        self
    }

    /// Sets the [`DirectDialLimits`] used for bounded concurrent direct retries
    /// (defaults to [`DirectDialLimits::default`]).
    pub fn with_direct_dial_limits(mut self, limits: DirectDialLimits) -> Self {
        self.direct_dial_limits = limits;
        self
    }

    /// Attaches an optional direct QUIC / HTTP/3 dialer for release-candidate
    /// testing before general direct HTTP/3 activation (#1189, #1190).
    pub fn with_direct_quic_dialer(self, dialer: Arc<dyn crate::DirectQuicDialer>) -> Self {
        self.set_direct_quic_dialer(Some(dialer));
        self
    }

    /// Installs or clears the optional direct QUIC / HTTP/3 dialer on this
    /// redeemer and every active remote client sharing it.
    pub fn set_direct_quic_dialer(&self, dialer: Option<Arc<dyn crate::DirectQuicDialer>>) {
        *self
            .direct_quic_dialer
            .lock()
            .expect("direct QUIC dialer lock is not poisoned") = dialer;
    }

    /// Replaces the in-memory per-network / per-destination UDP suppression
    /// table (for tests injecting short suppression windows).
    pub fn with_udp_suppression(mut self, suppression: Arc<crate::UdpSuppressionTable>) -> Self {
        self.udp_suppression = suppression;
        self
    }

    /// Shared in-memory per-network / per-destination UDP suppression table.
    pub fn udp_suppression(&self) -> &Arc<crate::UdpSuppressionTable> {
        &self.udp_suppression
    }

    /// Replaces the memory-only [`LanDiscoveryCache`] (for tests injecting
    /// short candidate TTL bounds).
    pub fn with_lan_discovery_cache(mut self, cache: Arc<LanDiscoveryCache>) -> Self {
        self.lan_discovery_cache = cache;
        self
    }

    /// Shared memory-only interface-scoped LAN discovery candidate cache.
    pub fn lan_discovery_cache(&self) -> &Arc<LanDiscoveryCache> {
        &self.lan_discovery_cache
    }

    /// Subscribes to changes in paired-remote discovery eligibility (remote
    /// paired/removed/revoked or discovery secret learned/rotated/cleared).
    pub fn subscribe_discovery_eligibility(&self) -> watch::Receiver<u64> {
        self.discovery_eligibility_changes.subscribe()
    }

    fn note_discovery_eligibility_change(&self) {
        self.discovery_eligibility_changes
            .send_modify(|v| *v = v.wrapping_add(1));
    }

    /// Direct-address eligibility policy enforced by this redeemer.
    pub fn direct_address_policy(&self) -> DirectAddressPolicy {
        self.timings.direct_address_policy
    }

    /// Sets the [`WslTransport`] used to dial `Way::Wsl` connections.
    pub fn with_wsl_transport(mut self, transport: Arc<dyn WslTransport>) -> Self {
        self.wsl_transport = transport;
        self
    }

    /// The [`WslTransport`] used to dial `Way::Wsl` connections.
    pub fn wsl_transport(&self) -> &Arc<dyn WslTransport> {
        &self.wsl_transport
    }

    /// This redeemer as a Peer from before a Pairing was compressed, which
    /// asks for nothing of the kind and is answered plain: what a test
    /// stands such a Peer in with.
    #[cfg(any(test, feature = "test-support"))]
    pub fn asking_plain(mut self) -> Self {
        self.asks_gzip = false;
        self
    }

    /// Overrides the atomic file writer used for `remote-discovery-secrets.json`
    /// so tests can deterministically inject interrupted writes and disk errors.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_discovery_file_writer(&self, writer: crate::DiscoveryFileWriter) {
        self.discovery
            .lock()
            .expect("Remote discovery store lock is not poisoned")
            .set_file_writer(writer);
    }

    /// Current local identity epoch, incremented whenever every Remote is
    /// forgotten on identity replacement/reset.
    pub fn identity_epoch(&self) -> u64 {
        self.identity_epoch.load(Ordering::Acquire)
    }

    /// Enables or disables Low Data Mode (ADR-0123): suppresses speculative
    /// direct upgrades and standby while allowing necessary recovery.
    pub fn set_low_data_mode(&self, enabled: bool) {
        let prev = self.low_data_mode.swap(enabled, Ordering::AcqRel);
        if enabled && !prev {
            self.cancel_all_direct_retries();
        }
        if enabled != prev {
            self.packet_changes.send_replace(());
        }
    }

    /// Returns whether Low Data Mode is currently active.
    pub fn is_low_data_mode(&self) -> bool {
        self.low_data_mode.load(Ordering::Acquire)
    }

    /// Marks the app as backgrounded or foregrounded (ADR-0123): when
    /// backgrounded, cancels speculative direct upgrades and pauses HTTP/2
    /// idle keepalive PINGs and `Liveness` stall expiry without closing
    /// surviving primary connections.
    pub fn set_backgrounded(&self, backgrounded: bool) {
        let prev = self.backgrounded.set_paused(backgrounded);
        if backgrounded && !prev {
            self.cancel_all_direct_retries();
        }
        if backgrounded != prev {
            self.packet_changes.send_replace(());
        }
    }

    /// Returns whether the app is currently backgrounded.
    pub fn is_backgrounded(&self) -> bool {
        self.backgrounded.is_paused()
    }

    /// Returns whether standby backup preparation is permitted for Remote
    /// `name` under current ADR-0123 viewing, foreground, and Low Data Mode
    /// policy. The QUIC endpoint also requires a live direct connection.
    pub fn is_standby_eligible(&self, name: &str, actively_viewing: bool) -> bool {
        if !actively_viewing || self.is_backgrounded() || self.is_low_data_mode() {
            return false;
        }
        let Ok(remote) = self.stored_remote(name) else {
            return false;
        };
        if self.is_withdrawing(&remote) || remote.remote.status == RemoteStatus::Revoked {
            return false;
        }
        let relays = self.relays.get();
        remote.remote.ways.iter().any(|way| {
            matches!(way, Way::Relay(addr) if relays.as_ref().is_some_and(|r| r.packet_login(addr)))
        })
    }

    /// Reapply demand on policy changes and after installation, even when health was reported earlier.
    pub fn packet_changes(&self) -> watch::Receiver<()> {
        self.packet_changes.subscribe()
    }

    /// Report device facts to existing connections. An eligible byte fallback
    /// may try one packet upgrade. Never acquire a client or wake an idle remote.
    pub fn update_phone_demand(&self, name: &str, origin: &str, demand: PhonePacketDemand) {
        let (Some(client), Ok(remote)) = (self.client_of(name), self.stored_remote(name)) else {
            return;
        };
        if origin != remote.remote.fingerprint || !client.pins(remote.server_pin, remote.generation)
        {
            return;
        }
        self.apply_demand(&client, &remote, PacketInterest::Phone(demand));
    }

    fn demand_flags(&self, remote: &StoredRemote, interest: &PacketInterest) -> DemandFlags {
        let foreground = !matches!(
            interest,
            PacketInterest::Phone(PhonePacketDemand::Suspended)
        ) && !self.is_backgrounded();
        let requested = matches!(
            interest,
            PacketInterest::Local(true)
                | PacketInterest::Phone(PhonePacketDemand::Listing | PhonePacketDemand::Viewing)
        );
        // Withdrawal still needs the authenticated primary, even though
        // speculative work must stop before the peer answers.
        let paired = !matches!(
            self.current_pairing_status(remote),
            None | Some(RemoteStatus::Revoked)
        );
        let upgrades = foreground
            && requested
            && paired
            && !self.is_low_data_mode()
            && !self.is_withdrawing(remote);
        DemandFlags {
            foreground,
            paired,
            upgrades,
        }
    }

    fn direct_quic_upgrade_context(
        &self,
        remote: &StoredRemote,
    ) -> crate::client::DirectQuicUpgradeContext {
        crate::client::DirectQuicUpgradeContext {
            input: self.staged_dial_input_for(remote),
            resolver: Arc::clone(&self.host_resolver),
            limits: self.direct_dial_limits,
            on_upgraded: Some(self.connection_upgraded_hook(remote)),
        }
    }

    fn apply_demand(&self, client: &StrongClient, remote: &StoredRemote, interest: PacketInterest) {
        let flags = self.demand_flags(remote, &interest);
        let Some(ways) = self.relays.get() else {
            client.set_direct_quic_upgrade_demand(flags.foreground, flags.upgrades, || {
                self.direct_quic_upgrade_context(remote)
            });
            return;
        };
        let relay = if !flags.paired {
            None
        } else {
            remote.remote.ways.iter().find_map(|way| match way {
                Way::Relay(addr) if ways.packet_login(addr) => Some(addr.clone()),
                _ => None,
            })
        };
        client.set_packet_demand(
            crate::PacketDemand {
                relay,
                ways: ways.clone(),
                server: remote.server_pin,
                standby: if flags.upgrades
                    && matches!(interest, PacketInterest::Phone(PhonePacketDemand::Viewing))
                {
                    crate::RelayStandby::Proactive
                } else {
                    crate::RelayStandby::Disabled
                },
                upgrades: flags.upgrades,
                foreground: flags.foreground,
                network: self.network_generation(),
                observations: self.network_observations.clone(),
                changes: self.connectivity_changes.clone(),
            },
            || self.direct_quic_upgrade_context(remote),
            || self.connection_upgraded_hook(remote),
        );
    }

    /// Current network generation, incremented on meaningful network changes
    /// so stale callbacks and superseded update streams are fenced.
    pub fn network_generation(&self) -> u64 {
        self.network_generation.load(Ordering::Acquire)
    }

    fn advance_network_generation(&self) -> u64 {
        let mut change = self.network_change.lock().unwrap();
        let now = std::time::Instant::now();
        let next = self.network_generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.network_observations.network_changed(next);
        *change = Some((next, now));
        next
    }

    /// Records a partial interface change where at least one unrelated
    /// interface survived unchanged (`#1286`): runs the exact same transport
    /// recovery as [`Self::note_network_change`] (advancing
    /// `network_generation`, resetting UDP suppression, clearing standing LAN
    /// carriers, cancelling in-flight direct retries, expiring check results,
    /// and recording `PathChanged`) WITHOUT wiping unaffected interfaces in
    /// `lan_discovery_cache` (callers evict only removed/changed interfaces
    /// via [`Self::on_interface_removed`]).
    pub fn note_partial_interface_change(&self) -> u64 {
        let next = self.advance_network_generation();
        self.udp_suppression.on_network_change(next);
        self.clear_all_standing_lan_carriers();
        self.cancel_all_direct_retries();
        self.expire_check_results(None);
        for remote in self.list_remotes() {
            self.note_connectivity_transition(
                &remote.name,
                shaman_protocol::ConnectivityTransitionKind::PathChanged,
                None,
                shaman_protocol::RemoteDiagnosticReason::NetworkChanged,
            );
        }
        // Invalidate pre-roam check and unconfirmed backup validation evidence
        // even on partial interface loss (e.g. Wi-Fi lost while Ethernet stays
        // up) while keeping saved pairings and unaffected LAN interfaces (#1280).
        self.invalidate_active_client_evidence(std::time::Instant::now());
        next
    }

    fn invalidate_active_client_evidence(&self, now: std::time::Instant) {
        let active_clients: Vec<Arc<PairingHttpClient>> = {
            let clients = self
                .remote_clients
                .lock()
                .expect("remote_clients lock is not poisoned");
            clients.values().filter_map(Weak::upgrade).collect()
        };
        for client in active_clients {
            client.invalidate_route_evidence_at(now);
        }
        self.last_diagnostic_reason
            .lock()
            .expect("last diagnostic reason lock is not poisoned")
            .clear();
        self.connectivity_changes
            .send_modify(|seq| *seq = seq.wrapping_add(1));
    }

    /// Records a meaningful network change (Wi-Fi/cellular switch, VPN change,
    /// wake), advancing the network generation fence, cancelling in-flight
    /// background direct upgrade dials, evicting all memory-only LAN discovery
    /// candidates, clearing ephemeral standing LAN carriers for future
    /// requests, invalidating pre-roam check and backup validation evidence
    /// while preserving saved pairings and confirmed survivors, and returning
    /// the new network generation.
    pub fn note_network_change(&self) -> u64 {
        let next = self.note_partial_interface_change();
        let _ = self.lan_discovery_cache.on_network_change();
        next
    }

    /// Records a system wake event: advances the network generation fence,
    /// cancelling in-flight background direct upgrade dials, evicting all
    /// memory-only LAN discovery candidates (even if IP addresses stayed the
    /// same), clearing ephemeral standing LAN carriers, invalidating pre-wake
    /// check and backup validation evidence while preserving saved pairings
    /// and confirmed survivors, and bumping the browse generation to fence
    /// stale callbacks.
    pub fn note_system_wake(&self) -> (u64, u64) {
        let net_gen = self.advance_network_generation();
        self.udp_suppression.on_network_change(net_gen);
        let (browse_gen, _) = self.lan_discovery_cache.on_wake();
        self.clear_all_standing_lan_carriers();
        self.cancel_all_direct_retries();
        self.expire_check_results(None);
        // A same-address wake need not change scene or network availability,
        // but pre-wake route/backup evidence must be invalidated immediately.
        self.invalidate_active_client_evidence(std::time::Instant::now());
        (net_gen, browse_gen)
    }

    /// Returns the current monotonic millisecond timestamp for connectivity
    /// history (`#1281`).
    pub fn history_now_ms(&self) -> u64 {
        let clock = self
            .history_clock
            .lock()
            .expect("history_clock lock is not poisoned")
            .clone();
        clock()
    }

    /// Overrides the monotonic millisecond clock used for connectivity history
    /// so tests can verify 15-minute expiry deterministically without sleeping
    /// (`#1281`).
    pub fn set_history_clock(&self, clock: Arc<dyn Fn() -> u64 + Send + Sync>) {
        *self
            .history_clock
            .lock()
            .expect("history_clock lock is not poisoned") = clock;
    }

    /// Returns the shared bounded connectivity history store so incoming peer
    /// activity shares the same 512-event global cap and clearing lifecycle
    /// (`#1281`).
    pub fn shared_connectivity_history(
        &self,
    ) -> Arc<StdMutex<shaman_protocol::ConnectivityHistory>> {
        Arc::clone(&self.connectivity_history)
    }

    /// Returns a cloneable monotonic clock handle sharing this `Redeemer`'s
    /// injectable history clock (`#1281`).
    pub fn shared_history_clock(&self) -> Arc<dyn Fn() -> u64 + Send + Sync> {
        let slot = Arc::clone(&self.history_clock);
        Arc::new(move || {
            let clock = slot
                .lock()
                .expect("history_clock lock is not poisoned")
                .clone();
            clock()
        })
    }

    /// Subscribes to passive connectivity-detail changes (transport
    /// transitions, check completions/expirations, and connection
    /// replacements) so clients refresh connection details without polling.
    pub fn connectivity_changes(&self) -> watch::Receiver<u64> {
        self.connectivity_changes.subscribe()
    }

    /// Records one structured redacted connectivity event in memory (15 min
    /// TTL, 32/remote, 512 total; ADR-0124, #1190, #1281).
    pub fn note_connectivity_event(
        &self,
        remote_name: &str,
        event: shaman_protocol::ConnectivityHistoryEvent,
    ) {
        let transition = event.transition;
        let reason = event.reason;
        let now_ms = self.history_now_ms();
        self.connectivity_history
            .lock()
            .expect("connectivity history lock is not poisoned")
            .record_event(remote_name, event, now_ms);
        if let Ok(stored) = self.stored_remote(remote_name) {
            let mut reasons = self
                .last_diagnostic_reason
                .lock()
                .expect("last diagnostic reason lock is not poisoned");
            if reason != shaman_protocol::RemoteDiagnosticReason::None {
                reasons.insert(PairingKey::of(&stored), reason);
            } else if matches!(
                transition,
                shaman_protocol::ConnectivityTransitionKind::Connected
                    | shaman_protocol::ConnectivityTransitionKind::Recovered
            ) {
                reasons.remove(&PairingKey::of(&stored));
            }
        }
        self.connectivity_changes
            .send_modify(|seq| *seq = seq.wrapping_add(1));
    }

    /// Records one significant redacted connectivity transition in memory
    /// (15 min TTL, 32/remote, 512 total; ADR-0124, #1190).
    pub fn note_connectivity_transition(
        &self,
        remote_name: &str,
        transition: shaman_protocol::ConnectivityTransitionKind,
        path: Option<shaman_protocol::ServingPathKind>,
        reason: shaman_protocol::RemoteDiagnosticReason,
    ) {
        self.note_connectivity_event(
            remote_name,
            shaman_protocol::ConnectivityHistoryEvent::outgoing(transition)
                .with_path(path)
                .with_reason(reason),
        );
    }

    /// Records that an explicit `Check connectivity` completed for `remote_name`.
    pub fn note_explicit_check_completed(&self, remote_name: &str) {
        if let Ok(stored) = self.stored_remote(remote_name) {
            self.completed_checks
                .lock()
                .expect("last check timestamp lock is not poisoned")
                .insert(
                    PairingKey::of(&stored),
                    CheckEvidence {
                        at: std::time::Instant::now(),
                        outcomes: vec![],
                    },
                );
        }
        self.note_connectivity_transition(
            remote_name,
            shaman_protocol::ConnectivityTransitionKind::CheckCompleted,
            None,
            shaman_protocol::RemoteDiagnosticReason::None,
        );
    }

    /// Expires cached `Check connectivity` evidence for one remote (`Some`) or
    /// every remote (`None`) on network, pairing, or way changes (ADR-0124).
    pub fn expire_check_results(&self, remote_name: Option<&str>) {
        let key = match remote_name {
            Some(name) => match self.stored_remote(name) {
                Ok(stored) => Some(PairingKey::of(&stored)),
                Err(_) => return,
            },
            None => None,
        };
        let mut pending = self.checks.lock().unwrap();
        let mut completed = self.completed_checks.lock().unwrap();
        if let Some(key) = key {
            pending.remove(&key);
            completed.remove(&key);
        } else {
            pending.clear();
            completed.clear();
        }
    }

    /// Passively reads current connectivity observations, overlapping
    /// connections, attempts in progress, check age, UDP suppression status,
    /// and bounded redacted history for `remote_name` (ADR-0124, #1190).
    /// Performs zero network I/O.
    pub fn connectivity_snapshot(
        &self,
        remote_name: &str,
    ) -> shaman_protocol::RemoteConnectivitySnapshot {
        let stored = self.stored_remote(remote_name).ok();
        let client = self
            .remote_clients
            .lock()
            .expect("remote_clients lock is not poisoned")
            .get(remote_name)
            .and_then(|weak| weak.upgrade());
        let connections = client
            .as_ref()
            .map(|c| c.active_connections())
            .unwrap_or_default();
        let selected_work_path = connections
            .iter()
            .find(|c| c.carrying_selected_work)
            .map(|c| c.path);
        let attempts = client
            .as_ref()
            .map(|c| c.active_attempts())
            .unwrap_or_default();
        let net_gen = self.network_generation.load(Ordering::Acquire);
        let udp_suppressed = stored.as_ref().is_some_and(|s| {
            self.udp_suppression.is_any_suppressed_for(
                net_gen,
                s.server_pin,
                tokio::time::Instant::now(),
            )
        });
        let (last_check_age_ms, way_checks) = stored
            .as_ref()
            .and_then(|s| {
                self.completed_checks
                    .lock()
                    .expect("last check timestamp lock is not poisoned")
                    .get(&PairingKey::of(s))
                    .map(|e| {
                        (
                            Some(e.at.elapsed().as_millis().min(u128::from(u64::MAX)) as u64),
                            e.outcomes.clone(),
                        )
                    })
            })
            .unwrap_or_default();
        let stored_reason = stored.as_ref().and_then(|s| {
            self.last_diagnostic_reason
                .lock()
                .expect("last diagnostic reason lock is not poisoned")
                .get(&PairingKey::of(s))
                .copied()
        });
        let listener_closed = stored.as_ref().is_some_and(|s| {
            s.direct_ways.is_suspended()
                && !matches!(
                    selected_work_path,
                    Some(
                        shaman_protocol::ServingPathKind::DirectQuic
                            | shaman_protocol::ServingPathKind::DirectTcp
                            | shaman_protocol::ServingPathKind::DirectWsl
                    )
                )
        });
        let diagnostic_reason = if udp_suppressed {
            Some(shaman_protocol::RemoteDiagnosticReason::UdpDidNotAnswer)
        } else if listener_closed {
            Some(shaman_protocol::RemoteDiagnosticReason::ListenerClosed)
        } else {
            stored_reason
        };
        let now_ms = self.history_now_ms();
        let (history, redacted_history_copy) = {
            let mut guard = self
                .connectivity_history
                .lock()
                .expect("connectivity history lock is not poisoned");
            let entries = guard.entries_for_remote(remote_name, now_ms);
            let copy =
                shaman_protocol::RemoteConnectivitySnapshot::format_redacted_history_copy(&entries);
            (entries, copy)
        };
        shaman_protocol::RemoteConnectivitySnapshot {
            remote: remote_name.to_owned(),
            selected_work_path,
            connections,
            validated_backup: client
                .as_ref()
                .is_some_and(|c| c.has_validated_backup())
                .then_some(shaman_protocol::ServingPathKind::RelayQuic),
            attempts,
            last_check_age_ms,
            way_checks,
            udp_suppressed,
            diagnostic_reason,
            network_report: stored
                .as_ref()
                .map(|remote| self.network_observations.snapshot(remote.server_pin))
                .filter(|report| *report != Default::default()),
            history,
            redacted_history_copy,
        }
    }

    /// Passively reads connectivity snapshots for every paired Remote.
    pub fn all_connectivity_snapshots(&self) -> Vec<shaman_protocol::RemoteConnectivitySnapshot> {
        let names: Vec<String> = self
            .list_remotes()
            .into_iter()
            .map(|remote| remote.name)
            .collect();
        names
            .into_iter()
            .map(|name| self.connectivity_snapshot(&name))
            .collect()
    }

    /// Passively reads a coherent snapshot of this observer's accepted, current
    /// per-interface local discovery groups without initiating discovery,
    /// prompts, probes, or dials (`#1286`).
    pub fn local_discovery_snapshot(&self) -> shaman_protocol::LocalDiscoverySnapshot {
        self.local_discovery_snapshot_at(tokio::time::Instant::now())
    }

    /// Like [`Self::local_discovery_snapshot`], using an explicit timestamp for
    /// deterministic expiry and age tests.
    pub fn local_discovery_snapshot_at(
        &self,
        now: tokio::time::Instant,
    ) -> shaman_protocol::LocalDiscoverySnapshot {
        self.lan_discovery_cache
            .snapshot_at(&self.direct_proxies, now)
    }

    /// Records OS local-network permission denial separately from user policy
    /// so wake/network-change retries can recover automatically when permission
    /// is granted (`#1286`).
    pub fn set_lan_discovery_os_permission_denied(&self, denied: bool) -> (u64, usize) {
        let result = self.lan_discovery_cache.set_os_permission_denied(denied);
        if denied {
            self.clear_all_standing_lan_carriers();
        }
        result
    }

    /// Passively reads all currently live outgoing authenticated connections
    /// across every paired Remote (standing and draining alike, until actual
    /// closure) without initiating any network I/O or prolonging any carrier
    /// (`#1278`).
    pub fn live_outgoing_connections(&self) -> Vec<shaman_protocol::LiveConnectionRecord> {
        self.live_outgoing_connections_at(std::time::Instant::now())
    }

    /// Like [`Self::live_outgoing_connections`], also returning each live
    /// connection's current actual remote socket address for local passive
    /// Tailscale correlation (`#1288`).
    pub fn live_outgoing_connections_with_sockets(
        &self,
    ) -> Vec<shaman_protocol::LiveConnectionWithSocket> {
        self.live_outgoing_connections_with_sockets_at(std::time::Instant::now())
    }

    /// Like [`Self::live_outgoing_connections`], using an explicit timestamp
    /// for deterministic injected-clock tests (`#1280`).
    pub fn live_outgoing_connections_at(
        &self,
        now: std::time::Instant,
    ) -> Vec<shaman_protocol::LiveConnectionRecord> {
        self.live_outgoing_connections_with_sockets_at(now)
            .into_iter()
            .map(|entry| entry.record)
            .collect()
    }

    pub fn live_outgoing_connections_with_sockets_at(
        &self,
        now: std::time::Instant,
    ) -> Vec<shaman_protocol::LiveConnectionWithSocket> {
        let active_clients: Vec<(String, Arc<PairingHttpClient>)> = {
            let clients = self
                .remote_clients
                .lock()
                .expect("remote_clients lock is not poisoned");
            clients
                .iter()
                .filter_map(|(name, weak)| weak.upgrade().map(|c| (name.clone(), c)))
                .collect()
        };
        let mut records = Vec::new();
        for (name, client) in active_clients {
            records.extend(client.live_connection_records_with_sockets_at(&name, now));
        }
        records.sort_by(|a, b| a.record.connection_id.cmp(&b.record.connection_id));
        records
    }

    /// Returns an already-open standing carrier to `server_pin`, if any exists,
    /// without dialling, probing, starting recovery, or prolonging the carrier
    /// (`#1295`).
    fn existing_carrier_for_pin(&self, server_pin: Fingerprint) -> Option<Carrier> {
        let clients: Vec<Arc<PairingHttpClient>> = {
            let guard = self
                .remote_clients
                .lock()
                .expect("remote_clients lock is not poisoned");
            guard
                .values()
                .filter_map(Weak::upgrade)
                .filter(|client| client.tls.expected_pin() == server_pin)
                .collect()
        };
        clients
            .into_iter()
            .find_map(|client| client.existing_standing_carrier())
    }

    /// Fetches a single filtered [`NetworkTopologySnapshot`] from `server_pin`
    /// strictly over an already-open standing carrier (never dials, probes, or
    /// sets packet demand; `#1295`).
    pub async fn fetch_existing_network_topology(
        &self,
        server_pin: Fingerprint,
    ) -> ExistingTopologyFetch {
        let Some(carrier) = self.existing_carrier_for_pin(server_pin) else {
            return ExistingTopologyFetch::NoExistingConnection;
        };
        let mut request = match Request::get(format!("{PEER_API_PREFIX}{NETWORK_TOPOLOGY_PATH}"))
            .body(RequestBody::new(Bytes::new()))
        {
            Ok(req) => req,
            Err(_) => return ExistingTopologyFetch::Unavailable,
        };
        request.headers_mut().extend(self.protocol.stated());
        let response =
            match tokio::time::timeout(self.timings.handshake_timeout, carrier.send(request)).await
            {
                Ok(Ok(response)) => response,
                _ => return ExistingTopologyFetch::Unavailable,
            };
        match classify_topology_status(&response, self.protocol) {
            TopologyStatus::Ok => {}
            TopologyStatus::AccessRestricted => return ExistingTopologyFetch::AccessRestricted,
            TopologyStatus::ReporterNeedsUpdate => {
                return ExistingTopologyFetch::ReporterNeedsUpdate;
            }
            TopologyStatus::LocalNeedsUpdate => return ExistingTopologyFetch::LocalNeedsUpdate,
            TopologyStatus::Unavailable => return ExistingTopologyFetch::Unavailable,
        }
        let Ok(collected) = Limited::new(response.into_body(), PAIRING_ANSWER_BUDGET)
            .collect()
            .await
        else {
            return ExistingTopologyFetch::Unavailable;
        };
        match serde_json::from_slice::<NetworkTopologySnapshot>(&collected.to_bytes()) {
            Ok(snapshot) => ExistingTopologyFetch::Snapshot(snapshot),
            Err(_) => ExistingTopologyFetch::Unavailable,
        }
    }

    /// Opens a live SSE subscription to `GET /v1/network/topology/events` on
    /// `server_pin` strictly over an already-open standing carrier (never
    /// dials, probes, or sets packet demand; `#1295`).
    pub async fn open_existing_network_topology_events(
        &self,
        server_pin: Fingerprint,
    ) -> ExistingTopologyStreamOpen {
        let Some(carrier) = self.existing_carrier_for_pin(server_pin) else {
            return ExistingTopologyStreamOpen::NoExistingConnection;
        };
        let mut request =
            match Request::get(format!("{PEER_API_PREFIX}{NETWORK_TOPOLOGY_EVENTS_PATH}"))
                .header(http::header::ACCEPT, "text/event-stream")
                .body(RequestBody::new(Bytes::new()))
            {
                Ok(req) => req,
                Err(_) => return ExistingTopologyStreamOpen::Unavailable,
            };
        request.headers_mut().extend(self.protocol.stated());
        let connection_id = carrier.observation.connection_id();
        let response =
            match tokio::time::timeout(self.timings.handshake_timeout, carrier.send(request)).await
            {
                Ok(Ok(response)) => response,
                _ => return ExistingTopologyStreamOpen::Unavailable,
            };
        let reporter_protocol_version = stated_version(response.headers());
        match classify_topology_status(&response, self.protocol) {
            TopologyStatus::Ok => {
                ExistingTopologyStreamOpen::Stream(NetworkTopologyEventStream::new(
                    connection_id,
                    reporter_protocol_version,
                    response.into_body(),
                ))
            }
            TopologyStatus::AccessRestricted => ExistingTopologyStreamOpen::AccessRestricted,
            TopologyStatus::ReporterNeedsUpdate => ExistingTopologyStreamOpen::ReporterNeedsUpdate,
            TopologyStatus::LocalNeedsUpdate => ExistingTopologyStreamOpen::LocalNeedsUpdate,
            TopologyStatus::Unavailable => ExistingTopologyStreamOpen::Unavailable,
        }
    }

    /// Fetches on-demand identifying network details for one already-disclosed
    /// live connection via a temporary viewer/subscription/connection-scoped
    /// opaque reference (`POST /v1/network/topology/connection-details`)
    /// strictly over an already-open standing carrier (never dials, probes, or
    /// sets packet demand; `#1298`).
    pub async fn fetch_existing_network_topology_connection_details(
        &self,
        server_pin: Fingerprint,
        detail_ref: String,
    ) -> ExistingTopologyDetailFetch {
        let Some(carrier) = self.existing_carrier_for_pin(server_pin) else {
            return ExistingTopologyDetailFetch::NoExistingConnection;
        };
        let Ok(body) = serde_json::to_vec(&DisclosedConnectionDetailRequest { detail_ref }) else {
            return ExistingTopologyDetailFetch::Unavailable;
        };
        let mut request = match Request::post(format!(
            "{PEER_API_PREFIX}{NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH}"
        ))
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(RequestBody::new(Bytes::from(body)))
        {
            Ok(req) => req,
            Err(_) => return ExistingTopologyDetailFetch::Unavailable,
        };
        request.headers_mut().extend(self.protocol.stated());
        let response =
            match tokio::time::timeout(self.timings.handshake_timeout, carrier.send(request)).await
            {
                Ok(Ok(response)) => response,
                _ => return ExistingTopologyDetailFetch::Unavailable,
            };
        if response.status() == StatusCode::GONE {
            return ExistingTopologyDetailFetch::ReferenceExpired;
        }
        match classify_topology_status(&response, self.protocol) {
            TopologyStatus::Ok => {}
            TopologyStatus::AccessRestricted => {
                return ExistingTopologyDetailFetch::AccessRestricted;
            }
            TopologyStatus::ReporterNeedsUpdate => {
                return ExistingTopologyDetailFetch::ReporterNeedsUpdate;
            }
            TopologyStatus::LocalNeedsUpdate => {
                return ExistingTopologyDetailFetch::LocalNeedsUpdate;
            }
            TopologyStatus::Unavailable => return ExistingTopologyDetailFetch::Unavailable,
        }
        let Ok(collected) = Limited::new(response.into_body(), PAIRING_ANSWER_BUDGET)
            .collect()
            .await
        else {
            return ExistingTopologyDetailFetch::Unavailable;
        };
        match serde_json::from_slice::<DisclosedConnectionDetail>(&collected.to_bytes()) {
            Ok(detail) => ExistingTopologyDetailFetch::Detail(Box::new(detail)),
            Err(_) => ExistingTopologyDetailFetch::Unavailable,
        }
    }
    /// Enables or disables LAN discovery policy (evicting all cached candidates
    /// and bumping `browse_generation` on change).
    pub fn set_lan_discovery_policy_enabled(&self, enabled: bool) -> (u64, usize) {
        let result = self.lan_discovery_cache.set_policy_enabled(enabled);
        if !enabled {
            self.clear_all_standing_lan_carriers();
        }
        self.note_discovery_eligibility_change();
        result
    }

    /// Records a proxy or local-network policy change, evicting all cached LAN
    /// discovery candidates, clearing ephemeral standing LAN carriers, and
    /// bumping `browse_generation`.
    pub fn note_lan_discovery_policy_change(&self) -> (u64, usize) {
        self.clear_all_standing_lan_carriers();
        self.lan_discovery_cache.on_policy_change()
    }

    /// Records that local network interface `interface_index` disappeared or
    /// went down: evicts cached LAN candidates learned on that interface and
    /// clears any ephemeral standing LAN carrier bound to that interface.
    pub fn on_interface_removed(&self, interface_index: u32) -> usize {
        self.recovered_lan_clients
            .lock()
            .expect("recovered LAN clients lock is not poisoned")
            .retain(|_, client| {
                client.clear_standing_lan_for_interface(interface_index);
                client.standing_lan_direct().is_some()
            });
        let clients: Vec<StrongClient> = self
            .remote_clients
            .lock()
            .expect("Remote client lock is not poisoned")
            .values()
            .filter_map(Weak::upgrade)
            .collect();
        for client in clients {
            client.clear_standing_lan_for_interface(interface_index);
        }
        self.lan_discovery_cache
            .on_interface_removed(interface_index)
    }

    fn clear_all_standing_lan_carriers(&self) {
        self.recovered_lan_clients
            .lock()
            .expect("recovered LAN clients lock is not poisoned")
            .clear();
        let clients: Vec<StrongClient> = self
            .remote_clients
            .lock()
            .expect("Remote client lock is not poisoned")
            .values()
            .filter_map(Weak::upgrade)
            .collect();
        for client in clients {
            client.clear_standing_lan();
        }
    }

    fn cancel_all_direct_retries(&self) {
        let clients: Vec<StrongClient> = self
            .remote_clients
            .lock()
            .expect("Remote client lock is not poisoned")
            .values()
            .filter_map(Weak::upgrade)
            .collect();
        for client in clients {
            client.cancel_relay_upgrade();
            client.cancel_direct_retry(false);
        }
    }

    /// Latest independent [`TransportSupport`] learned for committed Remote
    /// `remote_name` over authenticated `PairingUpdate` snapshots (default empty
    /// when unknown; completely separate from grants).
    pub fn transport_support_for(&self, remote_name: &str) -> TransportSupport {
        let Some(remote) = self
            .remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .find(|stored| !stored.uncommitted && stored.remote.name == remote_name)
            .cloned()
        else {
            return TransportSupport::empty();
        };
        self.latest_transport_support
            .lock()
            .expect("transport support lock is not poisoned")
            .get(&PairingKey::of(&remote))
            .cloned()
            .unwrap_or_default()
    }

    /// Whether network direct ways (including manual ways) for `remote_name`
    /// are currently suspended due to an authenticated `Closed` listener
    /// update. Only a fresh LAN discovery match may trigger a bounded probe
    /// until an authenticated update confirms reopening (ADR-0119, ADR-0120).
    pub fn is_direct_suspended(&self, remote_name: &str) -> bool {
        self.remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .find(|stored| !stored.uncommitted && stored.remote.name == remote_name)
            .is_some_and(StoredRemote::direct_ways_suspended)
    }

    /// Returns whether the committed Remote `remote_name` is currently
    /// marked [`RemoteStatus::Unavailable`].
    pub fn is_remote_unavailable(&self, remote_name: &str) -> bool {
        self.remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .find(|stored| !stored.uncommitted && stored.remote.name == remote_name)
            .is_some_and(|stored| stored.remote.status == RemoteStatus::Unavailable)
    }

    /// Opens or reuses the pinned [`PairingHttpClient`] for `remote`, exposed
    /// for staged Phase 1 update-stream consumers and integration tests.
    pub async fn staged_pairing_client(
        &self,
        remote: &StoredRemote,
    ) -> std::result::Result<Arc<PairingHttpClient>, PairingFailure> {
        self.pairing_client(remote).await
    }

    /// Allocates a new monotonic stream generation and captures the full
    /// seven-axis [`PairingUpdateFence`] (client, pin, identity, pairing,
    /// network, grant, and stream generation) for a staged `PairingUpdate`
    /// stream on `(remote, client)`.
    ///
    /// Returns `None` if `remote` is no longer standing under `client` or is
    /// currently withdrawing / revoked.
    pub fn begin_update_stream(
        &self,
        remote: &StoredRemote,
        client: &Arc<PairingHttpClient>,
    ) -> Option<PairingUpdateFence> {
        let _changing = self.changing();
        let identity_epoch = self.identity_epoch.load(Ordering::Acquire);
        let network_generation = self.network_generation.load(Ordering::Acquire);
        let key = PairingKey::of(remote);
        if self
            .withdrawing
            .lock()
            .expect("withdrawing Remote lock is not poisoned")
            .contains_key(&key)
        {
            return None;
        }
        let clients = self
            .remote_clients
            .lock()
            .expect("Remote client lock is not poisoned");
        let remotes = self
            .remotes
            .read()
            .expect("Remote record lock is not poisoned");
        let weak_client = Arc::downgrade(client);
        let mut followed = remote.clone();
        let index = renamed_followed_at(&clients, &remotes, &mut followed, &weak_client)?;
        let stored = &remotes[index];
        if stored.uncommitted || stored.remote.status == RemoteStatus::Revoked {
            return None;
        }
        let grant_generation = self
            .grants_told
            .lock()
            .expect("Grant told epoch lock is not poisoned")
            .get(&key)
            .copied()
            .unwrap_or(0);
        let stream_generation = {
            let mut gens = self
                .update_stream_generations
                .lock()
                .expect("update stream generation lock is not poisoned");
            let entry = gens.entry(key).or_default();
            *entry = entry.wrapping_add(1);
            if *entry == 0 {
                *entry = 1;
            }
            *entry
        };
        Some(PairingUpdateFence {
            client: weak_client,
            server_pin: stored.server_pin,
            identity_epoch,
            pairing_generation: stored.generation,
            network_generation,
            grant_generation,
            stream_generation,
        })
    }

    /// Validates and applies an authenticated [`PairingUpdate`] to
    /// `followed`, fencing every mutation by client, pin, identity, pairing,
    /// network, grant, and stream generation (Spec #1168, ADR-0119, #507).
    ///
    /// Preserves:
    /// - original automatic vs manual IP and configured vs invite-only hostname
    ///   provenance (migrating unmarked legacy IPs as automatic until replaced),
    /// - surviving success order (pruning withdrawn successes, appending new
    ///   ways deterministically),
    /// - WSL ways and relay reconciliation (without touching relay logins),
    /// - suspended manual direct ways when `direct` is `Closed`,
    /// - trust and pairing intact even when all ways are lost,
    /// - equal-final grant edit notifications (`grants_said`),
    /// - independent [`TransportSupport`] (separate from grants),
    /// - private LAN discovery secret via [`RemoteDiscoveryStore`],
    /// - one coalesced bounded active direct retry on changed offers during
    ///   active Relay use (never probing idle remotes).
    pub fn apply_staged_pairing_update(
        &self,
        followed: &mut StoredRemote,
        fence: &mut PairingUpdateFence,
        update: &PairingUpdate,
        spoken: u32,
    ) -> PairingUpdateApplyOutcome {
        if validate_pairing_update(update).is_err() {
            return PairingUpdateApplyOutcome::RejectedInvalidUpdate;
        }

        let _changing = self.changing();
        if self.identity_epoch.load(Ordering::Acquire) != fence.identity_epoch {
            return PairingUpdateApplyOutcome::RejectedStaleIdentity;
        }
        if self.network_generation.load(Ordering::Acquire) != fence.network_generation {
            return PairingUpdateApplyOutcome::RejectedStaleNetwork;
        }
        if followed.server_pin != fence.server_pin
            || followed.generation != fence.pairing_generation
        {
            return PairingUpdateApplyOutcome::RejectedStalePairing;
        }

        let key = PairingKey(fence.server_pin, fence.pairing_generation);
        if self
            .withdrawing
            .lock()
            .expect("withdrawing Remote lock is not poisoned")
            .contains_key(&key)
        {
            return PairingUpdateApplyOutcome::RejectedWithdrawing;
        }

        let clients = self
            .remote_clients
            .lock()
            .expect("Remote client lock is not poisoned");
        let mut remotes = self
            .remotes
            .write()
            .expect("Remote record lock is not poisoned");

        // Locate by (server_pin, pairing_generation) so a rename keeps the
        // pairing live under its new name without resurrecting the old name.
        let Some(index) = remotes.iter().position(|stored| {
            !stored.uncommitted
                && stored.server_pin == fence.server_pin
                && stored.generation == fence.pairing_generation
        }) else {
            return PairingUpdateApplyOutcome::RejectedStalePairing;
        };
        remotes[index]
            .remote
            .name
            .clone_into(&mut followed.remote.name);

        // Verify the client fence against the current (possibly renamed) name.
        let client_valid = clients.get(&followed.remote.name).is_some_and(|current| {
            Weak::ptr_eq(current, &fence.client)
                && current
                    .upgrade()
                    .is_some_and(|strong| strong.pins(fence.server_pin, fence.pairing_generation))
        });
        if !client_valid {
            return PairingUpdateApplyOutcome::RejectedStaleClient;
        }

        if remotes[index].remote.status == RemoteStatus::Revoked {
            return PairingUpdateApplyOutcome::RejectedRevoked;
        }

        // Verify stream generation fence: a newer stream supersedes older ones.
        let latest_stream = self
            .update_stream_generations
            .lock()
            .expect("update stream generation lock is not poisoned")
            .get(&key)
            .copied()
            .unwrap_or(0);
        if fence.stream_generation == 0 || fence.stream_generation < latest_stream {
            return PairingUpdateApplyOutcome::RejectedStaleStream;
        }

        // Verify grant generation fence: an older update cannot clobber a newer
        // grant epoch already recorded for this pairing.
        let current_grant_epoch = self
            .grants_told
            .lock()
            .expect("Grant told epoch lock is not poisoned")
            .get(&key)
            .copied()
            .unwrap_or(0);
        if fence.grant_generation < current_grant_epoch {
            return PairingUpdateApplyOutcome::RejectedStaleGrant;
        }

        let policy = self.timings.direct_address_policy;
        let stored = &mut remotes[index];
        let before_remote = stored.remote.clone();
        let before_direct = stored.direct_ways.clone();
        let before_answered = stored.answered.clone();
        let before_direct_candidates: HashSet<DirectEndpointKey> = stored
            .staged_dialling_order(policy)
            .into_iter()
            .filter_map(|way| match way {
                StagedWay::Direct(direct) => Some(direct.key()),
                StagedWay::Wsl { .. } | StagedWay::Relay(_) => None,
            })
            .collect();

        stored.direct_ways.apply_offer(
            &update.direct,
            &before_remote.ways,
            &before_answered,
            policy,
        );

        // Reconcile projected floor-147 `remote.ways`: active (non-suspended)
        // direct IPs + preserved WSL ways + reconciled Relay ways.
        let active_direct_ips: Vec<Way> = stored
            .direct_ways
            .active_direct_socket_addrs(&before_remote.ways, policy)
            .into_iter()
            .map(Way::Direct)
            .collect();
        let wsl_ways: Vec<Way> = before_remote
            .ways
            .iter()
            .filter(|way| matches!(way, Way::Wsl { .. }))
            .cloned()
            .collect();
        let told_relays: Vec<Way> = update.relays.iter().cloned().map(Way::Relay).collect();
        let mut reconciled_relays: Vec<Way> = before_remote
            .ways
            .iter()
            .filter(|way| matches!(way, Way::Relay(_)) && told_relays.contains(way))
            .cloned()
            .collect();
        for relay in told_relays {
            if !reconciled_relays.contains(&relay) {
                reconciled_relays.push(relay);
            }
        }

        let active_direct_hostnames = stored
            .direct_ways
            .active_direct_hostnames(&before_remote.ways);

        let mut new_ways = Vec::with_capacity(
            active_direct_ips.len()
                + active_direct_hostnames.len()
                + wsl_ways.len()
                + reconciled_relays.len(),
        );
        new_ways.extend(active_direct_ips);
        new_ways.extend(active_direct_hostnames);
        new_ways.extend(wsl_ways);
        new_ways.extend(reconciled_relays);
        stored.remote.ways = new_ways;

        // Prune withdrawn ways from `answered` while restoring surviving direct
        // IP and hostname success order from `direct_ways.answered_direct` (for
        // example when manual ways unsuspend after listener Close -> Open).
        let mut new_answered = Vec::new();
        for way in &stored.answered {
            if stored.remote.ways.contains(way) && !new_answered.contains(way) {
                new_answered.push(way.clone());
            }
        }
        if !stored.direct_ways.is_suspended() {
            for direct_key in &stored.direct_ways.answered_direct {
                let way = match direct_key {
                    DirectEndpointKey::Ip(ip_key) => Way::Direct(ip_key.tcp_socket_addr()),
                    DirectEndpointKey::Hostname(host_key) => Way::Hostname {
                        host: host_key.canonical_ascii.clone(),
                        port: host_key.ports.tcp.get(),
                    },
                };
                if stored.remote.ways.contains(&way) && !new_answered.contains(&way) {
                    new_answered.push(way);
                }
            }
        }
        stored.answered = new_answered;

        stored
            .remote
            .hear_grant(update.grant.grant_spoken_at(spoken));

        let direct_changed = stored.direct_ways != before_direct
            || direct_ways_of(&stored.remote.ways) != direct_ways_of(&before_remote.ways);
        let relays_changed =
            relay_ways_of(&stored.remote.ways) != relay_ways_of(&before_remote.ways);
        let ways_changed = stored.remote.ways != before_remote.ways
            || stored.direct_ways != before_direct
            || stored.answered != before_answered;
        // A check found how the ways it asked stood, which hearing that they
        // are open, or which of them answered last, leaves as it was.
        let asked_ways_changed = stored.remote.ways != before_remote.ways;
        let grant_changed = stored.remote.capabilities != before_remote.capabilities
            || stored.remote.posture_ceiling != before_remote.posture_ceiling;

        let current_name = stored.remote.name.clone();
        let dialling_ways = stored.dialling_order(policy);
        let staged_plan = stored.staged_dialling_order(policy);
        let after_direct_candidates: HashSet<DirectEndpointKey> = staged_plan
            .iter()
            .filter_map(|way| match way {
                StagedWay::Direct(direct) => Some(direct.key()),
                StagedWay::Wsl { .. } | StagedWay::Relay(_) => None,
            })
            .collect();
        let active_hostname_keys: HashSet<HostnameKey> = staged_plan
            .iter()
            .filter_map(|way| match way {
                StagedWay::Direct(StagedDirectWay::Hostname(host)) => Some(host.key()),
                _ => None,
            })
            .collect();
        let active_direct_ips: HashSet<std::net::SocketAddr> = stored
            .remote
            .ways
            .iter()
            .filter_map(|way| match way {
                Way::Direct(addr) => Some(*addr),
                _ => None,
            })
            .collect();
        let active_relays: HashSet<String> = stored
            .remote
            .ways
            .iter()
            .filter_map(|way| match way {
                Way::Relay(relay) => Some(relay.clone()),
                _ => None,
            })
            .collect();
        let direct_candidates_changed = after_direct_candidates != before_direct_candidates;
        let direct_suspended = stored.direct_ways.is_suspended();
        let listener_newly_closed = !before_direct.is_suspended() && direct_suspended;
        let access_paused_after_update = stored
            .remote
            .capabilities
            .as_ref()
            .is_some_and(Vec::is_empty);

        // Apply per-directed-pairing network sharing state across all aliases
        // targeting the same serving server identity (Spec #1276 Phase 3, #1291).
        let mut sharing_changed = false;
        for alias in remotes.iter_mut().filter(|entry| {
            !entry.uncommitted
                && entry.server_pin == fence.server_pin
                && entry.remote.status != RemoteStatus::Revoked
        }) {
            if let Some(ns) = update.network_sharing {
                sharing_changed |= alias
                    .remote
                    .network_sharing
                    .apply_remote_choice(ns.serving_share, ns.serving_seq);
                sharing_changed |= alias.remote.network_sharing.apply_ack(ns.ack_peer_seq);
            } else if spoken < NETWORK_SHARING_SINCE {
                sharing_changed |= alias.remote.network_sharing.mark_remote_supported(false);
            }
        }
        *followed = remotes[index].clone();

        drop((remotes, clients));

        if listener_newly_closed {
            self.note_connectivity_transition(
                &current_name,
                shaman_protocol::ConnectivityTransitionKind::PathChanged,
                None,
                shaman_protocol::RemoteDiagnosticReason::ListenerClosed,
            );
        }
        if grant_changed {
            let reason = if access_paused_after_update {
                shaman_protocol::RemoteDiagnosticReason::AccessPaused
            } else {
                shaman_protocol::RemoteDiagnosticReason::None
            };
            self.note_connectivity_transition(
                &current_name,
                shaman_protocol::ConnectivityTransitionKind::AccessChanged,
                None,
                reason,
            );
        }

        self.latest_transport_support
            .lock()
            .expect("transport support lock is not poisoned")
            .insert(key, update.transport_support.clone());
        if asked_ways_changed || direct_candidates_changed {
            self.checks.lock().unwrap().remove(&key);
            self.completed_checks
                .lock()
                .expect("last check timestamp lock is not poisoned")
                .remove(&key);
        }

        let new_grant_epoch = current_grant_epoch.wrapping_add(1);
        {
            let mut told = self
                .grants_told
                .lock()
                .expect("Grant told epoch lock is not poisoned");
            told.insert(key, new_grant_epoch);
        }
        fence.grant_generation = new_grant_epoch;

        let local_identity_pin = self
            .identity
            .fingerprint()
            .ok()
            .flatten()
            .and_then(|hex| Fingerprint::from_hex(&hex).ok());
        let discovery_seq = self.next_discovery_update_seq();
        let discovery_outcome = self.apply_discovery_secret_locked(
            &current_name,
            key,
            local_identity_pin,
            discovery_seq,
            update.discovery_secret.as_ref(),
        );

        // Mark `unstored` BEFORE releasing `self.changing()` so a concurrent
        // `flush_pending_writes_sync()` or `shutdown()` can never miss this
        // mutation.
        if ways_changed || grant_changed || sharing_changed {
            self.told.unstored.store(true, Ordering::SeqCst);
        }

        drop(_changing);

        // Always tick `grants_said` so equal-final grant edits wake
        // `allowed_again()` waiters.
        self.note_grant_said();
        if ways_changed || grant_changed || sharing_changed {
            self.told_changes
                .send_modify(|changes| *changes = changes.wrapping_add(1));
            self.note_listing_change();
            self.schedule_told_store();
        }

        // Handle active direct retry lifecycle and immediate disabled-way cuts:
        // - Immediately cut any disabled direct IP, hostname, LAN, or relay
        //   connection while preserving independent permitted paths (Spec #1168,
        //   ADR-0121, #1187).
        // - On `Closed` (`direct_suspended`), also cancel any in-flight retry
        //   and clear any queued `pending_offer` so suspended manual ways are
        //   never dialled.
        // - Otherwise, when active direct candidates changed (IPs or hostnames)
        //   during active Relay use, coalesce one bounded active direct retry
        //   racing recent successes and fresh LAN matches ahead of unproven ways.
        let direct_retry_triggered = if let Some(strong_client) = fence.client.upgrade() {
            if direct_suspended {
                strong_client.cut_disabled_ways(
                    true,
                    &active_direct_ips,
                    &active_hostname_keys,
                    &active_relays,
                );
                false
            } else {
                let triggered = if direct_candidates_changed {
                    let active_relays_vec: Vec<Way> = dialling_ways
                        .iter()
                        .filter(|way| matches!(way, Way::Relay(_)))
                        .cloned()
                        .collect();
                    let dial_input = self.staged_dial_input_for(followed);
                    let on_upgraded = self.connection_upgraded_hook(followed);
                    strong_client.retry_direct_on_changed_offer_with_lan(
                        crate::ChangedOfferRetryRequest {
                            dial_input,
                            relayed: active_relays_vec,
                            protocol: self.protocol,
                            resolver: Arc::clone(&self.host_resolver),
                            limits: self.direct_dial_limits,
                            on_success: None,
                            on_upgraded: Some(on_upgraded),
                        },
                    )
                } else {
                    false
                };
                // Cut disabled direct IPs, withdrawn hostnames, and withdrawn
                // relays AFTER `retry_direct_on_changed_offer_with_lan` has
                // atomically superseded or cancelled any in-flight retry pass
                // (#507, #1187), preserving independent permitted paths.
                strong_client.cut_disabled_ways(
                    false,
                    &active_direct_ips,
                    &active_hostname_keys,
                    &active_relays,
                );
                triggered
            }
        } else {
            false
        };

        // Once an authenticated `PairingUpdate` confirms the listener is no
        // longer suspended (`Open` or `OpenUnavailable`), drop any strong
        // recovery reference retained solely for unsupervised suspended-LAN
        // recovery.
        if !direct_suspended {
            self.recovered_lan_clients
                .lock()
                .expect("recovered LAN clients lock is not poisoned")
                .remove(&key);
        }

        PairingUpdateApplyOutcome::Applied {
            ways_changed,
            direct_changed,
            relays_changed,
            grant_changed,
            discovery: discovery_outcome,
            direct_retry_triggered,
        }
    }

    /// Records a recent direct-endpoint success (IP or hostname) on `remote`
    /// and schedules persistence in `remotes.json`.
    pub fn note_direct_endpoint_success(
        &self,
        remote: &StoredRemote,
        key: DirectEndpointKey,
    ) -> bool {
        let _changing = self.changing();
        if self.is_withdrawing(remote) {
            return false;
        }
        let mut remotes = self
            .remotes
            .write()
            .expect("Remote record lock is not poisoned");
        let Some(stored) = remotes
            .iter_mut()
            .find(|stored| !stored.uncommitted && same_pairing(stored, remote))
        else {
            return false;
        };
        let before = stored.direct_ways.clone();
        stored.direct_ways.note_direct_success(key);
        let changed = stored.direct_ways != before;
        drop(remotes);
        if changed {
            self.told.unstored.store(true, Ordering::SeqCst);
        }
        drop(_changing);
        if changed {
            self.schedule_told_store();
        }
        changed
    }

    /// Synchronously advances the `PairingUpdate` stream generation fence for
    /// `remote` so any delayed line from an earlier pairing feed is rejected
    /// locally before a replacement feed opens (Spec #1168, #1187).
    pub fn fence_update_stream(&self, remote: &StoredRemote) -> u64 {
        self.bump_update_stream_generation(PairingKey::of(remote))
    }

    fn bump_update_stream_generation(&self, key: PairingKey) -> u64 {
        let mut gens = self
            .update_stream_generations
            .lock()
            .expect("update stream generation lock is not poisoned");
        let entry = gens.entry(key).or_default();
        *entry = entry.wrapping_add(1);
        if *entry == 0 {
            *entry = 1;
        }
        *entry
    }

    /// Subscribes to ordinary connection-replacement epochs for the committed
    /// Remote currently named `name`. Every replacement increments the watched
    /// epoch after fencing old publishers locally and installing the freshly
    /// proven replacement connection.
    pub fn subscribe_connection_changes(&self, name: &str) -> Option<watch::Receiver<u64>> {
        let remote = self.stored_remote(name).ok()?;
        let key = PairingKey::of(&remote);
        let mut changes = self
            .connection_changes
            .lock()
            .expect("connection changes lock is not poisoned");
        let sender = changes.entry(key).or_insert_with(|| watch::Sender::new(0));
        Some(sender.subscribe())
    }

    fn bump_connection_epoch(&self, key: PairingKey) -> u64 {
        let mut changes = self
            .connection_changes
            .lock()
            .expect("connection changes lock is not poisoned");
        let sender = changes.entry(key).or_insert_with(|| watch::Sender::new(0));
        let mut next = 0;
        sender.send_modify(|epoch| {
            *epoch = epoch.wrapping_add(1);
            next = *epoch;
        });
        next
    }

    /// Checks whether the committed Remote `name` currently holds a live,
    /// health-validated standing connection on a permitted way.
    ///
    /// Returns [`ConnectionRecoveryOutcome::SameConnectionSurvived`] ONLY when
    /// a live validated connection exists (never replacing it, fencing
    /// publishers, or forcing subscriptions to reopen). Returns
    /// [`ConnectionRecoveryOutcome::NoSurvivingConnection`] when no live
    /// validated standing connection exists, and returns an error if the Remote
    /// is missing, withdrawing, or revoked (Spec #1168, ADR-0121, #1187).
    pub fn note_surviving_connection(
        &self,
        name: &str,
    ) -> std::result::Result<ConnectionRecoveryOutcome, PairingFailure> {
        let remote = self.stored_remote(name)?;
        if self.is_withdrawing(&remote) {
            return Err(Self::removed_here());
        }
        if remote.remote.status == RemoteStatus::Revoked {
            return Err(PairingFailure::new(
                SessionErrorCode::PairingAuthenticationFailed,
                "Remote refused this Server's key",
            ));
        }
        let cached = self
            .remote_clients
            .lock()
            .expect("Remote client lock is not poisoned")
            .get(name)
            .and_then(Weak::upgrade)
            .filter(|client| client.pins(remote.server_pin, remote.generation));
        let Some(client) = cached else {
            return Ok(ConnectionRecoveryOutcome::NoSurvivingConnection);
        };
        let input = self.staged_dial_input_for(&remote);
        if client.has_live_validated_connection(&input) {
            Ok(ConnectionRecoveryOutcome::SameConnectionSurvived)
        } else {
            Ok(ConnectionRecoveryOutcome::NoSurvivingConnection)
        }
    }

    fn promotion_fence(&self, remote: &StoredRemote) -> PromotionFence {
        PromotionFence {
            key: PairingKey::of(remote),
            identity_epoch: self.identity_epoch.load(Ordering::Acquire),
            network_generation: self.network_generation.load(Ordering::Acquire),
            browse_generation: self.lan_discovery_cache.browse_generation(),
        }
    }

    /// Validates `fence`, `client`, and (when present) `allowed_way`/`lan_key`
    /// while holding `remotes.read()` and invokes `promote` under that read
    /// lock so a concurrent `apply_pairing_update` (`Closed` or way withdrawal)
    /// cannot interleave `cut_disabled_ways` between validation and carrier
    /// installation.
    fn promote_if_fenced<T>(
        &self,
        fence: PromotionFence,
        client: &Arc<PairingHttpClient>,
        allowed_way: Option<&StagedWay>,
        lan_key: Option<crate::DiscoveryCandidateKey>,
        promote: impl FnOnce(StoredRemote) -> T,
    ) -> Option<T> {
        let clients = self
            .remote_clients
            .lock()
            .expect("Remote client lock is not poisoned");
        let remotes = self
            .remotes
            .read()
            .expect("Remote record lock is not poisoned");
        let fences_hold = self.identity_epoch.load(Ordering::Acquire) == fence.identity_epoch
            && self.network_generation.load(Ordering::Acquire) == fence.network_generation
            && (lan_key.is_none()
                || self.lan_discovery_cache.browse_generation() == fence.browse_generation);
        let current_remote = if fences_hold {
            remotes
                .iter()
                .find(|stored| {
                    !stored.uncommitted
                        && stored.server_pin == fence.key.0
                        && stored.generation == fence.key.1
                        && stored.remote.status != RemoteStatus::Revoked
                })
                .filter(|stored| !self.is_withdrawing(stored))
                .filter(|stored| {
                    clients
                        .get(&stored.remote.name)
                        .and_then(Weak::upgrade)
                        .is_some_and(|current| Arc::ptr_eq(&current, client))
                })
                .filter(|stored| {
                    allowed_way.is_none_or(|way| {
                        stored_allows_way(stored, way, lan_key, self.timings.direct_address_policy)
                    })
                })
                .filter(|stored| {
                    lan_key.is_none_or(|expected| {
                        self.fresh_lan_candidates_for(stored)
                            .iter()
                            .any(|cand| cand.key() == expected)
                    })
                })
                .cloned()
        } else {
            None
        };
        drop(clients);
        let current_remote = current_remote?;
        Some(promote(current_remote))
    }

    /// Builds the shared fenced promotion hook invoked when
    /// `retry_direct_staged` or `retry_direct_on_changed_offer_with_lan`
    /// produces a freshly proven connection. Captures the starting fence
    /// snapshot (`identity_epoch`, `network_generation`, `browse_generation`,
    /// pairing identity) BEFORE dialling, and validates all fences (including
    /// `stored_allows_way`) BEFORE installing the carrier.
    fn connection_upgraded_hook(&self, remote: &StoredRemote) -> crate::ConnectionUpgradedHook {
        let redeemer = self.clone();
        let fence = self.promotion_fence(remote);
        Arc::new(move |client, winner| {
            redeemer.complete_background_connection_upgrade(fence, client, winner)
        })
    }

    fn complete_background_connection_upgrade(
        &self,
        fence: PromotionFence,
        client: &Arc<PairingHttpClient>,
        winner: crate::StagedDialWinner,
    ) -> Option<Option<DirectEndpointKey>> {
        let Some(health) = winner.carrier.verified_health.clone() else {
            winner.carrier.give_up();
            return None;
        };
        let winner_way = winner.way.clone();
        let lan_key = winner.lan_candidate;
        let mut pending_winner = Some(winner);

        let promoted = self.promote_if_fenced(
            fence,
            client,
            Some(&winner_way),
            lan_key,
            |current_remote| {
                let winner = pending_winner
                    .take()
                    .expect("pending upgrade winner is present once");
                let had_managed_feed = client.has_managed_pairing_feed();
                if had_managed_feed {
                    // Fence old managed pairing feed locally BEFORE installing
                    // and reopening on the newly proven connection.
                    self.bump_update_stream_generation(fence.key);
                    client.fence_pairing_feed();
                }
                let (_way, direct_key, _) = client.install_upgraded_direct_winner(winner);
                (current_remote, direct_key, had_managed_feed)
            },
        );
        let Some((current_remote, direct_key, had_managed_feed)) = promoted else {
            if let Some(stale) = pending_winner {
                stale.carrier.give_up();
            }
            return None;
        };

        if let Some(dk) = direct_key.clone() {
            let _ = self.note_direct_endpoint_success(&current_remote, dk);
        }

        let told = self.grant_told_epoch(&current_remote);
        let grant = health.grant.grant_spoken_at(health.protocol_version);
        self.take_up_grant(&current_remote, grant, told);

        if had_managed_feed {
            self.keep_up_with(&current_remote, client);
        }

        // Notify every attached subscription to fence its old publisher locally
        // and reopen on the freshly proven upgraded connection.
        // (`install_upgraded_direct_winner` already recorded `Replaced` on the
        // superseded connection and `Connected` on the new upgraded connection.)
        let _ = self.bump_connection_epoch(fence.key);
        Some(direct_key)
    }

    /// Performs ordinary connection replacement for Remote `name`:
    /// 1. Dials permitted ways, requiring fresh pinned PQ mTLS 1.3 proof and
    ///    compatible authenticated `GET /health` on the exact winning
    ///    connection (accepting paused peers) and continuing to remaining
    ///    permitted ways if one candidate fails `/health` transiently.
    /// 2. Re-checks identity, network, pairing, client, and way fences before
    ///    promotion (releasing stale candidates cleanly).
    /// 3. Fences old publishers locally FIRST (including the pairing feed),
    ///    without blocking on any vanished producer.
    /// 4. Installs the proven replacement connection and retires old standing
    ///    connections without aborting already in-flight requests on them.
    /// 5. Reopens the single authoritative pairing feed and notifies attached
    ///    subscriptions to reopen on the replacement connection.
    pub async fn replace_connection(
        &self,
        name: &str,
        expected_network_generation: Option<u64>,
    ) -> std::result::Result<ConnectionRecoveryOutcome, PairingFailure> {
        let remote = self.stored_remote(name)?;
        let fence = self.promotion_fence(&remote);
        if expected_network_generation.is_some_and(|expected| expected != fence.network_generation)
        {
            return Ok(ConnectionRecoveryOutcome::StaleSuperseded);
        }
        if self.is_withdrawing(&remote) {
            return Ok(ConnectionRecoveryOutcome::StaleSuperseded);
        }
        let client = self.pairing_client(&remote).await?;
        let input = self.staged_dial_input_for(&remote);
        let permits =
            client.direct_attempt_permits(self.direct_dial_limits.max_concurrent_direct_attempts);
        let outcome = crate::client::dial_and_verify_staged(
            input,
            client.tls.clone(),
            client.dialer.clone(),
            Arc::clone(&self.host_resolver),
            self.direct_dial_limits,
            crate::Wanted(client.interest.subscribe()),
            Some(permits),
            Some(self.protocol),
            &client.observations,
        )
        .await;
        if let Some(rejection) = outcome.health_rejection {
            return match rejection {
                crate::client::CarrierHealthRejection::Revoked {
                    way,
                    server,
                    observation,
                } => Err(self.handle_authenticated_revocation(&remote, &server, way, observation)),
                crate::client::CarrierHealthRejection::Incompatible {
                    way,
                    behind,
                    observation,
                } => {
                    let status = match behind {
                        Behind::Peer => RemoteStatus::Ahead,
                        Behind::Server => RemoteStatus::Behind,
                    };
                    self.answered(&remote, &client, way, None, status, observation);
                    Err(behind.refusal())
                }
            };
        }
        let Some(winner) = outcome.winner else {
            return Err(remote_unreached_failure(&outcome.failures));
        };
        let Some(health_arc) = winner.carrier.verified_health.clone() else {
            winner.carrier.give_up();
            return Err(PairingFailure::new(
                SessionErrorCode::PairingConnectionFailed,
                "Replacement connection failed compatible health verification",
            ));
        };
        let health = Box::new((*health_arc).clone());
        let observation = client.next_observation();
        let winner_way = winner.way.clone();
        let lan_key = winner.lan_candidate;
        let mut pending_winner = Some(winner);

        let promoted = self.promote_if_fenced(
            fence,
            &client,
            Some(&winner_way),
            lan_key,
            |current_remote| {
                let winner = pending_winner
                    .take()
                    .expect("pending replacement winner is present once");
                // Fence old publishers locally BEFORE installing and
                // resubscribing: advance update stream generation and
                // cancel/abort any old pairing feed task without waiting on a
                // vanished producer.
                self.bump_update_stream_generation(fence.key);
                client.fence_pairing_feed();

                // Install the proven replacement carrier for new traffic while
                // retiring old standing connections so in-flight ordinary
                // requests finish where they started.
                let (installed_way, installed_direct_key, _) =
                    client.install_replaced_winner(winner);
                (current_remote, installed_way, installed_direct_key)
            },
        );
        let Some((current_remote, installed_way, installed_direct_key)) = promoted else {
            if let Some(stale) = pending_winner {
                stale.carrier.give_up();
            }
            return Ok(ConnectionRecoveryOutcome::StaleSuperseded);
        };

        // Apply the freshly proven replacement `/health` grant immediately now
        // that the old pairing feed is fenced and before the replacement feed
        // opens, so an update delivered on the old feed mid-dial cannot shadow
        // the replacement connection's live grant.
        let told_after_fence = self.grant_told_epoch(&current_remote);
        let grant = health.grant.grant_spoken_at(health.protocol_version);
        if self.record_remote_connection(
            &current_remote,
            RemoteStatus::Available,
            installed_way.clone(),
            installed_direct_key,
            observation,
        ) {
            self.take_up_grant(&current_remote, grant, told_after_fence);
        }

        // Start the single replacement pairing feed over the new connection.
        self.keep_up_with(&current_remote, &client);

        // Notify every attached subscription to fence its old publisher locally
        // and resubscribe on the replacement connection.
        let epoch = self.bump_connection_epoch(fence.key);
        Ok(ConnectionRecoveryOutcome::Replaced {
            epoch,
            way: installed_way,
            health,
        })
    }

    /// Validates surviving connections for Remote `name` AND prepares a fresh
    /// replacement connection in parallel (ADR-0123, Spec #1168 Phase 2, #1188).
    ///
    /// - If no standing connections exist, skips the promotion wait and runs
    ///   ordinary replacement immediately.
    /// - If a surviving connection passes authenticated `GET /health` before
    ///   promotion, cancels the speculative alternative dial (releasing any
    ///   loser carrier cleanly), applies the surviving connection's live grant,
    ///   and returns [`ConnectionCheckOrReplaceOutcome::Survived`].
    /// - If all surviving connections are confirmed failed, promotes the ready
    ///   replacement immediately without waiting out `promote_after`.
    /// - If `promote_after` (default 500 ms, injectable) elapses without
    ///   progress on the suspect surviving path, promotes a healthy prepared
    ///   replacement as soon as available, fencing old publishers locally,
    ///   retiring old standing connections without aborting in-flight work,
    ///   reopening the single authoritative pairing feed, and notifying
    ///   attached subscriptions to reopen.
    /// - Definitive `401 Unauthorized` revocation or protocol incompatibility
    ///   acts immediately without waiting out `promote_after`.
    pub async fn validate_or_replace_connection(
        &self,
        name: &str,
        expected_network_generation: Option<u64>,
        promote_after: tokio::time::Duration,
        check_deadline: tokio::time::Duration,
    ) -> std::result::Result<ConnectionCheckOrReplaceOutcome, PairingFailure> {
        let remote = self.stored_remote(name)?;
        let fence = self.promotion_fence(&remote);
        if expected_network_generation.is_some_and(|expected| expected != fence.network_generation)
        {
            return Ok(ConnectionCheckOrReplaceOutcome::StaleSuperseded);
        }
        if self.is_withdrawing(&remote) {
            return Ok(ConnectionCheckOrReplaceOutcome::StaleSuperseded);
        }
        let client = self.pairing_client(&remote).await?;
        if !client.has_any_standing_connection() && !client.has_in_flight_staged_dials() {
            return match self
                .replace_connection(name, expected_network_generation)
                .await?
            {
                ConnectionRecoveryOutcome::Replaced { epoch, way, health } => {
                    Ok(ConnectionCheckOrReplaceOutcome::Replaced { epoch, way, health })
                }
                ConnectionRecoveryOutcome::StaleSuperseded => {
                    Ok(ConnectionCheckOrReplaceOutcome::StaleSuperseded)
                }
                ConnectionRecoveryOutcome::SameConnectionSurvived
                | ConnectionRecoveryOutcome::NoSurvivingConnection => {
                    Ok(ConnectionCheckOrReplaceOutcome::StaleSuperseded)
                }
            };
        }

        let input = self.staged_dial_input_for(&remote);
        let permits =
            client.direct_attempt_permits(self.direct_dial_limits.max_concurrent_direct_attempts);
        let (cancel_prepare_tx, cancel_prepare_rx) = watch::channel(());
        let mut cancel_prepare_tx = Some(cancel_prepare_tx);
        let mut client_interest = client.interest.subscribe();

        let check_started = std::time::Instant::now();
        // Include a challenge sent in response to this same change while
        // the check was being scheduled. Later retries must require fresh
        // progress again, even if the network generation hasn't changed.
        let probe_since = self
            .network_change
            .lock()
            .unwrap()
            .filter(|(generation, at)| {
                Some(*generation) == expected_network_generation
                    && check_started.saturating_duration_since(*at) < promote_after
            })
            .map_or(check_started, |(_, at)| at);
        let validate_fut = client.validate_standing_connections(self.protocol, check_deadline);
        let prepare_fut = {
            let tls = client.tls.clone();
            let dialer = client.dialer.clone();
            let resolver = Arc::clone(&self.host_resolver);
            let limits = self.direct_dial_limits;
            let protocol = self.protocol;
            let observations = Arc::clone(&client.observations);
            async move {
                tokio::select! {
                    biased;
                    () = async { while client_interest.changed().await.is_ok() {} } => {
                        crate::client::StagedDialOutcome::default()
                    }
                    outcome = crate::client::dial_and_verify_staged(
                        input,
                        tls,
                        dialer,
                        resolver,
                        limits,
                        crate::Wanted(cancel_prepare_rx),
                        Some(permits),
                        Some(protocol),
                        &observations,
                    ) => outcome,
                }
            }
        };
        // Both Wi-Fi routes can vanish together. A previously validated
        // standby is no evidence of progress on the current network.
        let promote_sleep = tokio::time::sleep(promote_after);
        tokio::pin!(validate_fut);
        tokio::pin!(prepare_fut);
        tokio::pin!(promote_sleep);

        let mut validated: Option<crate::client::SurvivorValidation> = None;
        let mut prepared: Option<crate::client::StagedDialOutcome> = None;
        let mut promote_due = promote_after.is_zero();

        loop {
            if expected_network_generation
                .is_some_and(|expected| expected != self.network_generation.load(Ordering::Acquire))
            {
                drop(cancel_prepare_tx.take());
                if let Some(outcome) = prepared.take()
                    && let Some(winner) = outcome.winner
                {
                    winner.carrier.give_up();
                }
                return Ok(ConnectionCheckOrReplaceOutcome::StaleSuperseded);
            }

            if let Some(crate::client::SurvivorValidation::Revoked { way, server }) = &validated {
                let way = way.clone();
                let server = server.clone();
                drop(cancel_prepare_tx.take());
                if let Some(outcome) = prepared.take()
                    && let Some(winner) = outcome.winner
                {
                    winner.carrier.give_up();
                }
                let observation = client.next_observation();
                return Err(self.handle_authenticated_revocation(
                    &remote,
                    &server,
                    way,
                    observation,
                ));
            }
            if let Some(crate::client::SurvivorValidation::Incompatible { way, behind }) =
                &validated
            {
                let way = way.clone();
                let behind = *behind;
                drop(cancel_prepare_tx.take());
                if let Some(outcome) = prepared.take()
                    && let Some(winner) = outcome.winner
                {
                    winner.carrier.give_up();
                }
                let observation = client.next_observation();
                let status = match behind {
                    Behind::Peer => RemoteStatus::Ahead,
                    Behind::Server => RemoteStatus::Behind,
                };
                self.answered(&remote, &client, way, None, status, observation);
                return Err(behind.refusal());
            }

            if matches!(
                validated,
                Some(crate::client::SurvivorValidation::Survived { .. })
            ) && let Some(crate::client::SurvivorValidation::Survived { checked, health }) =
                validated.take()
            {
                drop(cancel_prepare_tx.take());
                if let Some(outcome) = prepared.take()
                    && let Some(winner) = outcome.winner
                {
                    winner.carrier.give_up();
                }
                if let Some(ref h) = health {
                    let current = self.promote_if_fenced(fence, &client, None, None, |r| r);
                    if let Some(current_remote) = current {
                        let told = self.grant_told_epoch(&current_remote);
                        let grant = h.grant.grant_spoken_at(h.protocol_version);
                        self.take_up_grant(&current_remote, grant, told);
                        self.keep_up_with(&current_remote, &client);
                    }
                }
                return Ok(ConnectionCheckOrReplaceOutcome::Survived { checked, health });
            }

            if let Some(outcome) = prepared.as_ref()
                && let Some(rejection) = outcome.health_rejection.clone()
            {
                drop(cancel_prepare_tx.take());
                client.give_up_all_standing();
                return match rejection {
                    crate::client::CarrierHealthRejection::Revoked {
                        way,
                        server,
                        observation,
                    } => Err(self.handle_authenticated_revocation(
                        &remote,
                        &server,
                        way,
                        observation,
                    )),
                    crate::client::CarrierHealthRejection::Incompatible {
                        way,
                        behind,
                        observation,
                    } => {
                        let status = match behind {
                            Behind::Peer => RemoteStatus::Ahead,
                            Behind::Server => RemoteStatus::Behind,
                        };
                        self.answered(&remote, &client, way, None, status, observation);
                        Err(behind.refusal())
                    }
                };
            }

            let survivors_confirmed_failed = matches!(
                validated,
                Some(crate::client::SurvivorValidation::Failed { .. })
            );
            // Both schedulers can be switching at the promotion deadline.
            // Only fresh end-to-end progress earns the original health request
            // the remainder of its bounded check. Keep polling both attempts.
            if (survivors_confirmed_failed
                || (promote_due && !client.backup_answered_since(probe_since)))
                && let Some(mut outcome) = prepared.take()
            {
                drop(cancel_prepare_tx.take());
                let Some(winner) = outcome.winner.take() else {
                    if survivors_confirmed_failed {
                        return Err(remote_unreached_failure(&outcome.failures));
                    }
                    // Prepared failed before survivor finished: wait on survivor alone.
                    prepared = Some(outcome);
                    let res = (&mut validate_fut).await;
                    validated = Some(res);
                    continue;
                };
                client.abandon_in_flight_dial();
                return self.promote_replacement_winner(fence, &client, winner);
            }

            if survivors_confirmed_failed && prepared.is_none() {
                let res = (&mut prepare_fut).await;
                prepared = Some(res);
                continue;
            }

            tokio::select! {
                res = &mut validate_fut, if validated.is_none() => {
                    validated = Some(res);
                }
                res = &mut prepare_fut, if prepared.is_none() => {
                    prepared = Some(res);
                }
                () = &mut promote_sleep, if !promote_due => {
                    promote_due = true;
                }
            }
        }
    }

    fn promote_replacement_winner(
        &self,
        fence: PromotionFence,
        client: &Arc<PairingHttpClient>,
        winner: crate::StagedDialWinner,
    ) -> std::result::Result<ConnectionCheckOrReplaceOutcome, PairingFailure> {
        let Some(health_arc) = winner.carrier.verified_health.clone() else {
            winner.carrier.give_up();
            return Err(PairingFailure::new(
                SessionErrorCode::PairingConnectionFailed,
                "Replacement connection failed compatible health verification",
            ));
        };
        let health = Box::new((*health_arc).clone());
        let observation = client.next_observation();
        let winner_way = winner.way.clone();
        let lan_key = winner.lan_candidate;
        let mut pending_winner = Some(winner);

        let promoted = self.promote_if_fenced(
            fence,
            client,
            Some(&winner_way),
            lan_key,
            |current_remote| {
                let winner = pending_winner
                    .take()
                    .expect("pending replacement winner is present once");
                self.bump_update_stream_generation(fence.key);
                client.fence_pairing_feed();
                let (installed_way, installed_direct_key, _) =
                    client.install_replaced_winner(winner);
                (current_remote, installed_way, installed_direct_key)
            },
        );
        let Some((current_remote, installed_way, installed_direct_key)) = promoted else {
            if let Some(stale) = pending_winner {
                stale.carrier.give_up();
            }
            return Ok(ConnectionCheckOrReplaceOutcome::StaleSuperseded);
        };

        let told_after_fence = self.grant_told_epoch(&current_remote);
        let grant = health.grant.grant_spoken_at(health.protocol_version);
        if self.record_remote_connection(
            &current_remote,
            RemoteStatus::Available,
            installed_way.clone(),
            installed_direct_key,
            observation,
        ) {
            self.take_up_grant(&current_remote, grant, told_after_fence);
        }

        self.keep_up_with(&current_remote, client);
        let epoch = self.bump_connection_epoch(fence.key);
        // (`install_replaced_winner` already recorded `Replaced` on the
        // superseded connection and `Connected` on the replacement connection.)
        Ok(ConnectionCheckOrReplaceOutcome::Replaced {
            epoch,
            way: installed_way,
            health,
        })
    }

    /// Consumes the authenticated NDJSON `GET /v1/pairing/updates` stream over
    /// `client`, validating every snapshot within the 64 KiB line bound,
    /// enforcing all seven fence axes, reconciling direct/relay/grant/
    /// discovery/transport state, notifying pair-back hooks, and coalescing
    /// active direct retries on changed offers.
    pub async fn follow_staged_pairing_updates(
        &self,
        remote: &mut StoredRemote,
        client: Arc<PairingHttpClient>,
    ) -> Followed {
        self.follow_staged_pairing_updates_cancellable(remote, client, None, None)
            .await
    }

    async fn follow_staged_pairing_updates_cancellable(
        &self,
        remote: &mut StoredRemote,
        client: Arc<PairingHttpClient>,
        feed_generation: Option<u64>,
        mut cancel: Option<watch::Receiver<()>>,
    ) -> Followed {
        if feed_generation.is_some_and(|feed_gen| !client.is_pairing_feed_current(feed_gen)) {
            return Followed::LetGo;
        }
        let protocol = self.protocol;
        let held = Arc::downgrade(&client);
        let mut interest = client.interest.subscribe();
        let Some(mut fence) = self.begin_update_stream(remote, &client) else {
            return Followed::LetGo;
        };

        let cancelled = async move {
            match cancel.as_mut() {
                Some(rx) => while rx.changed().await.is_ok() {},
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(cancelled);

        let open_stream = tokio::time::timeout(self.timings.handshake_timeout, async {
            let asking = || {
                let mut request = Request::get(PAIRING_UPDATES_PATH)
                    .body(RequestBody::default())
                    .expect("asking for pairing updates is well formed");
                request.headers_mut().extend(protocol.stated());
                request
            };
            let answer = self
                .ask_remote_staged(&*remote, &client, asking, |answer| async move {
                    match answer {
                        Ok(response) => WayAttempt::Answered(response),
                        Err(_) => WayAttempt::TryNext,
                    }
                })
                .await;
            let Ok(answered) = answer else {
                return Err(Followed::Lost);
            };
            let response = answered.value;
            if response.status() == StatusCode::UNAUTHORIZED
                && self.record_authenticated_revocation(
                    remote,
                    &answered.server,
                    Some(answered.way),
                    answered.observation,
                )
            {
                self.refused_by(remote);
            }
            if !response.status().is_success() || !protocol.speaks_with_stated(response.headers()) {
                return Err(Followed::Refused);
            }
            let spoken =
                crate::speaking::stated_version(response.headers()).unwrap_or(protocol.version);
            let mut updates = PairingUpdateStream::new(response.into_body());
            let first_update = updates.next().await.map_err(|err| match err {
                PairingUpdateStreamError::Lost => Followed::Lost,
                PairingUpdateStreamError::Invalid(_) => Followed::Refused,
            })?;
            Ok((updates, first_update, spoken))
        });

        let first = tokio::select! {
            biased;
            () = &mut cancelled => return Followed::LetGo,
            res = open_stream => res,
        };

        if feed_generation.is_some_and(|feed_gen| !client.is_pairing_feed_current(feed_gen)) {
            return Followed::LetGo;
        }

        let (mut updates, initial, spoken) = match first {
            Ok(Ok(first)) => first,
            Ok(Err(followed)) => return followed,
            Err(_) => return Followed::Lost,
        };

        match self.apply_staged_pairing_update(remote, &mut fence, &initial, spoken) {
            PairingUpdateApplyOutcome::Applied { .. } => {
                self.hooked(|hooks| hooks.told(self, &*remote, &client, initial.offer));
            }
            PairingUpdateApplyOutcome::RejectedInvalidUpdate => return Followed::Refused,
            PairingUpdateApplyOutcome::RejectedStaleNetwork => return Followed::Lost,
            _ => return Followed::LetGo,
        }

        let mut acked_serving_seq: u64 = 0;
        if let Some(ns) = initial.network_sharing {
            let state = remote.remote.network_sharing.clone();
            if ns.ack_peer_seq < state.local_seq
                || !ns.peer_choice_known
                || ns.serving_seq > acked_serving_seq
            {
                let carrier = client.any_standing_carrier();
                if !self
                    .try_sync_network_sharing_step(
                        remote.server_pin,
                        carrier,
                        &mut acked_serving_seq,
                        &mut cancelled,
                        None,
                    )
                    .await
                {
                    return Followed::LetGo;
                }
            }
        }
        drop(client);
        let mut pairings = self.pairing_changes();
        loop {
            tokio::select! {
                biased;
                () = &mut cancelled => return Followed::LetGo,
                () = async { while interest.changed().await.is_ok() {} } => return Followed::LetGo,
                changed = pairings.changed() => {
                    if changed.is_err() || !self.still_followed(remote, &held) {
                        return Followed::LetGo;
                    }
                    let pending = self
                        .network_sharing_for_pin(remote.server_pin)
                        .filter(|state| {
                            state.has_pending_local_sync()
                                && state.remote_supported != Some(false)
                        });
                    if pending.is_some() {
                        let carrier = held.upgrade().and_then(|c| c.any_standing_carrier());
                        if !self
                            .try_sync_network_sharing_step(
                                remote.server_pin,
                                carrier,
                                &mut acked_serving_seq,
                                &mut cancelled,
                                Some(&mut interest),
                            )
                            .await
                        {
                            return Followed::LetGo;
                        }
                    }
                }
                next = updates.next() => match next {
                    Ok(update) => {
                        match self.apply_staged_pairing_update(remote, &mut fence, &update, spoken) {
                            PairingUpdateApplyOutcome::Applied { .. } => {
                                if let Some(client) = held.upgrade() {
                                    self.hooked(|hooks| hooks.told(self, &*remote, &client, update.offer));
                                }
                                if let Some(ns) = update.network_sharing {
                                    let state = remote.remote.network_sharing.clone();
                                    if ns.ack_peer_seq < state.local_seq
                                        || !ns.peer_choice_known
                                        || ns.serving_seq > acked_serving_seq
                                    {
                                        let carrier = held.upgrade().and_then(|c| c.any_standing_carrier());
                                        if !self
                                            .try_sync_network_sharing_step(
                                                remote.server_pin,
                                                carrier,
                                                &mut acked_serving_seq,
                                                &mut cancelled,
                                                Some(&mut interest),
                                            )
                                            .await
                                        {
                                            return Followed::LetGo;
                                        }
                                    }
                                }
                            }
                            PairingUpdateApplyOutcome::RejectedInvalidUpdate => {
                                return Followed::Refused;
                            }
                            PairingUpdateApplyOutcome::RejectedStaleNetwork => {
                                return Followed::Lost;
                            }
                            _ => return Followed::LetGo,
                        }
                    }
                    Err(PairingUpdateStreamError::Lost) => return Followed::Lost,
                    Err(PairingUpdateStreamError::Invalid(_)) => return Followed::Refused,
                },
            }
        }
    }

    /// Allocates the next monotonic sequence number for fencing staged
    /// discovery secret updates (starts at `1`).
    pub fn next_discovery_update_seq(&self) -> u64 {
        self.discovery_update_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Returns the private LAN discovery secret currently held for the
    /// committed, non-revoked Remote named `remote_name`, if any.
    pub fn discovery_secret_for(&self, remote_name: &str) -> Option<DiscoverySecret> {
        let remote = self
            .remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .find(|stored| {
                !stored.uncommitted
                    && stored.remote.status != RemoteStatus::Revoked
                    && stored.remote.name == remote_name
            })
            .cloned()?;
        self.discovery
            .lock()
            .expect("Remote discovery store lock is not poisoned")
            .get(PairingKey::of(&remote))
    }

    /// Applies the optional [`DiscoverySecret`] carried by an authenticated
    /// `Commit` response, fenced by `identity_epoch`,
    /// `(remote.server_pin, remote.generation)`, active withdrawal state, and
    /// monotonic `update_seq`.
    pub fn apply_staged_commit_discovery(
        &self,
        remote: &StoredRemote,
        identity_epoch: u64,
        update_seq: u64,
        response: &EnrollmentResponse,
    ) -> DiscoveryApplyOutcome {
        self.apply_discovery_secret(
            remote,
            identity_epoch,
            update_seq,
            response.discovery_secret.as_ref(),
        )
    }

    /// Applies the optional [`DiscoverySecret`] carried by an authenticated
    /// [`PairingUpdate`], fenced by `identity_epoch`,
    /// `(remote.server_pin, remote.generation)`, active withdrawal state, and
    /// monotonic `update_seq`.
    pub fn apply_staged_update_discovery(
        &self,
        remote: &StoredRemote,
        identity_epoch: u64,
        update_seq: u64,
        update: &PairingUpdate,
    ) -> DiscoveryApplyOutcome {
        self.apply_discovery_secret(
            remote,
            identity_epoch,
            update_seq,
            update.discovery_secret.as_ref(),
        )
    }

    fn apply_discovery_secret(
        &self,
        remote: &StoredRemote,
        identity_epoch: u64,
        update_seq: u64,
        secret: Option<&DiscoverySecret>,
    ) -> DiscoveryApplyOutcome {
        let _changing = self.changing();
        if self.identity_epoch.load(Ordering::Acquire) != identity_epoch {
            return DiscoveryApplyOutcome::RejectedStaleIdentity;
        }
        if self
            .withdrawing
            .lock()
            .expect("withdrawing Remote lock is not poisoned")
            .contains_key(&PairingKey::of(remote))
        {
            return DiscoveryApplyOutcome::RejectedWithdrawing;
        }
        let current = {
            let remotes = self
                .remotes
                .read()
                .expect("Remote record lock is not poisoned");
            remotes
                .iter()
                .find(|stored| !stored.uncommitted && same_pairing(stored, remote))
                .map(|stored| (stored.remote.name.clone(), stored.remote.status))
        };
        let Some((current_name, status)) = current else {
            return DiscoveryApplyOutcome::RejectedStalePairing;
        };
        if status == RemoteStatus::Revoked {
            return DiscoveryApplyOutcome::RejectedRevoked;
        }
        let local_identity_pin = self
            .identity
            .fingerprint()
            .ok()
            .flatten()
            .and_then(|hex| Fingerprint::from_hex(&hex).ok());
        let key = PairingKey::of(remote);
        self.apply_discovery_secret_locked(
            &current_name,
            key,
            local_identity_pin,
            update_seq,
            secret,
        )
    }

    fn apply_discovery_secret_locked(
        &self,
        remote_name: &str,
        key: PairingKey,
        local_identity_pin: Option<Fingerprint>,
        update_seq: u64,
        secret: Option<&DiscoverySecret>,
    ) -> DiscoveryApplyOutcome {
        let (previous_secret, outcome) = {
            let mut store = self
                .discovery
                .lock()
                .expect("Remote discovery store lock is not poisoned");
            let previous = store.get(key);
            let outcome = store.apply(remote_name, key, local_identity_pin, update_seq, secret);
            (previous, outcome)
        };
        if matches!(
            outcome,
            DiscoveryApplyOutcome::Cleared | DiscoveryApplyOutcome::PersistFailed
        ) || (outcome == DiscoveryApplyOutcome::Applied && previous_secret.as_ref() != secret)
        {
            self.lan_discovery_cache
                .on_remote_membership_change(key.0, key.1);
            self.note_discovery_eligibility_change();
        }
        outcome
    }

    /// Matches an observed 53-byte DNS-SD instance label against all committed,
    /// non-revoked, non-withdrawing Remotes that hold a private [`DiscoverySecret`].
    ///
    /// Matching is case-insensitive, constant-time on the 16-byte keyed BLAKE3
    /// tag, and NEVER falls back to matching by serving fingerprint alone.
    pub fn match_discovery_instance(&self, instance_name: &str) -> Vec<MatchedRemoteDiscovery> {
        let Ok(parsed) = DiscoveryInstance::parse(instance_name) else {
            return Vec::new();
        };
        let candidates: Vec<(String, PairingKey)> = {
            let withdrawing = self
                .withdrawing
                .lock()
                .expect("withdrawing Remote lock is not poisoned");
            self.remotes
                .read()
                .expect("Remote record lock is not poisoned")
                .iter()
                .filter(|stored| {
                    !stored.uncommitted
                        && stored.remote.status != RemoteStatus::Revoked
                        && !withdrawing.contains_key(&PairingKey::of(stored))
                })
                .map(|stored| (stored.remote.name.clone(), PairingKey::of(stored)))
                .collect()
        };
        let discovery = self
            .discovery
            .lock()
            .expect("Remote discovery store lock is not poisoned");
        let mut matched = Vec::new();
        for (remote_name, key) in candidates {
            let secret = discovery.get(key);
            if parsed.matches_option(&key.0, secret.as_ref()) {
                matched.push(MatchedRemoteDiscovery {
                    remote_name,
                    server_pin: key.0,
                    generation: key.1,
                    nonce: parsed.nonce(),
                    ephemeral_srv_target: parsed.ephemeral_srv_target(),
                });
            }
        }
        matched
    }

    /// Whether this redeemer currently holds at least one committed,
    /// non-revoked, non-withdrawing paired Remote with a private
    /// [`DiscoverySecret`] — INCLUDING Remotes whose last authenticated
    /// `PairingUpdate` reported `DirectListenerOffer::Closed` (ADR-0120).
    ///
    /// Browsers use this to decide whether browsing should be active, ensuring
    /// browsing runs independently of local serving and never acts as a nearby
    /// unpaired-device picker.
    pub fn has_discovery_eligible_remotes(&self) -> bool {
        if !self.lan_discovery_cache.is_policy_enabled() {
            return false;
        }
        let candidates: Vec<PairingKey> = {
            let withdrawing = self
                .withdrawing
                .lock()
                .expect("withdrawing Remote lock is not poisoned");
            self.remotes
                .read()
                .expect("Remote record lock is not poisoned")
                .iter()
                .filter(|stored| {
                    !stored.uncommitted
                        && stored.remote.status != RemoteStatus::Revoked
                        && !withdrawing.contains_key(&PairingKey::of(stored))
                })
                .map(PairingKey::of)
                .collect()
        };
        let discovery = self
            .discovery
            .lock()
            .expect("Remote discovery store lock is not poisoned");
        candidates
            .into_iter()
            .any(|key| discovery.get(key).is_some())
    }

    /// Matches `observed` against paired Remotes' private discovery secrets
    /// and admits any eligible, on-link, interface-confined, non-proxied
    /// candidates into the memory-only [`LanDiscoveryCache`].
    pub fn ingest_lan_discovery(&self, observed: &ObservedLanService) -> LanDiscoveryIngestOutcome {
        self.ingest_lan_discovery_at(observed, tokio::time::Instant::now())
    }

    /// Like [`Self::ingest_lan_discovery`], using an explicit timestamp `now`
    /// for deterministic clock tests.
    pub fn ingest_lan_discovery_at(
        &self,
        observed: &ObservedLanService,
        now: tokio::time::Instant,
    ) -> LanDiscoveryIngestOutcome {
        if observed.ttl.is_zero() {
            return self.lan_discovery_cache.ingest_matched(
                observed,
                &[],
                self.timings.direct_address_policy,
                &self.direct_proxies,
                now,
            );
        }
        let matched = self.match_discovery_instance(&observed.instance_name);
        self.lan_discovery_cache.ingest_matched(
            observed,
            &matched,
            self.timings.direct_address_policy,
            &self.direct_proxies,
            now,
        )
    }

    /// Returns currently fresh, non-proxied, interface-confined LAN discovery
    /// candidates cached in memory for `remote`, newest first.
    pub fn fresh_lan_candidates_for(&self, remote: &StoredRemote) -> Vec<LanDiscoveryCandidate> {
        self.fresh_lan_candidates_for_at(remote, tokio::time::Instant::now())
    }

    /// Like [`Self::fresh_lan_candidates_for`], using an explicit timestamp
    /// `now` for deterministic clock tests.
    pub fn fresh_lan_candidates_for_at(
        &self,
        remote: &StoredRemote,
        now: tokio::time::Instant,
    ) -> Vec<LanDiscoveryCandidate> {
        self.lan_discovery_cache.candidates_for(
            remote.server_pin,
            remote.generation,
            &self.direct_proxies,
            now,
        )
    }

    /// Builds the prioritized [`crate::StagedDialInput`] for `remote`,
    /// combining WSL preference, recent direct successes, fresh memory-only
    /// LAN discovery candidates, unproven saved ways, and Relays.
    ///
    /// When `remote.direct_ways_suspended()` is `true`, saved manual/automatic
    /// direct ways and hostnames are excluded while fresh LAN candidates remain
    /// eligible for bounded recovery.
    pub fn staged_dial_input_for(&self, remote: &StoredRemote) -> crate::StagedDialInput {
        let lan = self.fresh_lan_candidates_for(remote);
        crate::StagedDialInput::from_remote_and_lan(remote, lan, self.timings.direct_address_policy)
    }

    /// Triggers ONE coalesced bounded direct upgrade attempt during active
    /// Relay use when fresh LAN candidates are available for `remote_name`
    /// (Spec #1168, ADR-0120).
    ///
    /// Never probes idle remotes (returns `false` unless an existing client
    /// has a standing Relay connection and no standing direct connection).
    /// Existing streams on the Relay drain naturally; a winning LAN carrier is
    /// installed ephemerally for future requests and NEVER persisted to
    /// `remotes.json`.
    pub fn trigger_lan_upgrade_on_active_relay(&self, remote_name: &str) -> bool {
        if self.is_low_data_mode() || self.is_backgrounded() {
            return false;
        }
        let Some(remote) = self
            .remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .find(|stored| {
                !stored.uncommitted
                    && stored.remote.name == remote_name
                    && stored.remote.status != RemoteStatus::Revoked
            })
            .cloned()
        else {
            return false;
        };
        if self.is_withdrawing(&remote) {
            return false;
        }
        let client = self
            .remote_clients
            .lock()
            .expect("Remote client lock is not poisoned")
            .get(remote_name)
            .and_then(Weak::upgrade);
        let Some(client) = client else {
            return false;
        };
        let lan = self.fresh_lan_candidates_for(&remote);
        if lan.is_empty() {
            return false;
        }
        let dial_input = crate::StagedDialInput::from_remote_and_lan(
            &remote,
            lan,
            self.timings.direct_address_policy,
        );
        let dialling_ways = remote.dialling_order(self.timings.direct_address_policy);
        let relays: Vec<Way> = dialling_ways
            .iter()
            .filter(|way| matches!(way, Way::Relay(_)))
            .cloned()
            .collect();
        let on_upgraded = self.connection_upgraded_hook(&remote);
        client.retry_direct_on_changed_offer_with_lan(crate::ChangedOfferRetryRequest {
            dial_input,
            relayed: relays,
            protocol: self.protocol,
            resolver: Arc::clone(&self.host_resolver),
            limits: self.direct_dial_limits,
            on_success: None,
            on_upgraded: Some(on_upgraded),
        })
    }

    /// Executes ONE coalesced bounded recovery probe for a Remote whose direct
    /// ways are suspended (`StoredListenerState::Closed`), using ONLY fresh
    /// matched interface-confined LAN discovery candidates (ADR-0120, #1174).
    ///
    /// Guarantees:
    /// - NEVER dials saved manual IPs, saved automatic IPs, saved hostnames,
    ///   or any HTTP proxy.
    /// - Coalesces concurrent recovery attempts per Remote within the shared
    ///   4-attempt cap, 250 ms stagger, 3 s per-attempt timeout, and 10 s
    ///   overall deadline.
    /// - Requires a fresh full pinned PQ mTLS 1.3 handshake AND a compatible
    ///   authenticated 2xx `GET /health` response on that very connection.
    /// - Keeps wrong-pin/failed-proof failures strictly attempt-local (never
    ///   revokes trust). Only an authenticated `401` from the pinned server
    ///   records revocation.
    /// - Even after `Proved`, keeps `StoredListenerState::Closed` intact so
    ///   saved manual/automatic ways remain suspended until an authenticated
    ///   `PairingUpdate` confirms reopening, and NEVER persists the LAN
    ///   candidate to `remotes.json`.
    pub async fn probe_suspended_remote_via_lan(
        &self,
        remote_name: &str,
    ) -> LanSuspendedProbeOutcome {
        self.probe_remote_via_lan(remote_name, LanProbeMode::Suspended)
            .await
    }

    /// Shared recovery dispatch invoked by both desktop `LanBrowser` and thin
    /// client `LanDiscoveryController` when a fresh interface-confined LAN
    /// match arrives for `remote_name` (ADR-0120, #1174, #1175, #1177).
    ///
    /// - If the Remote's direct ways are suspended (`Closed`), runs one bounded
    ///   LAN probe in [`LanProbeMode::Suspended`].
    /// - Else if the Remote is actively using a Relay, triggers one coalesced
    ///   background direct retry pass.
    /// - Else if the Remote is [`RemoteStatus::Unavailable`], runs one bounded
    ///   LAN probe in [`LanProbeMode::Unreachable`].
    /// - Never probes idle [`RemoteStatus::Available`] Remotes.
    pub async fn recover_remote_on_lan_match(&self, remote_name: &str) -> LanRecoveryDispatch {
        if self.is_direct_suspended(remote_name) {
            let outcome = self
                .probe_remote_via_lan(remote_name, LanProbeMode::Suspended)
                .await;
            return LanRecoveryDispatch::Probed {
                mode: LanProbeMode::Suspended,
                outcome,
            };
        }
        if self.trigger_lan_upgrade_on_active_relay(remote_name) {
            return LanRecoveryDispatch::ActiveRelayRetryStarted;
        }
        if self.is_remote_unavailable(remote_name) {
            let outcome = self
                .probe_remote_via_lan(remote_name, LanProbeMode::Unreachable)
                .await;
            return LanRecoveryDispatch::Probed {
                mode: LanProbeMode::Unreachable,
                outcome,
            };
        }
        LanRecoveryDispatch::Idle
    }

    fn lan_probe_target(&self, stored: &StoredRemote, mode: LanProbeMode) -> bool {
        if stored.uncommitted || self.is_withdrawing(stored) {
            return false;
        }
        match mode {
            LanProbeMode::Suspended => {
                stored.remote.status != RemoteStatus::Revoked && stored.direct_ways_suspended()
            }
            LanProbeMode::Unreachable => {
                stored.remote.status == RemoteStatus::Unavailable && !stored.direct_ways_suspended()
            }
        }
    }

    /// Shared bounded, coalesced, interface-confined LAN recovery probe for
    /// both [`LanProbeMode::Suspended`] and [`LanProbeMode::Unreachable`].
    pub async fn probe_remote_via_lan(
        &self,
        remote_name: &str,
        mode: LanProbeMode,
    ) -> LanSuspendedProbeOutcome {
        let Some(remote) = self
            .remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .find(|stored| stored.remote.name == remote_name && self.lan_probe_target(stored, mode))
            .cloned()
        else {
            return LanSuspendedProbeOutcome::NotEligible;
        };
        let lan_candidates = self.fresh_lan_candidates_for(&remote);
        if lan_candidates.is_empty() {
            return LanSuspendedProbeOutcome::NoFreshCandidates;
        }
        let Ok(client) = self.pairing_client(&remote).await else {
            return LanSuspendedProbeOutcome::NotEligible;
        };
        if mode == LanProbeMode::Unreachable {
            let dial_input = self.staged_dial_input_for(&remote);
            let active_relays: Vec<Way> = remote
                .dialling_order(self.timings.direct_address_policy)
                .into_iter()
                .filter(|way| matches!(way, Way::Relay(_)))
                .collect();
            if client.has_standing_direct_for_input(&dial_input)
                || client.has_standing_relay(&active_relays)
            {
                return LanSuspendedProbeOutcome::NotEligible;
            }
        }

        // Coalesce concurrent recovery probes for this Remote: only ONE bounded
        // probe runs at a time per client. If a fresh LAN match arrives
        // mid-probe (for example IPv4/IPv6 or a second interface delivered
        // separately), latch ONE coalesced follow-up pass so the newer
        // candidate is not lost if the current pass fails.
        struct LanProbeGuard {
            state: Arc<StdMutex<crate::client::SuspendedLanProbeState>>,
            released: bool,
        }
        impl Drop for LanProbeGuard {
            fn drop(&mut self) {
                if self.released {
                    return;
                }
                let mut state = self
                    .state
                    .lock()
                    .expect("LAN probe state lock is not poisoned");
                state.in_flight = false;
                state.pending_followup = false;
            }
        }
        {
            let mut state = client
                .suspended_lan_probe
                .lock()
                .expect("LAN probe state lock is not poisoned");
            if state.in_flight {
                state.pending_followup = true;
                return LanSuspendedProbeOutcome::AlreadyInFlight;
            }
            state.in_flight = true;
            state.pending_followup = false;
        }
        let mut probe_guard = LanProbeGuard {
            state: Arc::clone(&client.suspended_lan_probe),
            released: false,
        };

        let mut client_interest = client.interest.subscribe();
        let mut followup_used = false;
        let mut current_remote = remote;
        let mut current_candidates = lan_candidates;

        loop {
            let probe_fence = self.promotion_fence(&current_remote);
            let observation = client.next_observation();
            let deadline = tokio::time::Instant::now() + client.dialer.handshake_timeout;
            let (wanted_tx, wanted_rx) = watch::channel(());

            let permits = client
                .direct_attempt_permits(self.direct_dial_limits.max_concurrent_direct_attempts);
            let pass_remote = current_remote.clone();
            let pass_candidates = current_candidates;
            let probing = async {
                let winner = crate::dial_staged_input_with_permits(
                    crate::StagedDialInput::lan_only(pass_candidates),
                    client.tls.clone(),
                    client.dialer.clone(),
                    Arc::clone(&self.host_resolver),
                    self.direct_dial_limits,
                    crate::Wanted(wanted_rx),
                    Some(permits),
                )
                .await;
                let winner = match winner {
                    Ok(winner) => winner,
                    Err(failed) => {
                        return LanSuspendedProbeOutcome::Unreached(failed.failures);
                    }
                };
                let Some(lan_key) = winner.lan_candidate else {
                    winner.carrier.give_up();
                    return LanSuspendedProbeOutcome::Unreached(AttemptFailures::default());
                };

                let mut health_req = Request::get("/health")
                    .body(RequestBody::default())
                    .expect("health request is well formed");
                health_req.headers_mut().extend(self.protocol.stated());
                match winner.carrier.clone().send(health_req).await {
                    Ok(response) if response.status() == StatusCode::UNAUTHORIZED => {
                        // Authenticated revocation from the pinned server!
                        let revoked = self.record_authenticated_revocation(
                            &pass_remote,
                            &winner.carrier.server,
                            None,
                            observation,
                        );
                        winner.carrier.give_up();
                        if revoked {
                            self.hooked(|hooks| hooks.refused(self, pass_remote.server_pin));
                        }
                        LanSuspendedProbeOutcome::Revoked
                    }
                    Ok(response)
                        if response.status().is_success()
                            && self.protocol.speaks_with_stated(response.headers()) =>
                    {
                        match small_answer::<PairingHealth>(response).await {
                            Some(health) if self.protocol.speaks_with(health.protocol_version) => {
                                // Fence against identity rotation, wake,
                                // network/policy/interface change, client
                                // replacement, or pairing removal while the
                                // probe was in flight, holding `remotes.read()`
                                // across feed fencing and carrier install.
                                let mut proven_carrier = winner.carrier;
                                proven_carrier.verified_health = Some(Arc::new(health.clone()));
                                let promoted = self.promote_if_fenced(
                                    probe_fence,
                                    &client,
                                    None,
                                    Some(lan_key),
                                    |valid_remote| {
                                        // Fence any active managed pairing feed
                                        // locally BEFORE installing the proven
                                        // ephemeral LAN carrier and reopening
                                        // subscriptions.
                                        if client.has_managed_pairing_feed() {
                                            self.bump_update_stream_generation(probe_fence.key);
                                            client.fence_pairing_feed();
                                        }
                                        // Install ephemerally in memory ONLY;
                                        // NEVER persist ephemeral LAN
                                        // candidates to `remotes.json`.
                                        client
                                            .install_standing_lan(lan_key, proven_carrier.clone());
                                        client.retire_all_standing_except(None, false, true);
                                        valid_remote
                                    },
                                );
                                let Some(promoted) = promoted else {
                                    proven_carrier.give_up();
                                    return LanSuspendedProbeOutcome::Superseded;
                                };
                                let key = probe_fence.key;
                                self.recovered_lan_clients
                                    .lock()
                                    .expect("recovered LAN clients lock is not poisoned")
                                    .insert(key, Arc::clone(&client));
                                let told_after_fence = self.grant_told_epoch(&promoted);
                                let live_grant =
                                    health.grant.grant_spoken_at(health.protocol_version);
                                match mode {
                                    LanProbeMode::Suspended => {
                                        // Saved direct ways remain suspended until an
                                        // authenticated `PairingUpdate` confirms
                                        // reopening; apply live grant and open
                                        // `GET /v1/pairing/updates` over the proved
                                        // LAN carrier immediately.
                                        self.take_up_grant(&promoted, live_grant, told_after_fence);
                                        self.keep_up_with(&promoted, &client);
                                    }
                                    LanProbeMode::Unreachable => {
                                        // Mark Available (without persisting the
                                        // ephemeral LAN way), apply live grant,
                                        // and open `GET /v1/pairing/updates` over it.
                                        if self.record_remote_connection(
                                            &promoted,
                                            RemoteStatus::Available,
                                            Way::Direct(lan_key.tcp_socket_addr()),
                                            None,
                                            observation,
                                        ) {
                                            self.take_up_grant(
                                                &promoted,
                                                live_grant,
                                                told_after_fence,
                                            );
                                            self.keep_up_with(&promoted, &client);
                                        }
                                    }
                                }
                                let _ = self.bump_connection_epoch(key);
                                LanSuspendedProbeOutcome::Proved {
                                    candidate: lan_key,
                                    health: Box::new(health),
                                    carrier: Box::new(proven_carrier),
                                }
                            }
                            _ => {
                                winner.carrier.give_up();
                                LanSuspendedProbeOutcome::IncompatibleOrRejected
                            }
                        }
                    }
                    Ok(_) | Err(_) => {
                        winner.carrier.give_up();
                        LanSuspendedProbeOutcome::IncompatibleOrRejected
                    }
                }
            };

            let (outcome, client_dropped) = tokio::select! {
                biased;
                () = async { while client_interest.changed().await.is_ok() {} } => {
                    drop(wanted_tx);
                    (LanSuspendedProbeOutcome::Superseded, true)
                }
                timed = tokio::time::timeout_at(deadline, probing) => {
                    drop(wanted_tx);
                    (
                        timed.unwrap_or_else(|_| LanSuspendedProbeOutcome::Unreached(AttemptFailures::default())),
                        false,
                    )
                }
            };

            if client_dropped
                || matches!(
                    outcome,
                    LanSuspendedProbeOutcome::Proved { .. } | LanSuspendedProbeOutcome::Revoked
                )
            {
                return outcome;
            }

            // Check `pending_followup` and release `in_flight` under ONE lock
            // so a fresh LAN match arriving at the end of a pass (including a
            // generation-superseded pass while the client is still alive) can
            // never be lost between check and guard Drop (#1174).
            let run_followup = {
                let mut state = client
                    .suspended_lan_probe
                    .lock()
                    .expect("LAN probe state lock is not poisoned");
                if !followup_used && state.pending_followup {
                    state.pending_followup = false;
                    true
                } else {
                    state.in_flight = false;
                    state.pending_followup = false;
                    probe_guard.released = true;
                    false
                }
            };
            if !run_followup {
                return outcome;
            }
            followup_used = true;

            // Re-read current Remote state and latest fresh LAN candidates
            // before starting the single bounded follow-up pass.
            let Some(refreshed_remote) = self
                .remotes
                .read()
                .expect("Remote record lock is not poisoned")
                .iter()
                .find(|stored| {
                    same_pairing(stored, &current_remote) && self.lan_probe_target(stored, mode)
                })
                .cloned()
            else {
                return outcome;
            };
            let refreshed_candidates = self.fresh_lan_candidates_for(&refreshed_remote);
            if refreshed_candidates.is_empty() {
                return outcome;
            }
            current_remote = refreshed_remote;
            current_candidates = refreshed_candidates;
        }
    }

    /// Attaches the offer to pair back, in place of whatever was attached.
    pub fn attach(&self, hooks: Arc<dyn RedeemerHooks>) {
        *self
            .hooks
            .write()
            .expect("redeemer hooks lock is not poisoned") = Some(hooks);
    }

    /// Has the redeemer reach Serving Servers by Relay ways through `relays`:
    /// given once, before it is asked anything.
    pub fn reach_relays_through(&self, relays: Arc<dyn RelayWays>) {
        let _ = self.relays.set(relays);
    }

    /// The Relays the redeemer reaches Relay ways through, as they are given.
    pub fn relays(&self) -> GivenRelays {
        self.relays.clone()
    }

    /// The directory the redeemer keeps its Remotes' records under.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// The Pairing protocol the redeemer speaks.
    pub fn protocol(&self) -> PairingProtocol {
        self.protocol
    }

    /// What the hooks attached, if any, do; nothing where none are.
    fn hooked(&self, act: impl FnOnce(&dyn RedeemerHooks)) {
        let hooks = self
            .hooks
            .read()
            .expect("redeemer hooks lock is not poisoned")
            .clone();
        if let Some(hooks) = hooks {
            act(hooks.as_ref());
        }
    }

    /// Stores what Remotes told that has yet to be stored, waiting for any
    /// in-flight background write to finish, and stops future scheduled writes.
    pub async fn shutdown(&self) {
        self.told.stopped.store(true, Ordering::SeqCst);
        self.clear_all_standing_lan_carriers();
        let controller = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            controller.flush_pending_writes_sync();
        })
        .await;
    }

    /// Synchronously flushes any pending `remotes.json` update writes (and
    /// waits for any in-flight write holding `self.changing`) without stopping
    /// future updates — used when an iPhone app leaves the foreground.
    pub fn flush_pending_writes_sync(&self) {
        let _changing = self.changing();
        if !self.told.unstored.swap(false, Ordering::SeqCst) {
            return;
        }
        if let Err(error) = write_private_json(&self.data_dir.join(REMOTES_FILE), &self.records()) {
            self.told.unstored.store(true, Ordering::SeqCst);
            tracing::warn!("could not flush pending remote records to disk: {error:#}");
        }
    }

    /// Synchronously stops future scheduled writes and flushes any pending
    /// `remotes.json` updates — used on orderly synchronous shutdown (such as
    /// `ThinClient::drop`).
    pub fn shutdown_sync(&self) {
        self.told.stopped.store(true, Ordering::SeqCst);
        self.flush_pending_writes_sync();
    }

    /// The Remote `remote` refused this Server's key, proving its own.
    fn refused_by(&self, remote: &StoredRemote) {
        if self.is_withdrawing(remote) {
            return;
        }
        let first = self
            .revoked_notified
            .lock()
            .expect("revoked notified lock is not poisoned")
            .insert(PairingKey::of(remote));
        if first {
            self.hooked(|hooks| hooks.refused(self, remote.server_pin));
        }
    }

    /// Allocates the next monotonic observation sequence number for fencing
    /// status writes across concurrent requests and probes.
    fn next_observation(&self) -> u64 {
        next_observation(&self.observations)
    }

    /// The currently stored [`RemoteStatus`] of `remote`'s exact Pairing, or
    /// `None` if that Pairing no longer stands.
    fn current_pairing_status(&self, remote: &StoredRemote) -> Option<RemoteStatus> {
        self.remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .find(|stored| same_pairing(stored, remote))
            .map(|stored| stored.remote.status)
    }

    /// Whether this Server is removing `remote`, having asked it to withdraw,
    /// or has removed it: an ask begun while the Pairing stood and refused
    /// after it went here is that removal, and never the Remote's own.
    fn is_withdrawing(&self, remote: &StoredRemote) -> bool {
        let removing = self
            .withdrawing
            .lock()
            .expect("withdrawing Remote lock is not poisoned")
            .contains_key(&PairingKey::of(remote));
        removing
            || !self
                .remotes
                .read()
                .expect("Remote record lock is not poisoned")
                .iter()
                .any(|stored| same_pairing(stored, remote))
    }

    /// What a Remote this Server is removing is refused as, whatever it
    /// answered: one this machine no longer holds, as it will not in a moment.
    fn removed_here() -> PairingFailure {
        PairingFailure::new(
            SessionErrorCode::RemoteNotFound,
            "Remote was removed from this machine",
        )
    }
    /// Retain only a private, short-lived snapshot. No reservation is made
    /// here or on the issuer. Different callers get independent references.
    pub async fn verify_invite(
        &self,
        request: PrepareInviteRequest,
    ) -> Result<shaman_protocol::InviteVerification, PairingFailure> {
        let pin = parse_invite(&request.invite)?.server_pin;
        let snapshot = || {
            let records = self
                .committed_remotes()
                .into_iter()
                .filter(|r| r.fingerprint == pin.to_hex())
                .collect::<Vec<_>>();
            (self.identity_epoch(), records, self.offers_made_to(pin))
        };
        let (epoch, previous, offers) = snapshot();
        let terms = self.prepare_invite(request.clone()).await?;
        let (current, records, now_offers) = snapshot();
        if epoch != current || previous != records || offers != now_offers {
            return Err(Self::changed_remote());
        }
        let expires = tokio::time::Instant::now() + self.timings.invite_review_ttl;
        let reference = Uuid::new_v4();
        let verified = shaman_protocol::InviteVerification {
            reference,
            terms,
            previous,
            replaces_offer: offers.iter().any(|o| !o.withdrawn),
        };
        {
            let mut reviews = self.reviews.lock().unwrap();
            if reviews.len() >= 128 {
                return Err(PairingFailure::new(
                    SessionErrorCode::InvalidInviteWays,
                    "Close another invite review and try again.",
                ));
            }
            reviews.insert(
                reference,
                PrivateReview {
                    epoch,
                    request,
                    verified: verified.clone(),
                    offers,
                    expires,
                },
            );
        }
        let weak = Arc::downgrade(&self.reviews);
        tokio::spawn(async move {
            tokio::time::sleep_until(expires).await;
            if let Some(reviews) = weak.upgrade() {
                reviews.lock().unwrap().remove(&reference);
            }
        });
        Ok(verified)
    }

    pub fn release_invite(&self, reference: Uuid) -> bool {
        self.reviews.lock().unwrap().remove(&reference).is_some()
    }

    /// Runs authenticated `EnrollmentPhase::Prepare` against the Serving Server
    /// without spending the invite or modifying local pairing records, so the
    /// user can review actual proposed access and both sharing choices before
    /// committing or cancelling (#1274, #1292).
    pub async fn prepare_invite(
        &self,
        request: PrepareInviteRequest,
    ) -> std::result::Result<PreparedInvite, PairingFailure> {
        let invite = parse_invite(&request.invite)?;
        self.prepare_parsed_invite(invite, request.ways).await
    }

    /// Runs authenticated `EnrollmentPhase::Prepare` for an already-parsed
    /// `invite` without spending the invite or modifying local pairing records.
    pub async fn prepare_parsed_invite(
        &self,
        invite: ParsedInvite,
        requested_ways: Vec<Way>,
    ) -> std::result::Result<PreparedInvite, PairingFailure> {
        let policy = self.timings.direct_address_policy;
        let offered = policy.sanitize_ways(&invite.ways);
        if offered.is_empty() {
            return Err(PairingFailure::new(
                SessionErrorCode::InvalidInviteWays,
                "This invite offers no usable direct, WSL, or relay way",
            ));
        }
        let chosen = if requested_ways.is_empty() {
            Vec::new()
        } else {
            let chosen = policy.sanitize_ways(&requested_ways);
            if chosen.is_empty() {
                return Err(PairingFailure::new(
                    SessionErrorCode::InvalidInviteWays,
                    "ordered addresses must contain each offered address exactly once",
                ));
            }
            chosen
        };
        let ways = ordered_ways(&offered, &chosen)?;
        let raw_staged: Vec<StagedWay> = if invite.staged_ways.is_empty() {
            ways.iter().filter_map(way_to_default_staged_way).collect()
        } else {
            invite.staged_ways.clone()
        };
        let staged_ways = reorder_staged_ways_to_match(&raw_staged, &ways);
        let identity = self.identity.material().await?;
        let existing = self.network_sharing_for_pin(invite.server_pin);
        let prepare = EnrollmentRequest {
            protocol_version: self.protocol.version,
            phase: EnrollmentPhase::Prepare,
            hostname: None,
            offer: None,
            network_sharing_reviewed: true,
            retained_identity: existing.is_some(),
            network_sharing: None,
            network_sharing_seq: None,
            acked_serving_share: None,
            offer_network_read: None,
            offer_network_sharing: None,
        };
        let (enrolled, _) = dial_enrollment_staged(
            &staged_ways,
            invite.server_pin,
            &invite.token,
            &identity,
            self.way_dialer(invite.server_pin),
            Arc::clone(&self.host_resolver),
            self.direct_dial_limits,
            self.protocol,
            &prepare,
        )
        .await?;
        if !self.protocol.speaks_with(enrolled.protocol_version) {
            return Err(Behind::Server.pairing_refused());
        }
        let supports_review = enrolled.protocol_version >= PAIRING_SHARING_REVIEW_SINCE;
        let retained_identity = existing.is_some() || enrolled.server_retained_identity;
        let existing_local_share = existing.as_ref().map(|state| state.local_share);
        let initial_local_share =
            existing_local_share.unwrap_or(supports_review && !retained_identity);
        let grant = enrolled
            .grant
            .grant_spoken_at(enrolled.protocol_version)
            .map(StatedGrant::from)
            .unwrap_or_default();
        Ok(PreparedInvite {
            hostname: enrolled.hostname,
            fingerprint: invite.server_pin.to_hex(),
            grant,
            serving_share: supports_review.then_some(enrolled.serving_share).flatten(),
            supports_network_sharing_review: supports_review,
            retained_identity,
            existing_local_share,
            initial_local_share,
        })
    }

    /// Consume a review exactly once, including on a stale or refused request.
    pub fn accept_review(
        &self,
        reference: Uuid,
        request: RedeemInviteRequest,
    ) -> Result<
        impl std::future::Future<Output = Result<shaman_protocol::InviteCompletion, PairingFailure>>
        + Send
        + 'static
        + use<>,
        PairingFailure,
    > {
        let review = self
            .reviews
            .lock()
            .unwrap()
            .remove(&reference)
            .ok_or_else(Self::changed_remote)?;
        if review.request.invite != request.invite
            || review.request.ways != request.ways
            || review.expires <= tokio::time::Instant::now()
        {
            return Err(Self::changed_remote());
        }
        let invite = parse_invite(&request.invite)?;
        let redeemer = self.clone();
        Ok(async move {
            let (remote, saved) = redeemer
                .redeem_checked(
                    invite,
                    request,
                    Redemption {
                        replacing: !review.verified.previous.is_empty(),
                        ..Default::default()
                    },
                    Some(review),
                    None,
                )
                .await?;
            redeemer.hooked(|hooks| hooks.redeemed(&redeemer, &remote));
            use shaman_protocol::InviteCompletion;
            Ok(if saved {
                InviteCompletion::Saved(remote)
            } else {
                InviteCompletion::RetrySaving(remote)
            })
        })
    }

    #[cfg(test)]
    async fn redeem_review(
        &self,
        reference: Uuid,
        request: RedeemInviteRequest,
    ) -> Result<shaman_protocol::InviteCompletion, PairingFailure> {
        self.accept_review(reference, request)?.await
    }

    pub async fn redeem_invite(
        &self,
        request: RedeemInviteRequest,
    ) -> std::result::Result<Remote, PairingFailure> {
        let invite = parse_invite(&request.invite)?;
        let remote = self.redeem(invite, request).await?;
        self.hooked(|hooks| hooks.redeemed(self, &remote));
        Ok(remote)
    }

    /// Redeems `invite`, as `request` asks, leaving what became of any offer
    /// to pair back that machine holds here for whoever asked.
    pub async fn redeem(
        &self,
        invite: ParsedInvite,
        request: RedeemInviteRequest,
    ) -> std::result::Result<Remote, PairingFailure> {
        self.redeem_as(invite, request, Redemption::default()).await
    }

    /// Redeems `invite`, as `request` asks, the redeemer naming itself and
    /// treating a Remote of the Invite's key as `redemption` says. Where it
    /// replaces one, the Remotes of that key stand until the new Pairing is
    /// made, and stand again where it is not: nothing of a failed
    /// redemption is kept.
    pub async fn redeem_as(
        &self,
        invite: ParsedInvite,
        request: RedeemInviteRequest,
        redemption: Redemption,
    ) -> std::result::Result<Remote, PairingFailure> {
        self.redeem_checked(invite, request, redemption, None, None)
            .await
            .map(|(remote, _)| remote)
    }
    pub async fn redeem_for_offer(
        &self,
        invite: ParsedInvite,
        request: RedeemInviteRequest,
        redemption: Redemption,
        expected: StatedGrant,
    ) -> Result<Remote, PairingFailure> {
        self.redeem_checked(invite, request, redemption, None, Some(expected))
            .await
            .map(|(remote, _)| remote)
    }
    async fn redeem_checked(
        &self,
        invite: ParsedInvite,
        request: RedeemInviteRequest,
        redemption: Redemption,
        review: Option<PrivateReview>,
        expected: Option<StatedGrant>,
    ) -> Result<(Remote, bool), PairingFailure> {
        let for_offer = expected.is_some();
        let policy = self.timings.direct_address_policy;
        let offered = policy.sanitize_ways(&invite.ways);
        if offered.is_empty() {
            return Err(PairingFailure::new(
                SessionErrorCode::InvalidInviteWays,
                "This invite offers no usable direct, WSL, or relay way",
            ));
        }
        let chosen = if request.ways.is_empty() {
            Vec::new()
        } else {
            let chosen = policy.sanitize_ways(&request.ways);
            if chosen.is_empty() {
                return Err(PairingFailure::new(
                    SessionErrorCode::InvalidInviteWays,
                    "ordered addresses must contain each offered address exactly once",
                ));
            }
            chosen
        };
        let ways = ordered_ways(&offered, &chosen)?;
        let raw_staged: Vec<StagedWay> = if invite.staged_ways.is_empty() {
            ways.iter().filter_map(way_to_default_staged_way).collect()
        } else {
            invite.staged_ways.clone()
        };
        let staged_ways = reorder_staged_ways_to_match(&raw_staged, &ways);
        let initial_direct_ways = StoredDirectWays::from_staged_ways(&staged_ways, policy);
        let replaced = redemption.replacing.then_some(invite.server_pin);
        if let Some(name) = request.name.as_deref() {
            validate_remote_name(name)?;
            self.ensure_remote_name_free(name, Some(invite.server_pin))?;
        }
        let mut offer = if request.pair_back {
            let mut offer = self.new_offer(invite.server_pin, &ways)?;
            if request.pair_back_reviewed {
                let invalid = || {
                    PairingFailure::new(
                        SessionErrorCode::PairBackNotOfferable,
                        "Review reverse permissions and sharing before offering access.",
                    )
                };
                let grant = request
                    .pair_back_grant
                    .as_ref()
                    .and_then(StatedGrant::reviewed_grant)
                    .ok_or_else(invalid)?;
                offer.grant = Some(grant.into());
                offer.network_sharing =
                    Some(request.pair_back_network_sharing.ok_or_else(invalid)?);
                offer.reviewed = true;
            }
            Some(offer)
        } else {
            None
        };
        // Taken before the key is, so a key given up from here on ends this
        // redemption rather than leaving a record made under it.
        let epoch = self.identity_epoch.load(Ordering::Acquire);
        let identity = self.identity.material().await?;
        let redeemer_reviewed =
            redemption.network_sharing_reviewed || request.network_sharing_reviewed;
        let requested_sharing = redemption
            .reviewed_network_sharing
            .or(request.network_sharing);
        // Always honour an explicit `false` (declining/withdrawing sharing)
        // even without preparation so turning sharing off on an already-shared
        // pairing never leaves it shared (#1292).
        let reviewed_sharing = if redeemer_reviewed {
            requested_sharing
        } else if requested_sharing == Some(false) {
            Some(false)
        } else {
            None
        };
        let existing_sharing = self.network_sharing_for_pin(invite.server_pin);
        let prepare = EnrollmentRequest {
            protocol_version: self.protocol.version,
            phase: EnrollmentPhase::Prepare,
            hostname: None,
            offer: None,
            network_sharing_reviewed: redeemer_reviewed,
            retained_identity: existing_sharing.is_some(),
            network_sharing: None,
            network_sharing_seq: None,
            acked_serving_share: None,
            offer_network_read: None,
            offer_network_sharing: None,
        };
        let (enrolled, prepared_identity) = dial_enrollment_staged(
            &staged_ways,
            invite.server_pin,
            &invite.token,
            &identity,
            self.way_dialer(invite.server_pin),
            Arc::clone(&self.host_resolver),
            self.direct_dial_limits,
            self.protocol,
            &prepare,
        )
        .await?;
        if !self.protocol.speaks_with(enrolled.protocol_version) {
            return Err(Behind::Server.pairing_refused());
        }
        let supports_review = enrolled.protocol_version >= PAIRING_SHARING_REVIEW_SINCE;
        // Legacy server (< 162) cannot present reverse pair-back review; clamp
        // the persisted made offer to unreviewed/private so it never activates
        // defaults when the server later upgrades (#1292).
        if let Some(made_offer) = offer.as_mut()
            && !supports_review
        {
            made_offer.grant = Some(crate::protocol::pair_back_terms(false).into());
            made_offer.network_sharing = None;
            made_offer.reviewed = false;
        }
        let grant = enrolled.grant.grant_spoken_at(enrolled.protocol_version);
        if let Some(terms) = expected.as_ref().filter(|terms| *terms != &enrolled.grant) {
            let mut failure = PairingFailure::new(
                SessionErrorCode::PairBackNotOfferable,
                "Reverse permissions changed. Review a fresh invite.",
            );
            failure.reverse_terms = Some(Box::new(shaman_protocol::OfferHeldUp::changed_terms(
                terms,
                &enrolled.grant,
            )));
            return Err(failure);
        }
        if let Some(review) = &review {
            let terms = &review.verified.terms;
            if review.expires <= tokio::time::Instant::now()
                || review.epoch != epoch
                || epoch != self.identity_epoch()
                || terms.hostname != enrolled.hostname
                || terms.existing_local_share != existing_sharing.as_ref().map(|ns| ns.local_share)
                || self.offers_made_to(invite.server_pin) != review.offers
                || terms.grant.grant() != grant
                || terms.supports_network_sharing_review != supports_review
                || terms.serving_share
                    != supports_review.then_some(enrolled.serving_share).flatten()
                || terms.retained_identity
                    != (existing_sharing.is_some() || enrolled.server_retained_identity)
            {
                return Err(Self::changed_remote());
            }
        }
        let name = request.name.unwrap_or(enrolled.hostname).trim().to_owned();
        validate_remote_name(&name)?;
        self.ensure_remote_name_free(&name, Some(invite.server_pin))?;
        let acked_serving_share = redemption
            .acked_serving_share
            .or(request.acked_serving_share)
            .or(enrolled.serving_share);
        let network_sharing = apply_redemption_sharing(
            existing_sharing.clone(),
            reviewed_sharing,
            enrolled.protocol_version,
        );
        let commit_share = supports_review.then_some(network_sharing.local_share);
        let commit_share_seq = supports_review.then_some(network_sharing.local_seq);
        let commit_acked_serving_share = supports_review
            .then_some(acked_serving_share)
            .flatten()
            .filter(|_| redeemer_reviewed);
        let (offer_network_read, offer_network_sharing) = match offer.as_ref() {
            Some(offer) if offer.reviewed && supports_review => (
                Some(
                    offer
                        .grant
                        .as_ref()
                        .and_then(StatedGrant::grant)
                        .is_some_and(|g| g.reads_network()),
                ),
                offer.network_sharing,
            ),
            _ => (None, None),
        };
        let mut remote = Remote {
            edit_revision: Uuid::new_v4(),
            name: name.clone(),
            fingerprint: invite.server_pin.to_hex(),
            ways,
            status: RemoteStatus::Available,
            icon: review
                .as_ref()
                .and_then(|v| v.verified.previous.first()?.icon.clone()),
            capabilities: None,
            posture_ceiling: None,
            identity: Some(saved_identity_details(&prepared_identity)),
            network_sharing,
        };
        remote.hear_grant(grant);
        // Stored ahead of the commit, marked uncommitted, so in-flight
        // pair-back tellings from the Serving Server recognize the new offer
        // while keeping it hidden from users and leaving whatever it replaces
        // standing until the commit lands. If Commit fails or is uncertain,
        // rollback discards it immediately; if this process stops mid-Commit,
        // startup `drop_uncommitted` discards it cleanly (ADR-0066 as amended
        // by #1171).
        let offer_id = offer.as_ref().map(|offer| offer.id);
        struct ReverseCommit<'a>(&'a StdMutex<HashSet<Uuid>>, Uuid);
        impl Drop for ReverseCommit<'_> {
            fn drop(&mut self) {
                self.0.lock().unwrap().remove(&self.1);
            }
        }
        let _reverse = for_offer.then(|| {
            self.reverse_commits
                .lock()
                .unwrap()
                .insert(remote.edit_revision);
            ReverseCommit(&self.reverse_commits, remote.edit_revision)
        });
        let generation = self.persist_remote(ProvisionalRemote {
            remote: &remote,
            server_pin: invite.server_pin,
            offer,
            replaced,
            epoch,
            direct_ways: initial_direct_ways,
            review: review.as_ref(),
        })?;

        // Dropping the future on timeout must remove only this provisional
        // generation. A manual pairing may already have won under the same name.
        struct PendingCommit<'a>(&'a Redeemer, Option<u64>);
        impl Drop for PendingCommit<'_> {
            fn drop(&mut self) {
                if let Some(generation) = self.1 {
                    self.0.rollback_remote(generation);
                }
            }
        }
        let mut pending = PendingCommit(self, Some(generation));
        let send_share = redeemer_reviewed || reviewed_sharing == Some(false);
        let commit = EnrollmentRequest {
            protocol_version: self.protocol.version,
            phase: EnrollmentPhase::Commit,
            hostname: Some(redemption.peer_name.unwrap_or_else(machine_hostname)),
            offer: offer_id,
            network_sharing_reviewed: redeemer_reviewed,
            retained_identity: existing_sharing.is_some(),
            network_sharing: commit_share.filter(|_| send_share),
            network_sharing_seq: commit_share_seq.filter(|_| send_share),
            acked_serving_share: commit_acked_serving_share.filter(|_| redeemer_reviewed),
            offer_network_read,
            offer_network_sharing,
        };
        let (enrolled, committed_identity) = match dial_enrollment_staged(
            &staged_ways,
            invite.server_pin,
            &invite.token,
            &identity,
            self.way_dialer(invite.server_pin),
            Arc::clone(&self.host_resolver),
            self.direct_dial_limits,
            self.protocol,
            &commit,
        )
        .await
        {
            Ok(enrolled) => enrolled,
            Err(error) => {
                drop(pending);
                if error.code == SessionErrorCode::PairingOutcomeUnknown
                    && let Some(old) = review.as_ref().and_then(|v| v.verified.previous.first())
                {
                    // Standing is useful, but cannot establish this attempt's outcome.
                    let redeemer = self.clone();
                    let name = old.name.clone();
                    tokio::spawn(async move {
                        let _ = redeemer.probe_remote(&name).await;
                    });
                }
                return Err(error);
            }
        };
        pending.1 = None;
        // Install the exact confirmed grant, identity and sharing agreement
        // together. A failed write must leave all three available for retry.
        remote.hear_grant(enrolled.grant.grant_spoken_at(enrolled.protocol_version));
        remote.identity = Some(saved_identity_details(&committed_identity));
        if enrolled.protocol_version >= NETWORK_SHARING_SINCE
            && let Some(ns) = enrolled.network_sharing
        {
            remote
                .network_sharing
                .apply_remote_choice(ns.serving_share, ns.serving_seq);
            remote.network_sharing.apply_ack(ns.ack_peer_seq);
        }
        let (replaced, saved) =
            self.committed(generation, invite.server_pin, epoch, &remote, for_offer)?;
        let committed_stored = self
            .remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .find(|stored| {
                stored.generation == generation && stored.server_pin == invite.server_pin
            })
            .cloned();
        if let Some(committed_stored) = committed_stored {
            let seq = self.next_discovery_update_seq();
            let _ = self.apply_staged_commit_discovery(&committed_stored, epoch, seq, &enrolled);
        }
        if !for_offer {
            self.keep_only_offer(invite.server_pin, offer_id);
        }
        for replaced in &replaced {
            self.forget_client(&replaced.remote.name);
            self.forget_pairing_epochs(replaced);
            self.hooked(|hooks| hooks.forgotten(self, replaced));
        }
        Ok((remote, saved))
    }

    /// Drops every Remote whose redemption was caught before its commit
    /// landed, as every holder — Server and thin Client alike — does as it
    /// opens: any provisional Remote and its provisional pair-back offer go,
    /// while whatever that redemption would have replaced still stands. They
    /// are dropped whether or not that can be stored, as
    /// [`Self::change_remotes_done`] says. Answers whether any was dropped.
    pub fn drop_uncommitted(&self) -> bool {
        let dropped = self.change_remotes_done(|remotes| {
            remotes.retain(|stored| !stored.uncommitted);
        });
        if dropped {
            self.note_pairing_change();
        }
        dropped
    }

    pub fn list_remotes(&self) -> Vec<Remote> {
        self.committed_remotes()
    }

    /// Provisional records are private to the enrolment and offer handlers.
    pub fn committed_remotes(&self) -> Vec<Remote> {
        self.remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .filter(|stored| !stored.uncommitted)
            .map(|stored| stored.remote.clone())
            .collect()
    }

    /// The Remotes this Server is paired with, in the order paired, each
    /// with the generation of its Pairing: which of those made since this
    /// Server started it is, none for one it started with.
    pub fn remote_pairings(&self) -> Vec<(Remote, u64)> {
        self.remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .map(|stored| (stored.remote.clone(), stored.generation))
            .collect()
    }

    /// The generation of the last Pairing made: every Pairing made after
    /// this answers has a later one.
    pub fn pairings_made(&self) -> u64 {
        self.pairings_made.load(Ordering::Acquire)
    }

    /// Asks the Remote `name` whether it answers, and as what: a request
    /// awaiting its answer as any carried to it does, refused at once where
    /// as many await it as may.
    pub async fn probe_remote(
        &self,
        name: &str,
    ) -> std::result::Result<RemoteHealth, PairingFailure> {
        self.probe_remote_with_facts(name)
            .await
            .map(|probe| probe.health)
    }

    /// Like [`Self::probe_remote`], returning [`RemoteProbe`] so internal
    /// callers can inspect attempt-scoped wrong-pin / unsupported-strategy
    /// facts without conflating them with an authenticated revocation.
    pub async fn probe_remote_with_facts(
        &self,
        name: &str,
    ) -> std::result::Result<RemoteProbe, PairingFailure> {
        let remote = self.stored_remote(name)?;
        let _awaiting = self.await_answer(name, 0)?;
        let started = self.next_observation();
        match self.probe_remote_connection_with_facts(&remote).await {
            Ok(health) => Ok(RemoteProbe::answered(health)),
            // Unavailable as any Remote no way reaches is — including wrong-pin
            // or unsupported-identity attempts, which never revoke a Pairing —
            // saying why where its user can do something about it.
            Err(ProbeConnectionError::Unreached(failures)) => {
                let failure = remote_unreached_failure(&failures);
                let wrong_pin = matches!(failures.primary(), PrimaryUnreached::WrongPin);
                let health = RemoteHealth {
                    protocol_version: None,
                    status: RemoteStatus::Unavailable,
                    unreachable: failure.unreachable,
                    host: None,
                    wrong_pin,
                };
                self.record_remote_status(&remote, health.status, started);
                Ok(RemoteProbe {
                    health,
                    wrong_pin_on_wsl: failures.wrong_pin_on_wsl,
                })
            }
            Err(ProbeConnectionError::Failure(error))
                if matches!(
                    error.code,
                    SessionErrorCode::PairingConnectionFailed | SessionErrorCode::RelayCapReached
                ) =>
            {
                let health = RemoteHealth {
                    protocol_version: None,
                    status: RemoteStatus::Unavailable,
                    unreachable: error.unreachable,
                    host: None,
                    wrong_pin: false,
                };
                self.record_remote_status(&remote, health.status, started);
                Ok(RemoteProbe::answered(health))
            }
            Err(ProbeConnectionError::Failure(error)) => Err(error),
        }
    }

    /// The task belongs to the server. Dropping even the first HTTP request
    /// does not cancel work another window can join or inspect later.
    pub async fn check_connectivity(
        &self,
        name: &str,
    ) -> std::result::Result<RemoteHealth, PairingFailure> {
        self.check_with_deadline(name, DEFAULT_CHECK_DEADLINE).await
    }

    /// A check whose Remote's ways or whose network changed under it says
    /// nothing of either as they stand now, so it is made again within the
    /// one `deadline`, for as long as the Pairing it was asked of stands.
    async fn check_with_deadline(
        &self,
        name: &str,
        deadline: std::time::Duration,
    ) -> std::result::Result<RemoteHealth, PairingFailure> {
        let ends = tokio::time::Instant::now() + deadline;
        let mut remote = self.stored_remote(name)?;
        let asked = PairingKey::of(&remote);
        loop {
            let left = ends.saturating_duration_since(tokio::time::Instant::now());
            if let Some(answer) = self.check_as_it_stands(remote, left).await {
                return answer;
            }
            remote = self.stored_remote(name)?;
            if PairingKey::of(&remote) != asked || tokio::time::Instant::now() >= ends {
                return Err(PairingFailure::new(
                    SessionErrorCode::PairingConnectionFailed,
                    "Connectivity check expired.",
                ));
            }
        }
    }

    /// Checks `remote` by its ways and over the network as both stand now,
    /// joining a check of the same already under way: none where either
    /// changed before it was done.
    async fn check_as_it_stands(
        &self,
        remote: StoredRemote,
        deadline: std::time::Duration,
    ) -> Option<std::result::Result<RemoteHealth, PairingFailure>> {
        let key = PairingKey::of(&remote);
        let network = self.network_generation();
        let mut answer = {
            let mut checks = self.checks.lock().unwrap();
            if let Some(check) = checks
                .get(&key)
                .filter(|c| c.network == network && c.ways == remote.remote.ways)
            {
                check.answer.clone()
            } else {
                let (tx, rx) = tokio::sync::watch::channel(None);
                let (cancel, cancelled) = tokio::sync::oneshot::channel();
                checks.insert(
                    key,
                    PendingCheck {
                        _cancel: cancel,
                        network,
                        ways: remote.remote.ways.clone(),
                        answer: rx.clone(),
                    },
                );
                let owner = self.clone();
                tokio::spawn(async move {
                    let result = tokio::select! {
                        biased;
                        _=cancelled=>return,
                        result=owner.test_ways(&remote,DEFAULT_CHECK_MAX_CONCURRENT_DIRECT,deadline)=>result,
                    };
                    let records = owner.remotes.read().unwrap();
                    let mut checks = owner.checks.lock().unwrap();
                    if !checks
                        .get(&key)
                        .is_some_and(|check| check.answer.same_channel(&rx))
                    {
                        return;
                    }
                    checks.remove(&key);
                    let Some(current) = records.iter().find(|record| {
                        PairingKey::of(record) == key && record.remote.ways == remote.remote.ways
                    }) else {
                        return;
                    };
                    if network != owner.network_generation() {
                        return;
                    }
                    let WayResults {
                        standings: results,
                        unreachable,
                    } = match result {
                        Ok(results) => results,
                        Err(failure) => {
                            let _ = tx.send(Some(Err(failure)));
                            return;
                        }
                    };
                    let answered = results.iter().any(|(_, s)| *s == WayStanding::Answering);
                    let health = RemoteHealth {
                        status: if answered {
                            RemoteStatus::Available
                        } else {
                            RemoteStatus::Unavailable
                        },
                        wrong_pin: results.iter().any(|(_, s)| *s == WayStanding::WrongPin),
                        host: None,
                        protocol_version: None,
                        unreachable: if answered { None } else { unreachable },
                    };
                    owner.completed_checks.lock().unwrap().insert(
                        key,
                        CheckEvidence {
                            at: std::time::Instant::now(),
                            outcomes: results
                                .iter()
                                .map(|(_, standing)| match standing {
                                    WayStanding::Answering => shaman_protocol::WayCheck::Answered,
                                    WayStanding::WrongPin => {
                                        shaman_protocol::WayCheck::WrongIdentity
                                    }
                                    WayStanding::NotAnswering => {
                                        shaman_protocol::WayCheck::NoAnswer
                                    }
                                    WayStanding::NotDialled => shaman_protocol::WayCheck::Skipped,
                                })
                                .collect(),
                        },
                    );
                    // Record under the pairing read lock so a reused name
                    // cannot inherit the completion in its history.
                    let reason = if health.wrong_pin {
                        shaman_protocol::RemoteDiagnosticReason::WrongIdentity
                    } else if health.status == RemoteStatus::Unavailable {
                        shaman_protocol::RemoteDiagnosticReason::StalePath
                    } else {
                        shaman_protocol::RemoteDiagnosticReason::None
                    };
                    owner.connectivity_history.lock().unwrap().record_event(
                        &current.remote.name,
                        shaman_protocol::ConnectivityHistoryEvent::outgoing(
                            shaman_protocol::ConnectivityTransitionKind::CheckCompleted,
                        )
                        .with_reason(reason),
                        owner.history_now_ms(),
                    );
                    owner
                        .connectivity_changes
                        .send_modify(|seq| *seq = seq.wrapping_add(1));
                    let _ = tx.send(Some(Ok(health)));
                });
                checks[&key].answer.clone()
            }
        };
        let _ = answer.changed().await;
        answer.borrow_and_update().clone()
    }

    /// Asks the Remote `name` whether it answers by each of its ways alone,
    /// bounded by the shared Phase 1 Check connectivity limits (at most 4
    /// concurrent direct attempts, 10 s overall deadline) on an isolated
    /// diagnostic client so live work carriers are never disturbed
    /// (Spec #1168 Phase 1, ADR-0124, #1176).
    /// Nothing is recorded of what answered.
    pub async fn probe_ways(
        &self,
        name: &str,
    ) -> std::result::Result<Vec<(Way, WayStanding)>, PairingFailure> {
        self.probe_ways_bounded(
            name,
            DEFAULT_CHECK_MAX_CONCURRENT_DIRECT,
            DEFAULT_CHECK_DEADLINE,
        )
        .await
    }

    /// Bounded connectivity check over each way of Remote `name` alone, using
    /// an isolated diagnostic [`PairingHttpClient`] so active session/work
    /// transports are never disturbed, gating direct ways to at most
    /// `max_concurrent_direct` simultaneous attempts and capping total wall
    /// time at `deadline`.
    pub async fn probe_ways_bounded(
        &self,
        name: &str,
        max_concurrent_direct: usize,
        deadline: std::time::Duration,
    ) -> std::result::Result<Vec<(Way, WayStanding)>, PairingFailure> {
        let remote = self.stored_remote(name)?;
        let results = self
            .test_ways(&remote, max_concurrent_direct, deadline)
            .await?;
        if self.stored_remote(name).is_ok_and(|current| {
            PairingKey::of(&current) == PairingKey::of(&remote)
                && current.remote.ways == remote.remote.ways
        }) {
            self.note_explicit_check_completed(name);
        }
        Ok(results.standings)
    }

    async fn test_ways(
        &self,
        remote: &StoredRemote,
        max_concurrent_direct: usize,
        deadline: std::time::Duration,
    ) -> std::result::Result<WayResults, PairingFailure> {
        // All attempts share the same absolute deadline, including identity setup.
        // A slow attempt times out individually without dropping its siblings.
        let deadline_at = tokio::time::Instant::now() + deadline;
        let Ok(identity) = tokio::time::timeout_at(deadline_at, self.identity.material()).await
        else {
            return Ok(WayResults {
                standings: remote
                    .remote
                    .ways
                    .iter()
                    .cloned()
                    .map(|way| (way, WayStanding::NotDialled))
                    .collect(),
                unreachable: None,
            });
        };
        let identity = identity?;
        let tls = self
            .pinned_tls(remote, &identity)
            .map_err(internal_pairing_failure)?;
        let client = Arc::new(PairingHttpClient {
            generation: remote.generation,
            health_protocol: Some(self.protocol),
            observations: Arc::clone(&self.observations),
            ..PairingHttpClient::asking_over(tls, self.way_dialer(remote.server_pin))
        });
        let protocol = self.protocol;
        let resolver = Arc::clone(&self.host_resolver);
        let mut dial_limits = self.direct_dial_limits;
        // Each hostname holds one permit, including while trying its resolved addresses.
        dial_limits.max_concurrent_direct_attempts = 1;
        dial_limits.direct_attempt_timeout = dial_limits.direct_attempt_timeout.min(deadline);
        let direct_budget = Arc::new(tokio::sync::Semaphore::new(max_concurrent_direct.max(1)));
        let probes = remote.remote.ways.iter().map(|way| {
            let client = Arc::clone(&client);
            let direct_budget = Arc::clone(&direct_budget);
            let resolver = Arc::clone(&resolver);
            async move {
                if !client.dialer.dials(way) {
                    return ((way.clone(), WayStanding::NotDialled), None);
                }
                let _permit = if matches!(way, Way::Direct(_) | Way::Hostname { .. }) {
                    match tokio::time::timeout_at(deadline_at, direct_budget.acquire_owned()).await
                    {
                        Ok(Ok(permit)) => Some(permit),
                        _ => return ((way.clone(), WayStanding::NotAnswering), None),
                    }
                } else {
                    None
                };
                let asking = || {
                    let mut request = Request::get("/health")
                        .body(RequestBody::default())
                        .expect("a health check is well formed");
                    request.headers_mut().extend(protocol.stated());
                    request
                };
                let judge = |answer: std::result::Result<Answer, Unanswered>| async {
                    match answer {
                        Ok(response) if response.status().is_success() => {
                            match small_answer::<PairingHealth>(response).await {
                                Some(_) => WayAttempt::Answered(()),
                                None => WayAttempt::TryNext,
                            }
                        }
                        // The way reaches the Serving Server, which
                        // refused one side as behind: that is the
                        // Remote's standing, not the way's.
                        Ok(response) if response.status() == StatusCode::CONFLICT => {
                            match small_answer::<SessionError>(response).await {
                                Some(error) if behind_status(error.code).is_some() => {
                                    WayAttempt::Answered(())
                                }
                                _ => WayAttempt::TryNext,
                            }
                        }
                        Ok(_) | Err(_) => WayAttempt::TryNext,
                    }
                };
                let probe_result = if let Some(staged) = way_to_default_staged_way(way)
                    && matches!(way, Way::Hostname { .. })
                {
                    let input =
                        crate::StagedDialInput::from_staged_ways_and_lan(&[staged], Vec::new());
                    tokio::time::timeout_at(
                        deadline_at,
                        first_answer_staged_with_policy(
                            &client,
                            &input,
                            &resolver,
                            dial_limits,
                            DeliveryPolicy::Repeatable,
                            None,
                            asking,
                            judge,
                        ),
                    )
                    .await
                } else {
                    tokio::time::timeout_at(
                        deadline_at,
                        first_answer(&client, std::slice::from_ref(way), asking, judge),
                    )
                    .await
                };
                let (standing, reason) = match probe_result {
                    Ok(Ok(_)) => (WayStanding::Answering, None),
                    Ok(Err(NoAnswer::Unreached(failures))) => {
                        let standing = if matches!(failures.primary(), PrimaryUnreached::WrongPin) {
                            WayStanding::WrongPin
                        } else {
                            WayStanding::NotAnswering
                        };
                        (standing, remote_unreached_failure(&failures).unreachable)
                    }
                    _ => (WayStanding::NotAnswering, None),
                };
                ((way.clone(), standing), reason)
            }
        });
        let (standings, reasons): (Vec<_>, Vec<_>) = futures_util::future::join_all(probes)
            .await
            .into_iter()
            .unzip();
        let unreachable = reasons.into_iter().flatten().max_by_key(|reason| {
            matches!(
                reason,
                shaman_protocol::UnreachableReason::RelayLoginNeeded { .. }
            )
        });
        Ok(WayResults {
            standings,
            unreachable,
        })
    }

    /// Carries `request` to the Remote `name`'s Session API through the
    /// Pairing, answering what the Remote answered: "ask this Remote". Its
    /// path is relative to that API. `author` names who performs the act it
    /// asks for on the user's behalf — this Server's own Sidekick — and
    /// travels with it; a request carried for a Client names none, whatever
    /// it says itself. Its body is read no further than `body_limit`, and
    /// only once there is room for it among what awaits the Remote's answer:
    /// one larger is not carried at all.
    pub async fn ask_remote<B>(
        &self,
        name: &str,
        mut request: Request<B>,
        author: Option<&Author>,
        body_limit: usize,
    ) -> std::result::Result<Carried, PairingFailure>
    where
        B: http_body::Body<Data = Bytes>,
        B::Error: Into<BoxError>,
    {
        let remote = self.stored_remote(name)?;
        let declared = request
            .body()
            .size_hint()
            .exact()
            .map(|length| usize::try_from(length).unwrap_or(usize::MAX));
        if declared.is_some_and(|length| length > body_limit) {
            return Ok(Carried::TooLarge);
        }
        let _awaiting = self.await_answer(name, declared.unwrap_or(body_limit))?;
        // What the request said of its author goes, and so does every
        // hop-by-hop header, before the author this Server names is added
        // last, where nothing the request carried can remove it.
        let headers = request.headers_mut();
        headers.remove(AUTHOR_HEADER);
        headers.remove(FORWARDED_AUTHOR_PROOF_HEADER);
        headers.remove(FORWARDED_PEER_HEADER);
        remove_hop_by_hop_headers(headers);
        let mut added = self.protocol.stated();
        // What crosses the Pairing is asked for gzipped, whatever the request
        // asked, and read back plain before anyone sees it (see
        // `compression`): the coding is the Pairing's, not its caller's.
        if self.asks_gzip {
            added.insert(
                http::header::ACCEPT_ENCODING,
                http::HeaderValue::from_static(compression::GZIP),
            );
        }
        if let Some(author) = author {
            added.insert(AUTHOR_HEADER, author_header(author));
        }
        let path_and_query = request
            .uri()
            .path_and_query()
            .map_or("/", http::uri::PathAndQuery::as_str);
        *request.uri_mut() = format!("{PEER_API_PREFIX}{path_and_query}")
            .parse()
            .map_err(|_| {
                PairingFailure::new(
                    SessionErrorCode::PairingConnectionFailed,
                    "Remote API path is invalid",
                )
            })?;
        let (parts, body) = request.into_parts();
        let body = match Limited::new(body, body_limit).collect().await {
            Ok(body) => body.to_bytes(),
            Err(error) => {
                if error.is::<http_body_util::LengthLimitError>() {
                    return Ok(Carried::TooLarge);
                }
                return Err(PairingFailure::new(
                    SessionErrorCode::PairingConnectionFailed,
                    "Remote API request body could not be read",
                ));
            }
        };
        let client = self.pairing_client(&remote).await?;
        // A request that may have reached the Remote is never asked again by
        // another way unless asking twice changes nothing: only one that was
        // never delivered is.
        let policy = if parts.method.is_safe() {
            DeliveryPolicy::Repeatable
        } else {
            DeliveryPolicy::AtMostOnce
        };
        let asking = || {
            let mut request = Request::new(Full::new(body.clone()));
            *request.method_mut() = parts.method.clone();
            *request.uri_mut() = parts.uri.clone();
            *request.headers_mut() = parts.headers.clone();
            passed_on(request, added.clone())
        };
        let answered = self
            .ask_remote_staged_with_policy(&remote, &client, policy, asking, |answer| {
                let client = client.clone();
                async move { judge_carried(answer, policy, client) }
            })
            .await?;
        self.classify_remote_response(&remote, &client, answered)
            .await
            .map(|answer| {
                Carried::Answered(answer.map(|body| body.until(self.pairing_ended(&remote))))
            })
    }

    /// What resolves once the Pairing `remote` was asked under no longer
    /// stands here: removed, or replaced by another of its key. Renamed, it
    /// stands. The changes are followed from now, so none is missed between
    /// here and the first time it is awaited.
    fn pairing_ended(&self, remote: &StoredRemote) -> PairingEnded {
        let redeemer = self.clone();
        let pin = remote.server_pin;
        let generation = remote.generation;
        let mut changes = self.pairing_changes();
        Box::pin(async move {
            while redeemer.pairing_stands(pin, generation) {
                if changes.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        })
    }

    /// Whether the Pairing of `pin` made as `generation` still
    /// stands, under whatever name.
    fn pairing_stands(&self, pin: Fingerprint, generation: u64) -> bool {
        self.remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .any(|stored| stored.server_pin == pin && stored.generation == generation)
    }

    /// Ends a Pairing from the redeeming side. The Remote is asked to drop its
    /// Peer record first, while the Pairing that authenticates the request is
    /// still in place; the local record then goes whether or not that Remote
    /// answered, because a Remote that cannot be reached is forgotten here all
    /// the same and reaching it again takes a new Invite.
    pub async fn remove_remote(
        &self,
        name: &str,
    ) -> std::result::Result<RemoteRemoval, PairingFailure> {
        self.remove_reviewed_remote(name, None).await
    }

    /// The local name may have been reused since the reader confirmed it.
    pub async fn remove_reviewed_remote(
        &self,
        name: &str,
        fingerprint: Option<&str>,
    ) -> std::result::Result<RemoteRemoval, PairingFailure> {
        let remote = self.stored_remote(name)?;
        if fingerprint.is_some_and(|pin| pin != remote.remote.fingerprint) {
            return Err(Self::changed_remote());
        }
        let _withdrawing = {
            let _guard = self.changing();
            if self
                .records()
                .iter()
                .any(|r| r.uncommitted && r.server_pin == remote.server_pin)
            {
                return Err(Self::changed_remote());
            }
            Withdrawing::begin(self, &remote)
        };
        let acknowledged = self.ask_remote_to_withdraw(&remote).await;
        self.delete_pairing(name, Some(PairingKey::of(&remote)))?;
        if acknowledged {
            self.hooked(|hooks| hooks.withdrawn(self, remote.server_pin));
        }
        Ok(RemoteRemoval {
            name: name.to_owned(),
            acknowledged,
        })
    }

    /// Asks every Remote this Server is paired with to drop its Peer record
    /// of this Server, all at once and all within `budget`, as a Server
    /// about to give up its identity key does while the Pairings that
    /// authenticate the asking still stand. Nothing here changes, whatever
    /// they answer. Keep the returned guard through local removal, even
    /// if the relay logins take longer to withdraw than the pairings.
    pub async fn ask_every_remote_to_withdraw(
        &self,
        budget: tokio::time::Duration,
    ) -> (usize, impl Drop + '_) {
        let remotes = self
            .remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .filter(|stored| !stored.uncommitted)
            .cloned()
            .collect::<Vec<_>>();
        let withdrawing = remotes
            .iter()
            .map(|remote| Withdrawing::begin(self, remote))
            .collect::<Vec<_>>();
        let asking = futures_util::future::join_all(
            remotes
                .iter()
                .map(|remote| self.ask_remote_to_withdraw(remote)),
        );
        let _ = tokio::time::timeout(budget, asking).await;
        (remotes.len(), withdrawing)
    }

    /// Forgets every Remote here, asking nothing of any, as a Server giving
    /// up its identity key does: each record goes, stored whole or not at
    /// all, and so does the client each was asked through. Answers how many
    /// of them a reader was told of.
    pub fn forget_every_remote(&self) -> std::result::Result<usize, PairingFailure> {
        let removed = self.change_remotes(|remotes| {
            // Moved on with the records held, so a redemption begun under the
            // key given up stores nothing after they are cleared.
            self.identity_epoch.fetch_add(1, Ordering::AcqRel);
            Ok(std::mem::take(remotes))
        })?;
        for stored in &removed {
            self.forget_client(&stored.remote.name);
            self.forget_pairing_epochs(stored);
        }
        if let Err(error) = self
            .discovery
            .lock()
            .expect("Remote discovery store lock is not poisoned")
            .clear_all()
        {
            tracing::warn!(
                "could not clear remote discovery store after forgetting remotes; \
                 in-memory discovery state cleared and restart fails closed: {error:#}"
            );
        }
        let _ = self.lan_discovery_cache.on_identity_replacement();
        self.clear_all_standing_lan_carriers();
        self.connectivity_history
            .lock()
            .expect("connectivity history lock is not poisoned")
            .clear_all();
        self.checks.lock().unwrap().clear();
        self.completed_checks
            .lock()
            .expect("last check timestamp lock is not poisoned")
            .clear();
        self.last_diagnostic_reason
            .lock()
            .expect("last diagnostic reason lock is not poisoned")
            .clear();
        self.note_discovery_eligibility_change();
        if !removed.is_empty() {
            self.note_pairing_change();
        }
        for stored in &removed {
            self.network_observations.forget(stored.server_pin);
            self.hooked(|hooks| hooks.forgotten(self, stored));
        }
        Ok(removed.iter().filter(|stored| !stored.uncommitted).count())
    }

    /// Dials the Remote over the Pairing listener and asks it to withdraw this
    /// Server's Peer record, within the withdrawal budget. Every dial,
    /// authentication, protocol, and timeout failure alike simply leaves the
    /// removal unacknowledged.
    async fn ask_remote_to_withdraw(&self, remote: &StoredRemote) -> bool {
        let Ok(client) = self.pairing_client(remote).await else {
            return false;
        };
        // A withdrawal is answered whatever either side speaks, so ending a
        // Pairing never waits on an update.
        let protocol = self.protocol;
        let asking = || {
            let mut request = Request::post(PAIRING_WITHDRAWAL_PATH)
                .body(RequestBody::default())
                .expect("a withdrawal is well formed");
            request.headers_mut().extend(protocol.stated());
            request
        };
        let input = self.staged_dial_input_for(remote);
        let withdrawal = first_answer_staged_for_health(
            &client,
            &input,
            &self.host_resolver,
            self.direct_dial_limits,
            asking,
            |answer| async move {
                match answer {
                    Ok(response) if response.status().is_success() => WayAttempt::Answered(()),
                    Ok(_) | Err(_) => WayAttempt::TryNext,
                }
            },
            |_| None,
        );
        matches!(
            tokio::time::timeout(self.timings.withdrawal_timeout, withdrawal).await,
            Ok(Ok(_))
        )
    }

    /// Sets the Icon the user chose for the Remote `name`, refused where this
    /// Server is paired with no Remote of that name; whoever asks judges
    /// whether `icon` names one. A choice always stands over the one before
    /// it. What reaches the Remote is untouched: the Icon is this Server's
    /// own word for it, as its name is.
    pub fn set_remote_icon(
        &self,
        name: &str,
        icon: &str,
    ) -> std::result::Result<(), PairingFailure> {
        self.change_remotes(|remotes| {
            let Some(stored) = remotes.iter_mut().find(|stored| stored.remote.name == name) else {
                return Err(PairingFailure::new(
                    SessionErrorCode::RemoteNotFound,
                    "Remote not found",
                ));
            };
            if stored.remote.icon.as_deref() != Some(icon) {
                stored.remote.edit_revision = Uuid::new_v4();
            }
            stored.remote.icon = Some(icon.to_owned());
            Ok(())
        })
    }

    /// Sets this machine's local network sharing choice for the directed
    /// outgoing pairing named `name` (and every alias pointing to the same
    /// serving identity pin). Persists immediately to `remotes.json` without
    /// dialling or extending any connection's lifetime; if an authenticated
    /// pairing feed is already open, it wakes on `pairing_changes` and syncs
    /// over the existing standing carrier (Spec #1276 Phase 3, #1291).
    pub fn set_remote_network_sharing(
        &self,
        name: &str,
        share: bool,
    ) -> std::result::Result<Remote, PairingFailure> {
        let mut any_changed = false;
        let updated = self.change_remotes(|remotes| {
            let Some(server_pin) = remotes
                .iter()
                .find(|stored| !stored.uncommitted && stored.remote.name == name)
                .map(|stored| stored.server_pin)
            else {
                return Err(PairingFailure::new(
                    SessionErrorCode::RemoteNotFound,
                    "Remote not found",
                ));
            };
            let mut updated = None;
            for stored in remotes
                .iter_mut()
                .filter(|stored| !stored.uncommitted && stored.server_pin == server_pin)
            {
                any_changed |= stored.remote.network_sharing.set_local_share(share);
                if stored.remote.name == name {
                    updated = Some(stored.remote.clone());
                }
            }
            updated.ok_or_else(|| {
                PairingFailure::new(SessionErrorCode::RemoteNotFound, "Remote not found")
            })
        })?;
        if any_changed {
            self.note_pairing_change();
        }
        Ok(updated)
    }

    /// Returns the persisted per-directed-pairing network sharing state for
    /// any committed, non-revoked Remote targeting `server_pin`.
    pub fn network_sharing_for_pin(&self, server_pin: Fingerprint) -> Option<NetworkSharingState> {
        self.remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .find(|stored| {
                !stored.uncommitted
                    && stored.server_pin == server_pin
                    && stored.remote.status != RemoteStatus::Revoked
            })
            .map(|stored| stored.remote.network_sharing.clone())
    }

    /// Runs one best-effort network sharing sync over `carrier` (when present),
    /// cancelling immediately if `cancelled` or `interest` closes. Returns
    /// `false` if the stream should stop (`Followed::LetGo`), `true` otherwise.
    async fn try_sync_network_sharing_step<F: Future<Output = ()>>(
        &self,
        server_pin: Fingerprint,
        carrier: Option<Carrier>,
        acked_serving_seq: &mut u64,
        cancelled: &mut std::pin::Pin<&mut F>,
        interest: Option<&mut watch::Receiver<()>>,
    ) -> bool {
        let Some(carrier) = carrier else {
            return true;
        };
        let interest_closed = async {
            match interest {
                Some(rx) => while rx.changed().await.is_ok() {},
                None => std::future::pending::<()>().await,
            }
        };
        let sync = self.sync_network_sharing_on_carrier(server_pin, carrier);
        tokio::select! {
            biased;
            () = cancelled.as_mut() => false,
            () = interest_closed => false,
            synced = sync => {
                if let Some(seq) = synced {
                    *acked_serving_seq = (*acked_serving_seq).max(seq);
                }
                true
            }
        }
    }

    /// Sends this machine's current network sharing choice and acknowledgement
    /// over an already-open standing `carrier` (never dialling). Updates all
    /// aliases for `server_pin` with the Serving Server's answer, ignoring
    /// stale sequence numbers. Returns the acknowledged `serving_seq` when
    /// confirmed.
    async fn sync_network_sharing_on_carrier(
        &self,
        server_pin: Fingerprint,
        carrier: Carrier,
    ) -> Option<u64> {
        let state = self.network_sharing_for_pin(server_pin)?;
        if state.remote_supported == Some(false) {
            return None;
        }
        let body = serde_json::to_vec(&NetworkSharingSyncRequest {
            peer_share: state.local_share,
            peer_seq: state.local_seq,
            ack_serving_seq: state.remote_seq,
        })
        .ok()?;
        let mut request = Request::post(PAIRING_NETWORK_SHARING_PATH)
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(RequestBody::new(Bytes::from(body)))
            .ok()?;
        request.headers_mut().extend(self.protocol.stated());
        let response = tokio::time::timeout(self.timings.handshake_timeout, carrier.send(request))
            .await
            .ok()?
            .ok()?;
        if response.status() == StatusCode::NOT_FOUND {
            let _ = self.change_remotes(|remotes| {
                for stored in remotes.iter_mut().filter(|stored| {
                    !stored.uncommitted
                        && stored.server_pin == server_pin
                        && stored.remote.status != RemoteStatus::Revoked
                }) {
                    stored.remote.network_sharing.mark_remote_supported(false);
                }
                Ok(())
            });
            return None;
        }
        if !response.status().is_success() {
            return None;
        }
        let bytes = Limited::new(response.into_body(), PAIRING_ANSWER_BUDGET)
            .collect()
            .await
            .ok()?
            .to_bytes();
        let answer: NetworkSharingSyncResponse = serde_json::from_slice(&bytes).ok()?;
        let _ = self.change_remotes(|remotes| {
            for stored in remotes.iter_mut().filter(|stored| {
                !stored.uncommitted
                    && stored.server_pin == server_pin
                    && stored.remote.status != RemoteStatus::Revoked
            }) {
                stored
                    .remote
                    .network_sharing
                    .apply_remote_choice(answer.serving_share, answer.serving_seq);
                stored.remote.network_sharing.apply_ack(answer.ack_peer_seq);
            }
            Ok(())
        });
        Some(answer.serving_seq)
    }

    /// Renames the Remote `name` to `new_name`, which the shared rule must
    /// allow and no other Remote may hold, keeping its Pairing: nothing is
    /// asked of the Remote, which never hears what this side calls it, and
    /// the client and TLS it was asked through go on under the new name, so
    /// asking it again dials and signs nothing more. Whatever followed it
    /// under its old name hears the Remotes paired changed.
    pub fn rename_remote(
        &self,
        name: &str,
        new_name: &str,
    ) -> std::result::Result<(), PairingFailure> {
        self.rename_remote_before_notify(name, new_name, || {})
    }

    /// [`Self::rename_remote`], running `before_notify` after the Pairing
    /// record and cached transports have moved to `new_name` and before
    /// `listing_changes` / `pairing_changes` wake watchers, so a Server can
    /// re-key its own per-Remote state before any watch observes the new name.
    pub fn rename_remote_before_notify(
        &self,
        name: &str,
        new_name: &str,
        before_notify: impl FnOnce(),
    ) -> std::result::Result<(), PairingFailure> {
        self.edit_remote_before_notify(name, new_name, None, before_notify)
    }

    pub fn edit_remote_before_notify(
        &self,
        name: &str,
        new_name: &str,
        edit: Option<&crate::protocol::RemoteEdit>,
        before_notify: impl FnOnce(),
    ) -> std::result::Result<(), PairingFailure> {
        validate_remote_name(new_name)?;
        if name == new_name && edit.is_none() {
            return self.stored_remote(name).map(|_| ());
        }
        let ((), changed) = self.persist_remotes(|remotes| {
            if remotes.iter().any(|r| {
                r.uncommitted
                    && (r.remote.name == name
                        || remotes
                            .iter()
                            .any(|old| old.remote.name == name && old.server_pin == r.server_pin))
            }) {
                return Err(Self::changed_remote());
            }
            if name != new_name && remotes.iter().any(|stored| stored.remote.name == new_name) {
                return Err(remote_name_conflict(new_name));
            }
            let Some(stored) = remotes.iter_mut().find(|stored| stored.remote.name == name) else {
                return Err(PairingFailure::new(
                    SessionErrorCode::RemoteNotFound,
                    "Remote not found",
                ));
            };
            if let Some(edit) = edit {
                if !edit.matches(&stored.remote) {
                    return Err(PairingFailure::new(
                        SessionErrorCode::RemoteNotFound,
                        "Remote changed. Review it again.",
                    ));
                }
                stored.remote.icon.clone_from(&edit.icon);
            }
            stored.remote.edit_revision = Uuid::new_v4();
            new_name.clone_into(&mut stored.remote.name);
            Ok(())
        })?;
        if name == new_name {
            if changed {
                self.note_listing_change();
                self.hooked(|hooks| hooks.changed(self));
            }
            return Ok(());
        }
        rekey(&self.remote_clients, name, new_name);
        rekey(&self.remote_tls, name, new_name);
        rekey(&self.awaiting, name, new_name);
        self.discovery
            .lock()
            .expect("Remote discovery store lock is not poisoned")
            .rename_best_effort(name, new_name);
        self.lan_discovery_cache.rename_remote(name, new_name);
        self.connectivity_history
            .lock()
            .expect("connectivity history lock is not poisoned")
            .rename_remote(name, new_name);
        before_notify();
        if changed {
            self.note_listing_change();
            self.note_pairing_change();
            self.hooked(|hooks| hooks.changed(self));
        }
        Ok(())
    }

    /// Forgets the Remote `name` here, asking nothing of it.
    pub fn delete_remote(&self, name: &str) -> std::result::Result<(), PairingFailure> {
        self.delete_pairing(name, None)
    }

    fn changed_remote() -> PairingFailure {
        PairingFailure::new(
            SessionErrorCode::RemoteNameConflict,
            "This pairing changed. Review it again.",
        )
    }

    fn delete_pairing(
        &self,
        name: &str,
        reviewed: Option<PairingKey>,
    ) -> std::result::Result<(), PairingFailure> {
        let removed = self.change_remotes(|remotes| {
            let Some(index) = remotes.iter().position(|stored| stored.remote.name == name) else {
                return Err(PairingFailure::new(
                    SessionErrorCode::RemoteNotFound,
                    "Remote not found",
                ));
            };
            if reviewed.is_some_and(|key| key != PairingKey::of(&remotes[index])) {
                return Err(Self::changed_remote());
            }
            Ok(remotes.remove(index))
        })?;
        self.forget_client(name);
        self.forget_pairing_epochs(&removed);
        self.note_pairing_change();
        self.hooked(|hooks| hooks.forgotten(self, &removed));
        Ok(())
    }

    /// Lets go of the client the Remote `name` was asked through: a name
    /// freed may be paired again to a different key, or the one key paired
    /// again, so a pinned client must not outlive the record it was built
    /// from.
    fn forget_client(&self, name: &str) {
        let removed = self
            .remote_clients
            .lock()
            .expect("Remote client lock is not poisoned")
            .remove(name);
        if let Some(client) = removed.and_then(|weak| weak.upgrade()) {
            client.give_up_all_standing();
        }
        self.remote_tls
            .lock()
            .expect("Remote TLS lock is not poisoned")
            .remove(name);
    }

    fn forget_pairing_epochs(&self, remote: &StoredRemote) {
        let key = PairingKey::of(remote);
        self.grants_told
            .lock()
            .expect("Grant told epoch lock is not poisoned")
            .remove(&key);
        self.status_seq
            .lock()
            .expect("Remote status sequence lock is not poisoned")
            .remove(&key);
        self.update_stream_generations
            .lock()
            .expect("update stream generation lock is not poisoned")
            .remove(&key);
        self.connection_changes
            .lock()
            .expect("connection changes lock is not poisoned")
            .remove(&key);
        self.revoked_notified
            .lock()
            .expect("revoked notified lock is not poisoned")
            .remove(&key);
        self.latest_transport_support
            .lock()
            .expect("transport support lock is not poisoned")
            .remove(&key);
        self.connectivity_history
            .lock()
            .expect("connectivity history lock is not poisoned")
            .clear_remote(&remote.remote.name);
        self.network_observations.forget(remote.server_pin);
        self.checks.lock().unwrap().remove(&key);
        self.completed_checks
            .lock()
            .expect("last check timestamp lock is not poisoned")
            .remove(&key);
        self.last_diagnostic_reason
            .lock()
            .expect("last diagnostic reason lock is not poisoned")
            .remove(&key);
        self.discovery
            .lock()
            .expect("Remote discovery store lock is not poisoned")
            .remove_pairing_best_effort(key);
        self.lan_discovery_cache
            .on_remote_membership_change(key.0, key.1);
        self.recovered_lan_clients
            .lock()
            .expect("recovered LAN clients lock is not poisoned")
            .remove(&key);
        self.note_discovery_eligibility_change();
    }

    fn grant_told_epoch(&self, remote: &StoredRemote) -> u64 {
        self.grants_told
            .lock()
            .expect("Grant told epoch lock is not poisoned")
            .get(&PairingKey::of(remote))
            .copied()
            .unwrap_or(0)
    }

    /// Changes the Remotes' records as `change` says: put back as they were
    /// where it refuses or they cannot be stored, left unwritten where it
    /// changes nothing, and otherwise stored and told of to the hooks with
    /// their lock let go. The one way those records are written but for what
    /// Remotes tell of the Relays they Serve through, which is held at once and
    /// stored later ([`Self::store_told`]).
    pub fn change_remotes<T>(
        &self,
        change: impl FnOnce(&mut Vec<StoredRemote>) -> std::result::Result<T, PairingFailure>,
    ) -> std::result::Result<T, PairingFailure> {
        let (answer, changed) = self.persist_remotes(change)?;
        if changed {
            self.note_listing_change();
            self.hooked(|hooks| hooks.changed(self));
        }
        Ok(answer)
    }

    /// Coordinate bulk removal with the peer writer. The caller checks the
    /// review under both locks and calls `stage` before committing peers.
    /// Until that succeeds, readers still see the original offers. Keep
    /// competing writers out through rollback so no intervening edits are lost.
    pub fn withdraw_offers_with<T>(
        &self,
        remove: impl FnOnce(
            &[StoredRemote],
            &mut dyn FnMut() -> std::result::Result<(), PairingFailure>,
        ) -> std::result::Result<T, PairingFailure>,
    ) -> std::result::Result<(T, Vec<Uuid>), PairingFailure> {
        let writer = self.changing();
        let before = self.records();
        let mut after = before.clone();
        let mut withdrawn = Vec::new();
        for remote in &mut after {
            if let Some(offer) = &mut remote.offer
                && !offer.withdrawn
            {
                offer.withdrawn = true;
                withdrawn.push(offer.id);
            }
        }
        let file = self.data_dir.join(REMOTES_FILE);
        let mut staged = false;
        let result = remove(&before, &mut || {
            if !withdrawn.is_empty() {
                write_private_json(&file, &after).map_err(internal_pairing_failure)?;
                staged = true;
            }
            Ok(())
        });
        if staged {
            if let Err(failure) = result {
                write_private_json(&file, &before).map_err(internal_pairing_failure)?;
                return Err(failure);
            }
            self.replace_records(after);
            drop(writer);
            self.note_listing_change();
            self.hooked(|hooks| hooks.changed(self));
        }
        result.map(|answer| (answer, withdrawn))
    }

    /// Waits for the change to the records under way, and holds off the next.
    fn changing(&self) -> std::sync::MutexGuard<'_, ()> {
        self.changing
            .lock()
            .expect("Remote change lock is not poisoned")
    }

    /// Has the Remotes' records be `records`, and each Remote called what they
    /// call it.
    fn replace_records(&self, records: Vec<StoredRemote>) {
        let mut remotes = self
            .remotes
            .write()
            .expect("Remote record lock is not poisoned");
        *self
            .remote_names
            .lock()
            .expect("Remote name lock is not poisoned") = names_of(&records);
        *remotes = records;
    }

    /// Persists a change to the Remotes' records without firing listing
    /// notifications or hooks yet, returning `(answer, changed)`. Whatever is
    /// asked of a Remote reads them, so they are held from no reader while
    /// they are stored: until they are, they stand as they did.
    fn persist_remotes<T>(
        &self,
        change: impl FnOnce(&mut Vec<StoredRemote>) -> std::result::Result<T, PairingFailure>,
    ) -> std::result::Result<(T, bool), PairingFailure> {
        let _changing = self.changing();
        let before = self.records();
        let mut changed = before.clone();
        let answer = change(&mut changed)?;
        if changed == before {
            return Ok((answer, false));
        }
        self.write_records(&changed)
            .map_err(internal_pairing_failure)?;
        self.replace_records(changed);
        Ok((answer, true))
    }

    /// Changes the Remotes' records as `change` says, as what they record has
    /// been done already: held whether or not they can be stored, a failure
    /// to store them is logged, and the next change stores them whole.
    /// Answers whether they changed.
    fn change_remotes_done(&self, change: impl FnOnce(&mut Vec<StoredRemote>)) -> bool {
        self.publish_records(change).is_some()
    }

    /// None means unchanged. Capture durability under the same writer lock
    /// as publication so later writes cannot change this operation's answer.
    fn publish_records(&self, change: impl FnOnce(&mut Vec<StoredRemote>)) -> Option<bool> {
        let changing = self.changing();
        let before = self.records();
        let mut changed = before.clone();
        change(&mut changed);
        if changed == before {
            return None;
        }
        self.replace_records(changed.clone());
        let write = self.write_records(&changed);
        if let Err(error) = &write {
            tracing::warn!(
                "the Remotes' records changed but could not be stored; the next change stores \
                 them: {error:#}"
            );
        }
        drop(changing);
        self.note_listing_change();
        self.hooked(|hooks| hooks.changed(self));
        Some(write.is_ok())
    }

    /// Tells whatever follows a Remote that the Remotes paired have changed.
    fn note_pairing_change(&self) {
        self.pairing_changes.send_modify(|changes| *changes += 1);
    }

    /// Tells whatever lists the Remotes that what their records hold changed.
    fn note_listing_change(&self) {
        self.listing_changes
            .send_modify(|changes| *changes = changes.wrapping_add(1));
    }

    /// What moves on with every change to what the Remotes' records hold,
    /// whatever changed it.
    pub fn listing_changes(&self) -> watch::Receiver<u64> {
        self.listing_changes.subscribe()
    }

    /// What moves on with every change to the Remotes this Server is paired
    /// with.
    pub fn pairing_changes(&self) -> watch::Receiver<u64> {
        self.pairing_changes.subscribe()
    }

    /// What moves on each time what a Remote told of the Relays it Serves
    /// through changes its ways: held at once, as [`Self::records`] then
    /// reads them, and stored soon after.
    pub fn told_changes(&self) -> watch::Receiver<u64> {
        self.told_changes.subscribe()
    }

    /// This Server's own key fingerprint: what a Remote it is paired with
    /// knows it by as a Peer, and names its Sidekicks' acts by. It is known
    /// without asking the store the key is kept in, so while that store does
    /// not answer, and fails where the Server has yet to make its key.
    pub fn own_fingerprint(&self) -> anyhow::Result<String> {
        self.identity
            .fingerprint()?
            .context("this Server has yet to make its identity key")
    }

    /// What dials the ways of the Serving Server whose full 32-byte identity pin
    /// is `server_pin`.
    fn way_dialer(&self, server_pin: Fingerprint) -> WayDialer {
        WayDialer {
            proxies: self.direct_proxies.clone(),
            relays: self.relays.clone(),
            wsl: self.wsl_transport.clone(),
            server: server_pin,
            handshake_timeout: self.timings.handshake_timeout,
            direct_head_start: self.timings.direct_head_start,
            direct_retry_interval: self.timings.direct_retry_interval,
            keepalive: self.timings.keepalive,
            direct_address_policy: self.timings.direct_address_policy,
            keepalive_pause: Some(Arc::clone(&self.backgrounded)),
            direct_quic: crate::DirectQuicConfig::shared(
                Arc::clone(&self.direct_quic_dialer),
                Arc::clone(&self.udp_suppression),
                Arc::clone(&self.network_generation),
            ),
        }
    }

    pub fn ensure_remote_name_available(
        &self,
        name: &str,
    ) -> std::result::Result<(), PairingFailure> {
        self.ensure_remote_name_free(name, None)
    }

    /// Refuses `name` where a Remote holds it, unless that Remote is of the
    /// pin `replaced`, which a new Pairing is to replace.
    fn ensure_remote_name_free(
        &self,
        name: &str,
        replaced: Option<Fingerprint>,
    ) -> std::result::Result<(), PairingFailure> {
        if self
            .remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .any(|stored| stored.remote.name == name && Some(stored.server_pin) != replaced)
        {
            return Err(remote_name_conflict(name));
        }
        Ok(())
    }

    pub fn stored_remote(&self, name: &str) -> std::result::Result<StoredRemote, PairingFailure> {
        self.remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .find(|stored| stored.remote.name == name)
            .cloned()
            .ok_or_else(|| {
                PairingFailure::new(SessionErrorCode::RemoteNotFound, "Remote not found")
            })
    }

    /// Takes room among what awaits the Remote `name`'s answer for a request
    /// whose body holds as much as `body` bytes, held until it is answered or
    /// fails — refused at once where there is none, past as many requests as
    /// may await it at once or [`AWAITED_BODY_BYTES`].
    fn await_answer(
        &self,
        name: &str,
        body: usize,
    ) -> std::result::Result<AwaitingAnswer, PairingFailure> {
        let awaiting = {
            let mut awaiting = self
                .awaiting
                .lock()
                .expect("awaited answers lock is not poisoned");
            awaiting.retain(|_, held| held.strong_count() > 0);
            if let Some(held) = awaiting.get(name).and_then(Weak::upgrade) {
                held
            } else {
                let held = Arc::new(Awaiting::new(self.awaited_at_once, self.awaited_body_bytes));
                awaiting.insert(name.to_owned(), Arc::downgrade(&held));
                held
            }
        };
        let busy = || {
            PairingFailure::new(
                SessionErrorCode::RemoteBusy,
                "as many requests await the Remote's answer as it is asked at once; try again \
                 shortly",
            )
        };
        let request = awaiting
            .requests
            .clone()
            .try_acquire_owned()
            .map_err(|_| busy())?;
        let body = u32::try_from(body)
            .ok()
            .and_then(|bytes| awaiting.bytes.clone().try_acquire_many_owned(bytes).ok())
            .ok_or_else(busy)?;
        Ok(AwaitingAnswer {
            _request: request,
            _body: body,
            _awaiting: awaiting,
        })
    }

    fn record_remote_status(
        &self,
        remote: &StoredRemote,
        status: RemoteStatus,
        observation: u64,
    ) -> bool {
        self.record_remote_state(remote, status, None, None, observation)
    }

    fn record_remote_connection(
        &self,
        remote: &StoredRemote,
        status: RemoteStatus,
        way: Way,
        direct_key: Option<DirectEndpointKey>,
        observation: u64,
    ) -> bool {
        self.record_remote_state(remote, status, Some(way), direct_key, observation)
    }

    /// Records an authenticated revocation ONLY when proven to come from the
    /// pinned Serving Server (`server.fingerprint() == remote.server_pin`) for
    /// a current, non-withdrawing Pairing and non-obsolete observation.
    ///
    /// Returns `true` iff this revocation was current and accepted so callers
    /// fire revocation hooks only for real, current revocations.
    fn record_authenticated_revocation(
        &self,
        remote: &StoredRemote,
        server: &AuthenticatedServerConnection,
        way: Option<Way>,
        observation: u64,
    ) -> bool {
        if server.fingerprint() != remote.server_pin {
            return false;
        }
        let revoked =
            self.record_remote_state(remote, RemoteStatus::Revoked, way, None, observation);
        if revoked {
            let key = PairingKey::of(remote);
            self.bump_update_stream_generation(key);
            if let Some(client) = self
                .remote_clients
                .lock()
                .expect("Remote client lock is not poisoned")
                .values()
                .filter_map(Weak::upgrade)
                .find(|client| client.pins(key.0, key.1))
            {
                client.give_up_all_standing();
            }
            self.discovery
                .lock()
                .expect("Remote discovery store lock is not poisoned")
                .revoke_pairing_best_effort(key);
            self.lan_discovery_cache
                .on_remote_membership_change(remote.server_pin, remote.generation);
            self.recovered_lan_clients
                .lock()
                .expect("recovered LAN clients lock is not poisoned")
                .remove(&key);
            self.note_discovery_eligibility_change();
        }
        revoked
    }

    /// Notes that `remote` answered what was asked of it through `client` by
    /// `way`, standing as `status`, at `observation`; and, where the
    /// observation is current and the Remote answers as one paired with this
    /// Server does, has what it tells of the Relays it Serves through followed
    /// over `client` from now on. Returns whether the observation was current.
    fn answered(
        &self,
        remote: &StoredRemote,
        client: &Arc<PairingHttpClient>,
        way: Way,
        direct_key: Option<DirectEndpointKey>,
        status: RemoteStatus,
        observation: u64,
    ) -> bool {
        let current = self.record_remote_connection(remote, status, way, direct_key, observation);
        if current && status == RemoteStatus::Available {
            self.keep_up_with(remote, client);
        }
        current
    }

    /// Follows over `client`, where nothing follows it there yet, the Remote's
    /// live `GET /v1/pairing/updates` stream: its direct ways, hostnames,
    /// Relays, grant, pair-back offer, and discovery secret keep up with every
    /// change for as long as anything asks the Remote through `client`.
    fn keep_up_with(&self, remote: &StoredRemote, client: &Arc<PairingHttpClient>) {
        client.answers.fetch_add(1, Ordering::SeqCst);
        let Some((feed_generation, cancel_rx)) = client.try_claim_pairing_feed() else {
            return;
        };
        let handle = tokio::spawn(self.clone().keep_up(
            remote.clone(),
            client.clone(),
            feed_generation,
            cancel_rx,
        ));
        client.attach_pairing_feed_task(feed_generation, handle.abort_handle());
    }

    async fn keep_up(
        self,
        mut remote: StoredRemote,
        client: Arc<PairingHttpClient>,
        feed_generation: u64,
        cancel: watch::Receiver<()>,
    ) {
        let held = Arc::downgrade(&client);
        let mut asking = Some(client);
        while let Some(client) = asking.take() {
            if !client.is_pairing_feed_current(feed_generation) {
                return;
            }
            let answers = client.answers.load(Ordering::SeqCst);
            if !self.refresh_followed(&mut remote, &held) {
                return;
            }
            let outcome = self
                .follow_staged_pairing_updates_cancellable(
                    &mut remote,
                    client,
                    Some(feed_generation),
                    Some(cancel.clone()),
                )
                .await;
            let Some(client) = held.upgrade() else {
                return;
            };
            // If this feed task was fenced or superseded while running, exit
            // without touching `client.following` or the replacement slot.
            if !client.is_pairing_feed_current(feed_generation) {
                return;
            }
            match outcome {
                Followed::LetGo => return,
                Followed::Refused => {
                    client.finish_pairing_feed(feed_generation, Following::Refused);
                    return;
                }
                Followed::Lost => {
                    // Re-follow immediately under the same feed authority if
                    // the Remote answered meanwhile; otherwise release the slot
                    // atomically so the next answer can start a fresh feed.
                    if client.answers.load(Ordering::SeqCst) != answers
                        && client.finish_pairing_feed(feed_generation, Following::Followed)
                    {
                        asking = Some(client);
                    } else {
                        client.finish_pairing_feed(feed_generation, Following::Unfollowed);
                    }
                }
            }
        }
    }

    /// Takes up what the Remote `remote` said, answering a probe begun at
    /// `told_before`, of what this Server may do there — of the Pairing it was
    /// asked under alone, and only where the live stream has not told a newer
    /// Grant since the probe began.
    fn take_up_grant(&self, remote: &StoredRemote, grant: Option<PeerGrant>, told_before: u64) {
        if self.grant_told_epoch(remote) != told_before {
            return;
        }
        let mut heard = remote.remote.clone();
        heard.hear_grant(grant.clone());
        let unchanged = self
            .remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .find(|stored| same_pairing(stored, remote))
            .is_none_or(|stored| {
                stored.remote.capabilities == heard.capabilities
                    && stored.remote.posture_ceiling == heard.posture_ceiling
            });
        if !unchanged {
            let paused = heard.capabilities.as_ref().is_some_and(Vec::is_empty);
            let mut current_name = remote.remote.name.clone();
            let changed = self.change_remotes_done(|remotes| {
                if self.grant_told_epoch(remote) != told_before {
                    return;
                }
                if let Some(stored) = remotes
                    .iter_mut()
                    .find(|stored| same_pairing(stored, remote))
                {
                    current_name = stored.remote.name.clone();
                    stored.remote.hear_grant(grant);
                }
            });
            if changed {
                self.told_changes
                    .send_modify(|changes| *changes = changes.wrapping_add(1));
                let reason = if paused {
                    shaman_protocol::RemoteDiagnosticReason::AccessPaused
                } else {
                    shaman_protocol::RemoteDiagnosticReason::None
                };
                self.note_connectivity_transition(
                    &current_name,
                    shaman_protocol::ConnectivityTransitionKind::AccessChanged,
                    None,
                    reason,
                );
            }
        }
        self.note_grant_said();
    }

    /// Tells whatever waits on one that a Remote said what this Server may do
    /// there.
    fn note_grant_said(&self) {
        self.grants_said
            .send_modify(|said| *said = said.wrapping_add(1));
    }

    /// Waits until the Remote `name`, having refused what was asked of it for
    /// want of `wanted` — or of nothing this build can name, where none — is
    /// worth asking again, asking nothing it refused meanwhile. It is kept in
    /// view until then, which nothing asking it any longer would otherwise
    /// end, and asked once how it stands, so what it says of itself since it
    /// refused is what is gone by.
    ///
    /// Answers as soon as it says this Server may do what `wanted` allows; and
    /// as soon as it is no longer refusing but something else — out of reach,
    /// ending the Pairing, updated past this side, renamed or removed here —
    /// or no longer saying what it allows, which whoever asks it again is
    /// told of as ever.
    pub async fn allowed_again(&self, name: &str, wanted: Option<PeerCapability>) {
        // Listening from before it is asked, so nothing it says after its
        // answer is missed.
        let mut said = self.grants_said.subscribe();
        let Ok(remote) = self.stored_remote(name) else {
            return;
        };
        let Ok(client) = self.pairing_client(&remote).await else {
            return;
        };
        match self.probe_remote_connection(&remote).await {
            Ok(health) if health.status == RemoteStatus::Available => {}
            _ => return,
        }
        // Following is begun as the probe's answer is taken, so only its end
        // from here on is news.
        let mut following = client.following.subscribe();
        let mut pairings = self.pairing_changes();
        let Some(refused_under) = self.grant_held(&remote) else {
            return;
        };
        loop {
            let Some(held) = self.grant_held(&remote) else {
                return;
            };
            let allowed = match wanted {
                Some(wanted) => held.is_none_or(|grant| grant.allows(wanted)),
                // What it was refused for want of is not known, so whatever
                // moves may be it.
                None => held != refused_under,
            };
            if allowed {
                return;
            }
            tokio::select! {
                _ = said.changed() => {}
                _ = pairings.changed() => {}
                _ = following.wait_for(|following| *following != Following::Followed) => return,
            }
        }
    }

    /// What the Remote `remote` last said this Server may do there, `None`
    /// within where it says nothing of it; and none at all where the Pairing
    /// it was read under no longer stands, under the name it had.
    fn grant_held(&self, remote: &StoredRemote) -> Option<Option<PeerGrant>> {
        self.remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .find(|stored| same_pairing(stored, remote))
            .map(|stored| stored.remote.grant())
    }

    /// Schedules a batched background flush once the store interval has passed
    /// (assuming the caller already set `self.told.unstored = true` while
    /// holding `self.changing()`).
    fn schedule_told_store(&self) {
        if self.told.stopped.load(Ordering::SeqCst)
            || self.told.storing.swap(true, Ordering::SeqCst)
        {
            return;
        }
        let controller = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(controller.told.store_interval).await;
                if controller.told.stopped.load(Ordering::SeqCst) {
                    controller.told.storing.store(false, Ordering::SeqCst);
                    return;
                }
                controller.store_told().await;
                controller.told.storing.store(false, Ordering::SeqCst);
                if controller.told.stopped.load(Ordering::SeqCst)
                    || !controller.told.unstored.load(Ordering::SeqCst)
                    || controller.told.storing.swap(true, Ordering::SeqCst)
                {
                    return;
                }
            }
        });
    }

    /// Stores the Remotes' records on a blocking thread via
    /// [`Self::flush_pending_writes_sync`], checking and clearing `unstored`
    /// strictly while holding `self.changing()` so concurrent flushes or
    /// orderly shutdown can never race and lose a pending write.
    async fn store_told(&self) {
        let controller = self.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || {
            controller.flush_pending_writes_sync();
        })
        .await
        {
            tracing::warn!("could not finish scheduled remote records flush: {error}");
        }
    }

    /// Refreshes `followed` from the current record for its Pairing, where it
    /// is still asked through `client`; answers whether it still is.
    fn refresh_followed(
        &self,
        followed: &mut StoredRemote,
        client: &Weak<PairingHttpClient>,
    ) -> bool {
        let clients = self
            .remote_clients
            .lock()
            .expect("Remote client lock is not poisoned");
        let remotes = self
            .remotes
            .read()
            .expect("Remote record lock is not poisoned");
        let Some(index) = renamed_followed_at(&clients, &remotes, followed, client) else {
            return false;
        };
        *followed = remotes[index].clone();
        true
    }

    /// Whether the Remote `followed` is still asked through `client`, under
    /// the Pairing it was followed under, `followed` taking the name it was
    /// renamed to since.
    fn still_followed(
        &self,
        followed: &mut StoredRemote,
        client: &Weak<PairingHttpClient>,
    ) -> bool {
        let clients = self
            .remote_clients
            .lock()
            .expect("Remote client lock is not poisoned");
        let remotes = self
            .remotes
            .read()
            .expect("Remote record lock is not poisoned");
        renamed_followed_at(&clients, &remotes, followed, client).is_some()
    }

    /// Records how `remote` stands, and the way it last answered by where it
    /// did — of the Pairing it was asked under alone, fenced by `observation`
    /// so nothing that Pairing answered earlier, or after removal/re-pair,
    /// overwrites a newer observation or another Pairing made under its name.
    ///
    /// Returns `true` when the observation was current for this still-standing,
    /// non-withdrawing Pairing.
    fn record_remote_state(
        &self,
        remote: &StoredRemote,
        status: RemoteStatus,
        answered: Option<Way>,
        direct_key: Option<DirectEndpointKey>,
        observation: u64,
    ) -> bool {
        // Ephemeral LAN matches carry `Way::Direct(_)` with `direct_key: None`
        // and MUST never be persisted to `stored.answered` or `answered_direct`.
        let persistent_answered = answered.filter(|way| {
            !(matches!(way, Way::Direct(_) | Way::Hostname { .. }) && direct_key.is_none())
        });
        // A Remote this Server is removing or has removed takes no more status writes.
        if self.is_withdrawing(remote) {
            return false;
        }
        let key = PairingKey::of(remote);
        // A Remote answering as it did is the common case: asked of every
        // answer, it costs a look and no more, while still advancing the
        // observation fence so older in-flight responses cannot clobber it.
        let (exists, unchanged) = {
            let remotes = self
                .remotes
                .read()
                .expect("Remote record lock is not poisoned");
            match remotes.iter().find(|stored| same_pairing(stored, remote)) {
                None => (false, true),
                Some(stored) => (
                    true,
                    stored.remote.status == status
                        && persistent_answered.as_ref().is_none_or(|way| {
                            !stored.remote.ways.contains(way)
                                || stored.answered.first() == Some(way)
                        })
                        && direct_key.as_ref().is_none_or(|dk| {
                            !stored.direct_ways.tracked
                                || stored.direct_ways.answered_direct.first() == Some(dk)
                        }),
                ),
            }
        };
        if !exists {
            return false;
        }
        if unchanged {
            let mut seqs = self
                .status_seq
                .lock()
                .expect("Remote status sequence lock is not poisoned");
            if self.is_withdrawing(remote) {
                return false;
            }
            match seqs.get_mut(&key) {
                Some((current_seq, current_status)) => {
                    if observation < *current_seq {
                        return false;
                    }
                    if *current_status == status {
                        *current_seq = observation;
                        return true;
                    }
                }
                None => {
                    seqs.insert(key, (observation, status));
                    return true;
                }
            }
        }
        let mut applied = false;
        let mut status_transition: Option<(String, RemoteStatus, bool, bool)> = None;
        let recorded = self.change_remotes(|remotes| {
            if self.is_withdrawing(remote) {
                return Ok(());
            }
            let Some(stored) = remotes
                .iter_mut()
                .find(|stored| same_pairing(stored, remote))
            else {
                return Ok(());
            };
            {
                let mut seqs = self
                    .status_seq
                    .lock()
                    .expect("Remote status sequence lock is not poisoned");
                if let Some((current_seq, _)) = seqs.get(&key)
                    && observation < *current_seq
                {
                    return Ok(());
                }
                seqs.insert(key, (observation, status));
            }
            let prev_status = stored.remote.status;
            stored.remote.status = status;
            if prev_status != status {
                let has_relay = stored
                    .remote
                    .ways
                    .iter()
                    .any(|way| matches!(way, Way::Relay(_)));
                status_transition = Some((
                    stored.remote.name.clone(),
                    prev_status,
                    stored.direct_ways.is_suspended(),
                    has_relay,
                ));
            }
            // A way the Remote no longer offers — dropped as it answered — is
            // remembered as answering no longer.
            if let Some(way) = persistent_answered.filter(|way| stored.remote.ways.contains(way)) {
                stored.answered.retain(|known| *known != way);
                stored.answered.insert(0, way);
            }
            if let Some(dk) = direct_key.clone()
                && stored.direct_ways.tracked
            {
                stored.direct_ways.note_direct_success(dk);
            }
            applied = true;
            Ok(())
        });
        if let Err(failure) = recorded {
            tracing::warn!("could not persist Remote status: {}", failure.message);
        }
        if applied && let Some((name, prev_status, direct_suspended, has_relay)) = status_transition
        {
            let active_conn_id = {
                let live = self.live_outgoing_connections();
                let matching: Vec<_> = live
                    .into_iter()
                    .filter(|c| c.remote_alias.as_deref() == Some(name.as_str()))
                    .collect();
                (matching.len() == 1).then(|| matching[0].connection_id.clone())
            };
            match (prev_status, status) {
                (RemoteStatus::Unavailable, RemoteStatus::Available) => {
                    let mut event = shaman_protocol::ConnectivityHistoryEvent::outgoing(
                        shaman_protocol::ConnectivityTransitionKind::Recovered,
                    );
                    if let Some(conn_id) = active_conn_id {
                        event = event.with_connection_id(conn_id);
                    }
                    self.note_connectivity_event(&name, event);
                }
                (_, RemoteStatus::Unavailable) => {
                    let reason = if direct_suspended && !has_relay {
                        shaman_protocol::RemoteDiagnosticReason::ListenerClosed
                    } else {
                        shaman_protocol::RemoteDiagnosticReason::StalePath
                    };
                    let mut event = shaman_protocol::ConnectivityHistoryEvent::outgoing(
                        shaman_protocol::ConnectivityTransitionKind::Interruption,
                    )
                    .with_reason(reason);
                    if let Some(conn_id) = active_conn_id {
                        event = event.with_connection_id(conn_id);
                    }
                    self.note_connectivity_event(&name, event);
                }
                (_, RemoteStatus::Behind | RemoteStatus::Ahead) => {
                    self.note_connectivity_transition(
                        &name,
                        shaman_protocol::ConnectivityTransitionKind::Incompatible,
                        None,
                        shaman_protocol::RemoteDiagnosticReason::Incompatible,
                    );
                }
                (_, RemoteStatus::Revoked) => {
                    if let Some(conn_id) = active_conn_id {
                        self.note_connectivity_event(
                            &name,
                            shaman_protocol::ConnectivityHistoryEvent::outgoing(
                                shaman_protocol::ConnectivityTransitionKind::Disconnected,
                            )
                            .with_connection_id(conn_id),
                        );
                    }
                }
                _ => {}
            }
        }
        applied
    }

    async fn probe_remote_connection(
        &self,
        remote: &StoredRemote,
    ) -> std::result::Result<RemoteHealth, PairingFailure> {
        self.probe_remote_connection_with_facts(remote)
            .await
            .map_err(ProbeConnectionError::into_failure)
    }

    async fn probe_remote_connection_with_facts(
        &self,
        remote: &StoredRemote,
    ) -> std::result::Result<RemoteHealth, ProbeConnectionError> {
        let client = self
            .pairing_client(remote)
            .await
            .map_err(ProbeConnectionError::Failure)?;
        let told_before = self.grant_told_epoch(remote);
        let protocol = self.protocol;
        let asking = || {
            let mut request = Request::get("/health")
                .body(RequestBody::default())
                .expect("a health check is well formed");
            request.headers_mut().extend(protocol.stated());
            request
        };
        enum ProbeAnswer {
            Health {
                health: Box<RemoteHealth>,
                grant: Option<PeerGrant>,
                verified: Option<Box<PairingHealth>>,
            },
            Revoked,
        }
        let input = self.staged_dial_input_for(remote);
        let answered = first_answer_staged_for_health(
            &client,
            &input,
            &self.host_resolver,
            self.direct_dial_limits,
            asking,
            |answer| async {
                match answer {
                    Ok(response) if response.status().is_success() => {
                        match small_answer::<PairingHealth>(response).await {
                            // Judged against this side's floor, as the Remote
                            // judged this side against its own in answering.
                            Some(health) => {
                                let (status, grant, verified) =
                                    if protocol.speaks_with(health.protocol_version) {
                                        (
                                            RemoteStatus::Available,
                                            health.grant.grant_spoken_at(health.protocol_version),
                                            Some(Box::new(health.clone())),
                                        )
                                    } else {
                                        (RemoteStatus::Behind, None, None)
                                    };
                                WayAttempt::Answered(ProbeAnswer::Health {
                                    health: Box::new(RemoteHealth {
                                        protocol_version: Some(health.protocol_version),
                                        status,
                                        unreachable: None,
                                        host: health.host,
                                        wrong_pin: false,
                                    }),
                                    grant,
                                    verified,
                                })
                            }
                            None => WayAttempt::Rejected(PairingFailure::new(
                                SessionErrorCode::PairingConnectionFailed,
                                "Remote returned an invalid health response",
                            )),
                        }
                    }
                    Ok(response) if response.status() == StatusCode::CONFLICT => {
                        let stated = stated_version(response.headers());
                        let status = small_answer::<SessionError>(response)
                            .await
                            .and_then(|error| behind_status(error.code));
                        match status {
                            Some(status) => WayAttempt::Answered(ProbeAnswer::Health {
                                health: Box::new(RemoteHealth {
                                    protocol_version: stated,
                                    status,
                                    unreachable: None,
                                    host: None,
                                    wrong_pin: false,
                                }),
                                grant: None,
                                verified: None,
                            }),
                            None => WayAttempt::TryNext,
                        }
                    }
                    Ok(response) if response.status() == StatusCode::UNAUTHORIZED => {
                        WayAttempt::Answered(ProbeAnswer::Revoked)
                    }
                    Ok(_) | Err(_) => WayAttempt::TryNext,
                }
            },
            |answer| match answer {
                ProbeAnswer::Health { verified, .. } => verified.as_deref().cloned(),
                ProbeAnswer::Revoked => None,
            },
        )
        .await
        .map_err(|no_answer| match no_answer {
            NoAnswer::Refused(failure) => ProbeConnectionError::Failure(failure),
            NoAnswer::Revoked { .. } => ProbeConnectionError::Failure(PairingFailure::new(
                SessionErrorCode::PairingAuthenticationFailed,
                "Remote refused this Server's key",
            )),
            NoAnswer::Incompatible { behind, .. } => {
                ProbeConnectionError::Failure(behind.refusal())
            }
            NoAnswer::Uncertain => ProbeConnectionError::Failure(undelivered_or_lost(false)),
            NoAnswer::Unreached(failures) => ProbeConnectionError::Unreached(failures),
        })?;
        match answered.value {
            ProbeAnswer::Revoked => {
                if self.is_withdrawing(remote) {
                    return Err(ProbeConnectionError::Failure(Self::removed_here()));
                }
                if self.record_authenticated_revocation(
                    remote,
                    &answered.server,
                    Some(answered.way),
                    answered.observation,
                ) {
                    self.refused_by(remote);
                    return Ok(RemoteHealth {
                        protocol_version: None,
                        status: RemoteStatus::Revoked,
                        unreachable: None,
                        host: None,
                        wrong_pin: false,
                    });
                }
                // Obsolete or superseded 401: never surface a stale revocation
                // to callers.
                if self.is_withdrawing(remote) {
                    return Err(ProbeConnectionError::Failure(Self::removed_here()));
                }
                let current_status = self
                    .current_pairing_status(remote)
                    .unwrap_or(RemoteStatus::Unavailable);
                if current_status == RemoteStatus::Revoked {
                    // Another concurrent 401 on this same Pairing won the
                    // observation race and may still be finishing revocation
                    // persistence before running hooks; ensure hooks have fired
                    // before surfacing `Revoked` to this caller.
                    self.refused_by(remote);
                }
                Ok(RemoteHealth {
                    protocol_version: None,
                    status: current_status,
                    unreachable: None,
                    host: None,
                    wrong_pin: false,
                })
            }
            ProbeAnswer::Health { health, grant, .. } => {
                let health = *health;
                if self.answered(
                    remote,
                    &client,
                    answered.way,
                    answered.direct_key,
                    health.status,
                    answered.observation,
                ) && health.status == RemoteStatus::Available
                {
                    self.take_up_grant(remote, grant, told_before);
                }
                Ok(health)
            }
        }
    }

    /// The client `remote` is asked through, pinning its key: the one asked
    /// through already where it was made for that very Pairing, and
    /// otherwise one made afresh. Where the Pairing `remote` was read under
    /// no longer stands — removed since, or another paired under its name —
    /// nothing is asked of it, nor of the Pairing in its place, as it was
    /// asked: it is not found. Judged as the client is chosen, so no client
    /// is made for a Pairing that has ended.
    async fn pairing_client(
        &self,
        remote: &StoredRemote,
    ) -> std::result::Result<Arc<PairingHttpClient>, PairingFailure> {
        // Got before anything is held, since getting it may take a while.
        let identity = self.identity.material().await?;
        let mut clients = self
            .remote_clients
            .lock()
            .expect("Remote client lock is not poisoned");
        let standing = self
            .remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .any(|stored| same_pairing(stored, remote));
        if !standing {
            return Err(PairingFailure::new(
                SessionErrorCode::RemoteNotFound,
                "Remote not found",
            ));
        }
        if let Some(client) = clients
            .get(&remote.remote.name)
            .and_then(Weak::upgrade)
            .filter(|client| client.pins(remote.server_pin, remote.generation))
        {
            return Ok(client);
        }
        let tls = self
            .pinned_tls(remote, &identity)
            .map_err(internal_pairing_failure)?;
        let key = PairingKey::of(remote);
        let observer_names = Arc::clone(&self.remote_names);
        let observer_history = Arc::clone(&self.connectivity_history);
        let observer_reason = Arc::clone(&self.last_diagnostic_reason);
        let observer_changes = Arc::clone(&self.connectivity_changes);
        let observer_clock = self.shared_history_clock();
        let connectivity_observer: crate::client::ConnectivityObserver = Arc::new(move |event| {
            let current_name = observer_names
                .lock()
                .expect("Remote name lock is not poisoned")
                .get(&key)
                .cloned();
            let Some(remote_name) = current_name else {
                return;
            };
            let transition = event.transition;
            let reason = event.reason;
            let now_ms = observer_clock();
            observer_history
                .lock()
                .expect("connectivity history lock is not poisoned")
                .record_event(&remote_name, event, now_ms);
            if reason != shaman_protocol::RemoteDiagnosticReason::None {
                observer_reason
                    .lock()
                    .expect("last diagnostic reason lock is not poisoned")
                    .insert(key, reason);
            } else if matches!(
                transition,
                shaman_protocol::ConnectivityTransitionKind::Connected
                    | shaman_protocol::ConnectivityTransitionKind::Recovered
            ) {
                observer_reason
                    .lock()
                    .expect("last diagnostic reason lock is not poisoned")
                    .remove(&key);
            }
            observer_changes.send_modify(|seq| *seq = seq.wrapping_add(1));
        });
        let conn_changes = Arc::clone(&self.connectivity_changes);
        let connection_change_notifier: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            conn_changes.send_modify(|seq| *seq = seq.wrapping_add(1));
        });
        let client = Arc::new(PairingHttpClient {
            generation: remote.generation,
            health_protocol: Some(self.protocol),
            observations: Arc::clone(&self.observations),
            low_data_mode: Arc::clone(&self.low_data_mode),
            backgrounded: Arc::clone(&self.backgrounded),
            carrier_installed: self.packet_changes.clone(),
            connectivity_observer: Some(connectivity_observer),
            connection_change_notifier: Some(connection_change_notifier),
            ..PairingHttpClient::asking_over(tls, self.way_dialer(remote.server_pin))
        });
        clients.insert(remote.remote.name.clone(), Arc::downgrade(&client));
        Ok(client)
    }

    /// The pinned-key PQ mTLS 1.3 config the Remote `remote` is asked through,
    /// proving `identity`: the one kept for that very Pairing and local
    /// identity, and otherwise one made afresh and kept in its place.
    fn pinned_tls(
        &self,
        remote: &StoredRemote,
        identity: &IdentityMaterial,
    ) -> anyhow::Result<PinnedTls> {
        let mut kept = self
            .remote_tls
            .lock()
            .expect("Remote TLS lock is not poisoned");
        let identity_pin = identity.fingerprint();
        if let Some(held) = kept.get(&remote.remote.name).filter(|held| {
            held.server_pin == remote.server_pin
                && held.generation == remote.generation
                && held.identity_pin == identity_pin
        }) {
            return Ok(held.tls.clone());
        }
        let tls = PinnedTls::new(remote.server_pin, identity, None)?;
        kept.insert(
            remote.remote.name.clone(),
            KeptTls {
                server_pin: remote.server_pin,
                identity_pin,
                generation: remote.generation,
                tls: tls.clone(),
            },
        );
        Ok(tls)
    }

    /// Asks each connection the Remote `name` is asked over just now whether
    /// its Serving Server still answers over it, within `deadline` — the one
    /// way of telling a connection that looks alive and is not, as one whose
    /// network was swapped while its holder slept — keeping each that
    /// answers and giving up the rest, so whatever rode them is asked again
    /// over a connection made afresh.
    pub async fn check_connections(
        &self,
        name: &str,
        deadline: tokio::time::Duration,
    ) -> ConnectionsChecked {
        let Some(client) = self.client_of(name) else {
            return ConnectionsChecked::default();
        };
        let connections = client
            .over_ways
            .lock()
            .expect("Pairing client lock is not poisoned")
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let protocol = self.protocol;
        let health_request = || {
            let mut request = Request::get("/health")
                .body(RequestBody::default())
                .expect("a health check is well formed");
            request.headers_mut().extend(protocol.stated());
            request
        };
        let checks = connections
            .iter()
            .map(|connection| connection.check(health_request(), deadline));
        let (mut checked, hostname_checked, lan_checked, staged_dials_checked) =
            futures_util::future::join4(
                futures_util::future::join_all(checks),
                client.check_standing_hostname(health_request(), deadline),
                client.check_standing_lan(health_request(), deadline),
                client.check_in_flight_staged_dials(deadline),
            )
            .await;
        checked.push(hostname_checked);
        checked.push(lan_checked);
        checked.extend(staged_dials_checked);
        let count = |kind| checked.iter().filter(|checked| **checked == kind).count();
        let abandoned = count(CheckedConnection::Abandoned);
        if abandoned > 0 {
            client.abandon_in_flight_dial();
        }
        ConnectionsChecked {
            answered: count(CheckedConnection::Answered),
            given_up: count(CheckedConnection::GivenUp),
            abandoned,
        }
    }

    async fn classify_remote_response(
        &self,
        remote: &StoredRemote,
        client: &Arc<PairingHttpClient>,
        answered: Answered<http::Response<RemoteBody>>,
    ) -> std::result::Result<http::Response<RemoteBody>, PairingFailure> {
        let Answered {
            way,
            direct_key,
            server,
            observation,
            value: response,
        } = answered;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(self.handle_authenticated_revocation(remote, &server, way, observation));
        }
        // Nothing a Remote too old to be spoken with answers is passed on,
        // and the Pairing stands, for its update to heal. One that knows the
        // floor this side states has refused already, doing nothing; this
        // is for one that does not.
        if !self.protocol.speaks_with_stated(response.headers()) {
            self.answered(
                remote,
                client,
                way,
                direct_key,
                RemoteStatus::Behind,
                observation,
            );
            return Err(Behind::Server.refusal());
        }
        if response.status() != StatusCode::CONFLICT {
            self.answered(
                remote,
                client,
                way,
                direct_key,
                RemoteStatus::Available,
                observation,
            );
            return Ok(response);
        }
        let (parts, body) = response.into_parts();
        let body = Limited::new(body, PAIRING_ANSWER_BUDGET)
            .collect()
            .await
            .map_err(|_| {
                PairingFailure::new(
                    SessionErrorCode::PairingOutcomeUnknown,
                    "Remote API conflict response could not be read",
                )
            })?
            .to_bytes();
        let status = serde_json::from_slice::<SessionError>(&body)
            .ok()
            .and_then(|error| behind_status(error.code))
            .unwrap_or(RemoteStatus::Available);
        self.answered(remote, client, way, direct_key, status, observation);
        Ok(http::Response::from_parts(parts, RemoteBody::whole(body)))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn fail_confirmed_writes(&self, fail: bool) {
        self.fail_confirmed_writes.store(fail, Ordering::Release);
    }

    fn write_records(&self, records: &[StoredRemote]) -> anyhow::Result<()> {
        #[cfg(any(test, feature = "test-support"))]
        if self.fail_confirmed_writes.load(Ordering::Acquire)
            && records.iter().all(|r| !r.uncommitted)
        {
            anyhow::bail!("Injected confirmed record failure");
        }
        write_private_json(&self.data_dir.join(REMOTES_FILE), &records)?;

        Ok(())
    }

    /// Flush the current records under the writer lock. Never restore a
    /// removed or superseded pairing from an operation result.
    pub fn save_confirmed_remote(&self, remote: &Remote) -> Result<(), PairingFailure> {
        let _guard = self.changing();
        let records = self.records();
        if !records.iter().any(|r| {
            !r.uncommitted
                && r.remote.edit_revision == remote.edit_revision
                && r.remote.fingerprint == remote.fingerprint
        }) {
            return Err(Self::changed_remote());
        }
        self.write_records(&records)
            .map_err(internal_pairing_failure)
    }

    fn persist_remote(&self, provisional: ProvisionalRemote<'_>) -> Result<u64, PairingFailure> {
        let ProvisionalRemote {
            remote,
            server_pin,
            offer,
            replaced,
            epoch,
            direct_ways,
            review,
        } = provisional;
        let generation = self.change_remotes(|remotes| {
            if self.identity_epoch.load(Ordering::Acquire) != epoch {
                return Err(identity_given_up());
            }
            let reverse = self.reverse_commits.lock().unwrap();
            let matching = || {
                remotes.iter().filter(|r| {
                    r.server_pin == server_pin
                        && !(r.uncommitted
                            && !reverse.contains(&remote.edit_revision)
                            && reverse.contains(&r.remote.edit_revision))
                })
            };
            // An unreviewed redemption may authenticate and prepare, but
            // only an explicit replacement may spend against a known pin.
            if replaced.is_none() && review.is_none() && matching().any(|r| !r.uncommitted) {
                return Err(PairingFailure::new(
                    SessionErrorCode::RemoteNameConflict,
                    "Already paired with this machine. Review the invite and choose Pair again.",
                ));
            }
            if matching().any(|r| r.uncommitted || replaced.is_none() || self.is_withdrawing(r))
                || review.is_some_and(|v| {
                    v.expires <= tokio::time::Instant::now()
                        || !matching().map(|r| &r.remote).eq(&v.verified.previous)
                        || !matching().filter_map(|r| r.offer.as_ref()).eq(&v.offers)
                })
            {
                return Err(Self::changed_remote());
            }
            if remotes
                .iter()
                .any(|known| known.remote.name == remote.name && known.server_pin != server_pin)
            {
                return Err(remote_name_conflict(&remote.name));
            }
            let generation = self.pairings_made.fetch_add(1, Ordering::AcqRel) + 1;
            remotes.push(StoredRemote {
                remote: remote.clone(),
                server_pin,
                answered: Vec::new(),
                generation,
                offer,
                uncommitted: true,
                direct_ways,
            });
            Ok(generation)
        })?;
        self.note_pairing_change();
        Ok(generation)
    }

    /// Publish a single confirmed remote. A manual pairing takes precedence
    /// over an in-flight offer for the same identity.
    fn committed(
        &self,
        generation: u64,
        pin: Fingerprint,
        epoch: u64,
        confirmed: &Remote,
        for_offer: bool,
    ) -> std::result::Result<(Vec<StoredRemote>, bool), PairingFailure> {
        let mut dropped = Vec::new();
        let mut given_up = false;
        let saved = self.publish_records(|remotes| {
            // Judged with the records held, as forgetting every Remote moves
            // the epoch on.
            if self.identity_epoch.load(Ordering::Acquire) != epoch {
                given_up = true;
                return;
            }
            // A manual commit that already won removed our provisional
            // record. Never remove its replacement on a delayed reply.
            if !remotes.iter().any(|r| r.generation == generation) {
                return;
            }
            remotes.retain(|known| {
                let kept = for_offer || known.generation == generation || known.server_pin != pin;
                if !kept && !known.uncommitted {
                    dropped.push(known.clone());
                }
                kept
            });
            if let Some(made) = remotes
                .iter_mut()
                .find(|known| known.generation == generation)
            {
                made.uncommitted = false;
                made.remote.clone_from(confirmed);
            }
        });
        if given_up {
            return Err(identity_given_up());
        }
        if !dropped.is_empty() {
            self.note_pairing_change();
        }
        Ok((dropped, saved.unwrap_or(false)))
    }

    /// Takes back the Remote stored under `generation` by a redemption that
    /// failed, leaving every other as it stood. Held in memory whether or not
    /// the write succeeds, so a failed write never strands a provisional Remote
    /// or its pair-back offer in memory; if the process restarts before the
    /// next write, its `uncommitted` marker drops it on startup.
    fn rollback_remote(&self, generation: u64) {
        self.change_remotes_done(|remotes| {
            remotes.retain(|known| known.generation != generation);
        });
        self.note_pairing_change();
    }
    // What the offer to pair back reads and writes of the records, the
    // offers on them being plain data to the redeemer.

    /// A new offer to the Serving Server whose full pin is `server_pin`, as the
    /// hooks make one: none can be where nothing is attached.
    fn new_offer(
        &self,
        server_pin: Fingerprint,
        ways: &[Way],
    ) -> std::result::Result<StoredMadeOffer, PairingFailure> {
        let mut offered = Err(PairingFailure::new(
            SessionErrorCode::PairBackNotOfferable,
            "This machine does not offer to be reached",
        ));
        self.hooked(|hooks| offered = hooks.offer(self, server_pin, ways));
        offered
    }

    /// The Remotes' records as they stand.
    pub fn records(&self) -> Vec<StoredRemote> {
        self.remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .clone()
    }

    /// The offers recorded on whichever committed Remotes have `pin`.
    pub fn offers_made_to(&self, pin: Fingerprint) -> Vec<StoredMadeOffer> {
        self.remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .filter(|stored| !stored.uncommitted && stored.server_pin == pin)
            .filter_map(|stored| stored.offer.clone())
            .collect()
    }

    /// The offers recorded on in-flight uncommitted Remotes for `pin`, so
    /// pair-back settlement recognizes an offer the Serving Server announces
    /// before its Commit reply returns without exposing it as committed.
    pub fn in_flight_offers_made_to(&self, pin: Fingerprint) -> Vec<StoredMadeOffer> {
        self.remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .filter(|stored| stored.uncommitted && stored.server_pin == pin)
            .filter_map(|stored| stored.offer.clone())
            .collect()
    }

    /// Whether a committed Remote with full pin `pin` is paired.
    pub fn holds_remote_of(&self, pin: Fingerprint) -> bool {
        self.remotes
            .read()
            .expect("Remote record lock is not poisoned")
            .iter()
            .any(|stored| !stored.uncommitted && stored.server_pin == pin)
    }

    /// Ends every offer recorded on committed Remotes under `pin` except any
    /// under `keep`, answering whether that could be stored.
    pub fn keep_only_offer(&self, pin: Fingerprint, keep: Option<Uuid>) -> bool {
        let kept = self.change_remotes(|remotes| {
            for stored in remotes
                .iter_mut()
                .filter(|stored| !stored.uncommitted && stored.server_pin == pin)
            {
                if stored
                    .offer
                    .as_ref()
                    .is_some_and(|offer| Some(offer.id) != keep)
                {
                    stored.offer = None;
                }
            }
            Ok(())
        });
        if let Err(failure) = &kept {
            tracing::warn!(
                "could not store what ended of an offer: {}",
                failure.message
            );
        }
        kept.is_ok()
    }

    /// The client the Remote `name` is asked through just now, where anything
    /// asks it.
    pub fn client_of(&self, name: &str) -> Option<StrongClient> {
        self.remote_clients
            .lock()
            .expect("Remote client lock is not poisoned")
            .get(name)
            .and_then(Weak::upgrade)
    }

    /// Asks the Remote `remote` through `client`, using the shared staged
    /// direct/LAN/WSL/Relay scheduler, for whatever attaches to the redeemer to
    /// say over the Pairing.
    pub async fn ask_over<T, F, Fut>(
        &self,
        remote: &StoredRemote,
        client: &Arc<PairingHttpClient>,
        asking: impl FnMut() -> Request<RequestBody>,
        judging: F,
    ) -> std::result::Result<(Way, T), PairingFailure>
    where
        F: FnMut(std::result::Result<Answer, Unanswered>) -> Fut,
        Fut: Future<Output = WayAttempt<T>>,
    {
        self.ask_remote_staged(remote, client, asking, judging)
            .await
            .map(|answered| (answered.way, answered.value))
    }

    async fn ask_remote_staged<T, F, Fut>(
        &self,
        remote: &StoredRemote,
        client: &Arc<PairingHttpClient>,
        asking: impl FnMut() -> Request<RequestBody>,
        judging: F,
    ) -> std::result::Result<Answered<T>, PairingFailure>
    where
        F: FnMut(std::result::Result<Answer, Unanswered>) -> Fut,
        Fut: Future<Output = WayAttempt<T>>,
    {
        self.ask_remote_staged_with_policy(
            remote,
            client,
            DeliveryPolicy::Repeatable,
            asking,
            judging,
        )
        .await
    }

    fn handle_authenticated_revocation(
        &self,
        remote: &StoredRemote,
        server: &AuthenticatedServerConnection,
        way: Way,
        observation: u64,
    ) -> PairingFailure {
        if self.is_withdrawing(remote) {
            return Self::removed_here();
        }
        if self.record_authenticated_revocation(remote, server, Some(way), observation) {
            self.refused_by(remote);
            return PairingFailure::new(
                SessionErrorCode::PairingAuthenticationFailed,
                "Remote refused this Server's key",
            );
        }
        // Obsolete or superseded 401: never surface a stale revocation
        // (`PairingAuthenticationFailed`) to callers unless the current
        // non-withdrawing Pairing is ALREADY revoked (two concurrent genuine
        // 401s on the same pairing where the newer one landed first).
        if self.is_withdrawing(remote) {
            return Self::removed_here();
        }
        if self.current_pairing_status(remote) == Some(RemoteStatus::Revoked) {
            self.refused_by(remote);
            return PairingFailure::new(
                SessionErrorCode::PairingAuthenticationFailed,
                "Remote refused this Server's key",
            );
        }
        PairingFailure::new(
            SessionErrorCode::PairingConnectionFailed,
            "Remote authentication response was superseded",
        )
    }

    async fn ask_remote_staged_with_policy<T, F, Fut>(
        &self,
        remote: &StoredRemote,
        client: &Arc<PairingHttpClient>,
        policy: DeliveryPolicy,
        asking: impl FnMut() -> Request<RequestBody>,
        judging: F,
    ) -> std::result::Result<Answered<T>, PairingFailure>
    where
        F: FnMut(std::result::Result<Answer, Unanswered>) -> Fut,
        Fut: Future<Output = WayAttempt<T>>,
    {
        let input = self.staged_dial_input_for(remote);
        let on_upgraded = self.connection_upgraded_hook(remote);
        match first_answer_staged_with_policy(
            client,
            &input,
            &self.host_resolver,
            self.direct_dial_limits,
            policy,
            Some(&on_upgraded),
            asking,
            judging,
        )
        .await
        {
            Ok(answered) => Ok(answered),
            Err(NoAnswer::Refused(failure)) => Err(failure),
            Err(NoAnswer::Revoked {
                way,
                server,
                observation,
            }) => Err(self.handle_authenticated_revocation(remote, &server, way, observation)),
            Err(NoAnswer::Incompatible {
                way,
                behind,
                observation,
                ..
            }) => {
                let status = match behind {
                    Behind::Peer => RemoteStatus::Ahead,
                    Behind::Server => RemoteStatus::Behind,
                };
                self.record_remote_connection(remote, status, way, None, observation);
                Err(behind.refusal())
            }
            // Removal cannot prove an act already sent did not happen.
            Err(NoAnswer::Uncertain) if policy == DeliveryPolicy::AtMostOnce => {
                Err(undelivered_or_lost(false))
            }
            Err(NoAnswer::Uncertain) => {
                if self.is_withdrawing(remote) {
                    Err(Self::removed_here())
                } else if self.current_pairing_status(remote) == Some(RemoteStatus::Revoked) {
                    Err(PairingFailure::new(
                        SessionErrorCode::PairingAuthenticationFailed,
                        "Remote refused this Server's key",
                    ))
                } else {
                    Err(undelivered_or_lost(false))
                }
            }
            Err(NoAnswer::Unreached(failures)) => {
                if self.is_withdrawing(remote) {
                    Err(Self::removed_here())
                } else if self.current_pairing_status(remote) == Some(RemoteStatus::Revoked) {
                    Err(PairingFailure::new(
                        SessionErrorCode::PairingAuthenticationFailed,
                        "Remote refused this Server's key",
                    ))
                } else {
                    Err(remote_unreached_failure(&failures))
                }
            }
        }
    }
}

fn stored_allows_way(
    stored: &StoredRemote,
    way: &StagedWay,
    lan_candidate: Option<crate::DiscoveryCandidateKey>,
    policy: DirectAddressPolicy,
) -> bool {
    if lan_candidate.is_some() {
        return !stored.direct_ways_suspended();
    }
    match way {
        StagedWay::Direct(StagedDirectWay::Ip(ip)) => {
            !stored.direct_ways_suspended()
                && stored
                    .staged_dialling_order(policy)
                    .iter()
                    .any(|way| matches!(way, StagedWay::Direct(StagedDirectWay::Ip(w)) if w.key() == ip.key()))
        }
        StagedWay::Direct(StagedDirectWay::Hostname(host)) => {
            !stored.direct_ways_suspended()
                && stored.staged_dialling_order(policy).iter().any(|way| {
                    matches!(way, StagedWay::Direct(StagedDirectWay::Hostname(w)) if w.key() == host.key())
                })
        }
        StagedWay::Wsl { port } => stored
            .remote
            .ways
            .iter()
            .any(|way| matches!(way, Way::Wsl { port: p } if p == port)),
        StagedWay::Relay(relay) => stored
            .remote
            .ways
            .iter()
            .any(|way| matches!(way, Way::Relay(r) if r == relay)),
    }
}

fn reorder_staged_ways_to_match(staged: &[StagedWay], ordered: &[Way]) -> Vec<StagedWay> {
    let mut remaining = staged.to_vec();
    let mut out = Vec::with_capacity(staged.len());
    for way in ordered {
        if let Some(pos) = remaining
            .iter()
            .position(|candidate| match (candidate, way) {
                (StagedWay::Direct(StagedDirectWay::Ip(ip)), Way::Direct(addr)) => {
                    ip.tcp_socket_addr() == *addr
                }
                (StagedWay::Direct(StagedDirectWay::Hostname(h)), Way::Hostname { host, port }) => {
                    h.ports.tcp.get() == *port
                        && h.host.canonical_ascii().eq_ignore_ascii_case(host)
                }
                (StagedWay::Wsl { port: a }, Way::Wsl { port: b }) => a == b,
                (StagedWay::Relay(a), Way::Relay(b)) => a == b,
                _ => false,
            })
        {
            out.push(remaining.remove(pos));
        }
    }
    out.extend(remaining);
    out
}

/// How many requests this Server asks of one Remote at once, by default,
/// awaiting its answer — carried there, or waiting their turn on its
/// connection, a probe of its health among them: as many as a connection
/// carries at once, and as many again. One asked past them is refused at
/// once, as the Remote being too busy to ask just now, rather than waiting.
/// What the Server asks of a Remote on its own — which Relays it Serves
/// through, over the place kept for that — is not among them.
pub const AWAITED_AT_ONCE: usize = 2 * STREAMS_AT_ONCE as usize;

/// How many bytes the bodies of the requests awaiting one Remote's answer
/// hold between them, by default. A request holds room for its body before
/// it is read — as much as it says its body is, or as much as it may be,
/// where it does not say — so one that would hold past them is refused at
/// once, its body unread. A Server holds as many as one Prompt binds of the
/// largest Attachments it uploads.
pub const AWAITED_BODY_BYTES: usize = 64 * 1024 * 1024;

/// How what a Server's Remotes tell of the Relays they Serve through is
/// stored: at most once each interval, however often they tell.
pub struct ToldStore {
    store_interval: tokio::time::Duration,
    /// Whether something told has yet to be stored.
    unstored: AtomicBool,
    /// Whether a store is waiting out its interval, or under way.
    storing: AtomicBool,
    /// Whether the Server has stopped, so nothing more is stored.
    stopped: AtomicBool,
}

impl ToldStore {
    /// Storing at most once each `store_interval`.
    fn every(store_interval: tokio::time::Duration) -> Self {
        Self {
            store_interval,
            unstored: AtomicBool::default(),
            storing: AtomicBool::default(),
            stopped: AtomicBool::default(),
        }
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StoredRemote {
    #[serde(flatten)]
    pub remote: Remote,
    /// Full 32-byte BLAKE3-256 serving identity pin (64 lowercase hex digits on disk).
    #[serde(with = "shaman_relay_protocol::v2::fingerprint_hex")]
    pub server_pin: Fingerprint,
    /// The ways that have answered, the latest first: each kind of way is
    /// dialled in this order ahead of the rest of its kind.
    #[serde(default)]
    pub answered: Vec<Way>,
    /// Which of the Pairings made since this Server started this one is —
    /// none, for one it started with — so a name unpaired and paired again,
    /// even to the same key, is told apart from the Pairing before it.
    #[serde(skip)]
    pub generation: u64,
    /// The offer to pair back this Server made the Remote, until it is
    /// answered, withdrawn, or the Pairing ends with this record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offer: Option<StoredMadeOffer>,
    /// Whether the redemption that stored it has yet to see its commit land:
    /// a Remote the Serving Server may never have made.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub uncommitted: bool,
    /// Persistent direct-way provenance, configured/manual hostnames and IPs,
    /// listener suspension state, and surviving direct success order
    /// (ADR-0119, #507). Omitted on legacy unmarked records until tracked.
    #[serde(default, skip_serializing_if = "StoredDirectWays::is_legacy_unmarked")]
    pub direct_ways: StoredDirectWays,
}

impl StoredRemote {
    /// Whether network direct ways (including manual ways) are currently
    /// suspended due to an authenticated `Closed` listener update.
    pub const fn direct_ways_suspended(&self) -> bool {
        self.direct_ways.is_suspended()
    }

    /// Normalizes mapped IPv4 and drops ineligible direct entries from stored
    /// ways and recent-success history under `policy` without discarding other
    /// ways or existing trust.
    fn sanitize_ways(&mut self, policy: DirectAddressPolicy) {
        self.direct_ways.sanitize(policy);
        self.remote.ways = policy.sanitize_ways(&self.remote.ways);
        if self.direct_ways.is_suspended() {
            self.remote
                .ways
                .retain(|way| !matches!(way, Way::Direct(_)));
        }
        self.answered = policy
            .sanitize_ways(&self.answered)
            .into_iter()
            .filter(|way| self.remote.ways.contains(way))
            .collect();
    }

    /// The Remote's ways in the order each kind of way is dialled in: those
    /// that have answered, the latest first, and then the rest as the
    /// Invite's redeemer ordered them, filtered and normalized under `policy`.
    /// When the Serving listener is known `Closed`, all network direct ways
    /// (including manual ways) are suspended while WSL and Relays remain active.
    pub fn dialling_order(&self, policy: DirectAddressPolicy) -> Vec<Way> {
        let mut ways = policy.sanitize_ways(&self.remote.ways);
        if self.direct_ways.is_suspended() {
            ways.retain(|way| !matches!(way, Way::Direct(_)));
        }
        let mut answered = policy
            .sanitize_ways(&self.answered)
            .into_iter()
            .filter(|way| ways.contains(way))
            .collect::<Vec<_>>();
        if self.direct_ways.tracked && !self.direct_ways.is_suspended() {
            for key in &self.direct_ways.answered_direct {
                if let DirectEndpointKey::Ip(ip_key) = key {
                    let way = Way::Direct(ip_key.tcp_socket_addr());
                    if ways.contains(&way) && !answered.contains(&way) {
                        answered.push(way);
                    }
                }
            }
        }
        answered
            .iter()
            .chain(ways.iter().filter(|way| !answered.contains(way)))
            .cloned()
            .collect()
    }

    /// Full staged Phase 1 dial plan including direct IPs, configured and
    /// invite-only hostnames (deduplicated by canonical key with surviving
    /// recent successes first, and completely suspended when `Closed`), plus
    /// preserved WSL and Relay ways.
    pub fn staged_dialling_order(&self, policy: DirectAddressPolicy) -> Vec<StagedWay> {
        let mut out = Vec::new();
        if self.direct_ways.tracked {
            for direct in self.direct_ways.active_staged_direct_ways(policy) {
                out.push(StagedWay::Direct(direct));
            }
        } else if !self.direct_ways.is_suspended() {
            for way in self.dialling_order(policy) {
                if let Way::Direct(addr) = way
                    && let Ok(offer) = DirectIpOffer::from_socket_addr(addr, policy)
                {
                    out.push(StagedWay::Direct(StagedDirectWay::Ip(
                        offer.into_endpoint(IpProvenance::Automatic),
                    )));
                }
            }
        }
        for way in self.dialling_order(policy) {
            match way {
                Way::Wsl { port } => out.push(StagedWay::Wsl { port }),
                Way::Relay(relay) => out.push(StagedWay::Relay(relay)),
                Way::Direct(_) | Way::Hostname { .. } | Way::Unknown => {}
            }
        }
        out
    }
}

/// Mode parameterizing the shared interface-confined LAN recovery probe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LanProbeMode {
    /// Remote's direct ways are suspended (`StoredListenerState::Closed`).
    Suspended,
    /// Remote is non-suspended and [`RemoteStatus::Unavailable`] (e.g. a
    /// relay-less Remote whose LAN IP changed).
    Unreachable,
}

/// Outcome of [`Redeemer::recover_remote_on_lan_match`].
#[derive(Debug)]
pub enum LanRecoveryDispatch {
    /// Active Relay connection started a bounded background direct retry pass.
    ActiveRelayRetryStarted,
    /// Suspended or unreachable Remote executed a bounded LAN recovery probe.
    Probed {
        mode: LanProbeMode,
        outcome: LanSuspendedProbeOutcome,
    },
    /// Remote was idle/available or otherwise ineligible for opportunistic LAN probing.
    Idle,
}

/// Outcome of a bounded LAN discovery recovery probe for a Remote (ADR-0120, #1174, #1175).
pub enum LanSuspendedProbeOutcome {
    /// Fresh LAN candidate completed full pinned PQ mTLS 1.3 proof and
    /// returned a compatible authenticated `GET /health` response.
    ///
    /// Saved manual and automatic direct ways REMAIN SUSPENDED until an
    /// authenticated `PairingUpdate` confirms reopening; `candidate` is never
    /// persisted to `remotes.json`.
    Proved {
        candidate: DiscoveryCandidateKey,
        health: Box<PairingHealth>,
        carrier: Box<crate::Carrier>,
    },
    /// Another bounded suspended-listener LAN probe is already running for
    /// this Remote (coalesced).
    AlreadyInFlight,
    /// No fresh non-proxied interface-confined LAN candidate was cached.
    NoFreshCandidates,
    /// Remote does not exist, is revoked/withdrawing, or is not suspended.
    NotEligible,
    /// The pinned Serving Server returned an authenticated `401 Unauthorized`
    /// revocation on the proved connection.
    Revoked,
    /// Connection proved the pinned server, but `GET /health` was incompatible,
    /// non-2xx, or malformed.
    IncompatibleOrRejected,
    /// Network/wake/policy/membership changed while the probe was in flight.
    Superseded,
    /// No LAN candidate reached the pinned Serving Server (attempt-scoped
    /// failures, e.g. wrong pin or connection refused — never revokes trust).
    Unreached(AttemptFailures),
}

impl std::fmt::Debug for LanSuspendedProbeOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Proved {
                candidate, health, ..
            } => f
                .debug_struct("Proved")
                .field("candidate", candidate)
                .field("health", health)
                .finish_non_exhaustive(),
            Self::AlreadyInFlight => f.write_str("AlreadyInFlight"),
            Self::NoFreshCandidates => f.write_str("NoFreshCandidates"),
            Self::NotEligible => f.write_str("NotEligible"),
            Self::Revoked => f.write_str("Revoked"),
            Self::IncompatibleOrRejected => f.write_str("IncompatibleOrRejected"),
            Self::Superseded => f.write_str("Superseded"),
            Self::Unreached(failures) => f.debug_tuple("Unreached").field(failures).finish(),
        }
    }
}

/// Seven-axis fencing token binding a staged `PairingUpdate` stream or
/// snapshot to one exact client, serving pin, local identity epoch, pairing
/// generation, network generation, grant generation, and stream generation
/// (Spec #1168, #507).
#[derive(Clone)]
pub struct PairingUpdateFence {
    pub client: Weak<PairingHttpClient>,
    pub server_pin: Fingerprint,
    pub identity_epoch: u64,
    pub pairing_generation: u64,
    pub network_generation: u64,
    pub grant_generation: u64,
    pub stream_generation: u64,
}

/// Outcome of validating and applying an authenticated [`PairingUpdate`] to a
/// [`Redeemer`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PairingUpdateApplyOutcome {
    /// Update validated and passed every fence check; applied to the pairing.
    Applied {
        ways_changed: bool,
        direct_changed: bool,
        relays_changed: bool,
        grant_changed: bool,
        discovery: DiscoveryApplyOutcome,
        direct_retry_triggered: bool,
    },
    /// Rejected during pre-application validation (malformed/oversized/duplicate).
    RejectedInvalidUpdate,
    /// Rejected because local identity epoch changed (identity replaced/reset).
    RejectedStaleIdentity,
    /// Rejected because network generation advanced since the stream began.
    RejectedStaleNetwork,
    /// Rejected because the client no longer stands for this pairing.
    RejectedStaleClient,
    /// Rejected because the `(server_pin, pairing_generation)` pairing ended.
    RejectedStalePairing,
    /// Rejected because the pairing is currently withdrawing.
    RejectedWithdrawing,
    /// Rejected because a newer update stream superseded this stream.
    RejectedStaleStream,
    /// Rejected because a newer grant epoch already landed for this pairing.
    RejectedStaleGrant,
    /// Rejected because the pairing was revoked by the pinned Serving Server.
    RejectedRevoked,
}

fn direct_ways_of(ways: &[Way]) -> Vec<Way> {
    ways.iter()
        .filter(|way| matches!(way, Way::Direct(_) | Way::Hostname { .. }))
        .cloned()
        .collect()
}

fn relay_ways_of(ways: &[Way]) -> Vec<Way> {
    ways.iter()
        .filter(|way| matches!(way, Way::Relay(_)))
        .cloned()
        .collect()
}

/// The room there is among what awaits one Remote's answer: for the requests
/// asked of it, and for their bodies.
pub struct Awaiting {
    requests: Arc<tokio::sync::Semaphore>,
    bytes: Arc<tokio::sync::Semaphore>,
}

impl Awaiting {
    /// Room for `requests` at once, and `bytes` of their bodies.
    fn new(requests: usize, bytes: usize) -> Self {
        Self {
            requests: Arc::new(tokio::sync::Semaphore::new(requests)),
            bytes: Arc::new(tokio::sync::Semaphore::new(bytes)),
        }
    }
}

/// A request's room among what awaits its Remote's answer, and its body's,
/// given back as this goes.
pub struct AwaitingAnswer {
    _request: tokio::sync::OwnedSemaphorePermit,
    _body: tokio::sync::OwnedSemaphorePermit,
    /// What it is room among, held so another asking meanwhile shares it.
    _awaiting: Arc<Awaiting>,
}

/// What came of following what a Serving Server tells of the Relays it
/// Serves through.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Followed {
    /// Nothing asks it through the client any longer, or its Pairing no
    /// longer stands as it did: nothing more is followed.
    LetGo,
    /// It would not tell, or told what no Serving Server says: nothing more
    /// is followed through the client.
    Refused,
    /// No way carried what was asked, or the answer it rode ended: followed
    /// again once the Serving Server answers.
    Lost,
}

/// A Remote's `ways` keeping up with `relays`, the Relays its Serving Server
/// says it Serves through: its eligible direct ways normalized under
/// [`DirectAddressPolicy::STANDARD`], WSL ways as they are, each Relay way
/// still told where it was, and those told newly after them all, as told.
#[cfg(test)]
pub fn kept_up(ways: &[Way], relays: &[String]) -> Vec<Way> {
    kept_up_with_policy(ways, relays, DirectAddressPolicy::STANDARD)
}

/// Like [`kept_up`], applying `policy` when normalizing and filtering direct
/// ways.
#[cfg(test)]
pub fn kept_up_with_policy(
    ways: &[Way],
    relays: &[String],
    policy: DirectAddressPolicy,
) -> Vec<Way> {
    let sanitized = policy.sanitize_ways(ways);
    let told = relays.iter().cloned().map(Way::Relay).collect::<Vec<_>>();
    let mut kept = sanitized
        .iter()
        .filter(|way| matches!(way, Way::Direct(_) | Way::Wsl { .. }) || told.contains(way))
        .cloned()
        .collect::<Vec<_>>();
    kept.extend(told.into_iter().filter(|way| !sanitized.contains(way)));
    kept
}

/// Where among `remotes` the Remote `followed` stands under the Pairing it
/// was followed under, while `client`, still asked through, is the one
/// `clients` say this Server asks it through, and pins that very Pairing.
pub fn followed_at(
    clients: &HashMap<String, Weak<PairingHttpClient>>,
    remotes: &[StoredRemote],
    followed: &StoredRemote,
    client: &Weak<PairingHttpClient>,
) -> Option<usize> {
    let current = clients.get(&followed.remote.name)?;
    let pinned = Weak::ptr_eq(current, client)
        && current
            .upgrade()
            .is_some_and(|current| current.pins(followed.server_pin, followed.generation));
    if !pinned {
        return None;
    }
    remotes
        .iter()
        .position(|stored| same_pairing(stored, followed))
}

/// [`followed_at`], where the Pairing `followed` was followed under may
/// have been renamed since ([`Redeemer::rename_remote`]): found by its key
/// and the time it was made, `followed` takes the name it goes by now. A
/// Server never renames a Remote, so for it this is [`followed_at`].
fn renamed_followed_at(
    clients: &HashMap<String, Weak<PairingHttpClient>>,
    remotes: &[StoredRemote],
    followed: &mut StoredRemote,
    client: &Weak<PairingHttpClient>,
) -> Option<usize> {
    if let Some(now) = remotes.iter().find(|stored| {
        stored.server_pin == followed.server_pin && stored.generation == followed.generation
    }) {
        now.remote.name.clone_into(&mut followed.remote.name);
    }
    followed_at(clients, remotes, followed, client)
}

/// Whether `stored` and `other` are records of the one Pairing: under one
/// name, with one key, and made at one time.
pub fn same_pairing(stored: &StoredRemote, other: &StoredRemote) -> bool {
    stored.remote.name == other.remote.name
        && stored.server_pin == other.server_pin
        && stored.generation == other.generation
}

/// What a Remote that refused what was asked under `code` stands as, where
/// it refused it for one side being too far behind the other:
/// [`RemoteStatus::Ahead`] where it refused this side as behind, and
/// [`RemoteStatus::Behind`] where it found itself below the floor this side
/// states.
fn behind_status(code: SessionErrorCode) -> Option<RemoteStatus> {
    match code {
        SessionErrorCode::PairingPeerBehind => Some(RemoteStatus::Ahead),
        SessionErrorCode::PairingServerBehind => Some(RemoteStatus::Behind),
        _ => None,
    }
}

/// Internal error from [`Redeemer::probe_remote_connection_with_facts`]
/// preserving raw [`AttemptFailures`] so [`Redeemer::probe_remote_with_facts`]
/// can report both the primary [`PairingFailure`] (including actionable Relay
/// remedies) and attempt-scoped identity failure flags.
enum ProbeConnectionError {
    Unreached(AttemptFailures),
    Failure(PairingFailure),
}

impl ProbeConnectionError {
    fn into_failure(self) -> PairingFailure {
        match self {
            Self::Unreached(failures) => remote_unreached_failure(&failures),
            Self::Failure(failure) => failure,
        }
    }
}

/// Maps attempt-scoped [`AttemptFailures`] for an existing paired Remote into a
/// [`PairingFailure`].
///
/// Prefers actionable Relay refusals over attempt-local identity failures so a
/// stale direct address never masks a Relay remedy, and never emits
/// `PairingAuthenticationFailed` so only an authenticated HTTP 401 from the
/// pinned Serving Server can mark a Pairing revoked.
fn remote_unreached_failure(failures: &AttemptFailures) -> PairingFailure {
    match failures.primary() {
        PrimaryUnreached::RelayRefused(refusal) => {
            // A Relay way refused for its cap on the Account says why no way
            // reached the Remote, where its user can do something about it.
            if refusal.code == SessionErrorCode::RelayCapReached {
                PairingFailure::refused(refusal)
            } else if matches!(
                refusal.code,
                SessionErrorCode::RelayLoginNeeded | SessionErrorCode::RelayDifferentAccounts
            ) {
                // Login and account refusals map to `PairingConnectionFailed` so
                // the Remote reads Unreachable like any other no way reached and
                // is tried again while another way may answer or a login from
                // either Account may join them.
                PairingFailure {
                    code: SessionErrorCode::PairingConnectionFailed,
                    message: refusal.message,
                    unreachable: refusal.unreachable,
                    said_by_the_other: false,
                    identity_problem: None,
                    reverse_terms: None,
                }
            } else {
                PairingFailure::new(
                    SessionErrorCode::PairingConnectionFailed,
                    "could not reach Remote at any paired address",
                )
            }
        }
        PrimaryUnreached::UnsupportedStrategy => PairingFailure::new(
            SessionErrorCode::PairingConnectionFailed,
            "Update Shaman on this machine to recognise this identity.",
        ),
        PrimaryUnreached::WrongPin => PairingFailure::new(
            SessionErrorCode::PairingConnectionFailed,
            "Remote presented a key other than its pinned key",
        ),
        PrimaryUnreached::FailedProof => PairingFailure::new(
            SessionErrorCode::PairingConnectionFailed,
            "Remote failed identity verification",
        ),
        PrimaryUnreached::ConnectionFailed => PairingFailure::new(
            SessionErrorCode::PairingConnectionFailed,
            "could not reach Remote at any paired address",
        ),
    }
}

/// Ordered ways for an Invite redemption.
pub fn ordered_ways(
    offered: &[Way],
    chosen: &[Way],
) -> std::result::Result<Vec<Way>, PairingFailure> {
    if chosen.is_empty() {
        return Ok(offered.to_vec());
    }
    let offered_set = offered.iter().collect::<HashSet<_>>();
    let chosen_set = chosen.iter().collect::<HashSet<_>>();
    if offered_set != chosen_set || chosen_set.len() != chosen.len() {
        return Err(PairingFailure::new(
            SessionErrorCode::InvalidInviteWays,
            "ordered addresses must contain each offered address exactly once",
        ));
    }
    Ok(chosen.to_vec())
}

/// Moves what `held` holds under the name `from` to the name `to`.
fn rekey<T>(held: &StdMutex<HashMap<String, T>>, from: &str, to: &str) {
    let mut held = held.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(value) = held.remove(from) {
        held.insert(to.to_owned(), value);
    }
}

/// The failure of a redemption begun under an identity key this Server has
/// since given up, which kept nothing of what it made.
fn identity_given_up() -> PairingFailure {
    PairingFailure::new(
        SessionErrorCode::PairingConnectionFailed,
        "this server's identity changed while it paired, so the pairing was not kept; pair again",
    )
}

pub fn remote_name_conflict(name: &str) -> PairingFailure {
    PairingFailure::new(
        SessionErrorCode::RemoteNameConflict,
        format!("a Remote named `{name}` already exists"),
    )
}

/// What came of carrying a request to a Remote.
pub enum Carried {
    /// The Remote's answer, as it came.
    Answered(http::Response<RemoteBody>),
    /// The request's body is larger than it may be, so nothing was carried.
    TooLarge,
}

/// The body of what a Remote answered a request carried to it, as it came,
/// holding the client it came through — and with it the Remote in view —
/// until it ends, or the Pairing it was asked under does; or, where it had
/// to be read to be judged, as it was read.
pub struct RemoteBody(RemoteBodyKind);

/// What resolves once the Pairing an answer came under no longer stands.
type PairingEnded = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

enum RemoteBodyKind {
    Coming(Box<Coming>),
    Whole(Full<Bytes>),
}

/// An answer's body still coming from its Remote.
struct Coming {
    body: Gunzipped<AnswerBody>,
    interest: Option<StrongClient>,
    /// Where it is given, what ends the body early: an answer still coming
    /// from a Remote no longer held here, a stream of its catalog above all,
    /// is nothing this side reads any longer.
    until: Option<PairingEnded>,
}

impl RemoteBody {
    fn coming(body: Gunzipped<AnswerBody>, interest: StrongClient) -> Self {
        Self(RemoteBodyKind::Coming(Box::new(Coming {
            body,
            interest: Some(interest),
            until: None,
        })))
    }

    /// This body, ended where it is still coming once `ended` resolves.
    fn until(mut self, ended: PairingEnded) -> Self {
        if let RemoteBodyKind::Coming(coming) = &mut self.0 {
            coming.until = Some(ended);
        }
        self
    }

    fn whole(body: Bytes) -> Self {
        Self(RemoteBodyKind::Whole(Full::new(body)))
    }
}

impl http_body::Body for RemoteBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<std::result::Result<http_body::Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        // The Pairing it came under ended, so it ends here: what it held of
        // the Remote, its client among them, is let go at once, and it reads
        // as ended from then on.
        if let RemoteBodyKind::Coming(coming) = &mut this.0
            && let Some(ended) = &mut coming.until
            && ended.as_mut().poll(context).is_ready()
        {
            this.0 = RemoteBodyKind::Whole(Full::default());
            return std::task::Poll::Ready(None);
        }
        match &mut this.0 {
            RemoteBodyKind::Coming(coming) => {
                let frame =
                    std::task::ready!(std::pin::Pin::new(&mut coming.body).poll_frame(context));
                if !matches!(frame, Some(Ok(_))) {
                    coming.interest.take();
                }
                std::task::Poll::Ready(frame)
            }
            RemoteBodyKind::Whole(body) => std::pin::Pin::new(body)
                .poll_frame(context)
                .map_err(|never| match never {}),
        }
    }

    fn is_end_stream(&self) -> bool {
        match &self.0 {
            RemoteBodyKind::Coming(coming) => coming.body.is_end_stream(),
            RemoteBodyKind::Whole(body) => body.is_end_stream(),
        }
    }

    fn size_hint(&self) -> http_body::SizeHint {
        match &self.0 {
            RemoteBodyKind::Coming(coming) => coming.body.size_hint(),
            RemoteBodyKind::Whole(body) => body.size_hint(),
        }
    }
}

/// How what came of a request carried on to a Remote through `client` is
/// judged under `policy`: an answer is passed back as it came; and where none
/// came, the request is asked by another way only when `policy` permits
/// fallback (repeatable, or provably unsent).
pub fn judge_carried(
    answer: std::result::Result<Answer, Unanswered>,
    policy: DeliveryPolicy,
    client: StrongClient,
) -> WayAttempt<http::Response<RemoteBody>> {
    match answer {
        Ok(response) => WayAttempt::Answered(remote_answer(response, client)),
        Err(unanswered)
            if policy.on_unanswered(unanswered.delivered) == DeliveryDecision::OutcomeUncertain =>
        {
            WayAttempt::Rejected(undelivered_or_lost(false))
        }
        Err(_) => WayAttempt::TryNext,
    }
}

/// What the Remote answered a request carried on to it through `client`,
/// passed back as it came, hop-by-hop headers aside and read plain where it
/// came gzipped: the answer holds `client` as its interest lease until its
/// body ends.
fn remote_answer(response: Answer, client: StrongClient) -> http::Response<RemoteBody> {
    let (mut parts, body) = compression::decoded(response).into_parts();
    remove_hop_by_hop_headers(&mut parts.headers);
    http::Response::from_parts(parts, RemoteBody::coming(body, client))
}

/// Outcome of a passive one-shot fetch of `GET /v1/network/topology` over an
/// already-open standing carrier (`#1295`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExistingTopologyFetch {
    Snapshot(NetworkTopologySnapshot),
    NoExistingConnection,
    AccessRestricted,
    ReporterNeedsUpdate,
    LocalNeedsUpdate,
    Unavailable,
}

/// Outcome of opening a passive `GET /v1/network/topology/events` SSE stream
/// over an already-open standing carrier (`#1295`).
pub enum ExistingTopologyStreamOpen {
    Stream(NetworkTopologyEventStream),
    NoExistingConnection,
    AccessRestricted,
    ReporterNeedsUpdate,
    LocalNeedsUpdate,
    Unavailable,
}

/// Outcome of an on-demand `POST /v1/network/topology/connection-details`
/// reveal over an already-open standing carrier (`#1298`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExistingTopologyDetailFetch {
    Detail(Box<DisclosedConnectionDetail>),
    ReferenceExpired,
    NoExistingConnection,
    AccessRestricted,
    ReporterNeedsUpdate,
    LocalNeedsUpdate,
    Unavailable,
}

enum TopologyStatus {
    Ok,
    AccessRestricted,
    ReporterNeedsUpdate,
    LocalNeedsUpdate,
    Unavailable,
}

fn classify_topology_status(
    response: &http::Response<AnswerBody>,
    protocol: PairingProtocol,
) -> TopologyStatus {
    let status = response.status();
    if status.is_success() {
        return TopologyStatus::Ok;
    }
    if status == StatusCode::FORBIDDEN {
        return TopologyStatus::AccessRestricted;
    }
    if status == StatusCode::NOT_FOUND {
        return TopologyStatus::ReporterNeedsUpdate;
    }
    if status == StatusCode::UPGRADE_REQUIRED {
        if let Some(remote_version) = stated_version(response.headers())
            && !protocol.speaks_with(remote_version)
        {
            return TopologyStatus::ReporterNeedsUpdate;
        }
        return TopologyStatus::LocalNeedsUpdate;
    }
    TopologyStatus::Unavailable
}

/// One typed SSE item received from a reporter's
/// `GET /v1/network/topology/events` stream (`#1295`, `#1296`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NetworkTopologyStreamItem {
    /// Initial coherent filtered topology snapshot (`event: snapshot`).
    /// Excluded from sustained traffic budgets.
    Snapshot {
        event: NetworkTopologyEvent,
        wire_bytes: usize,
    },
    /// Numbered filtered topology update (`event: changed`).
    Changed {
        event: NetworkTopologyEvent,
        wire_bytes: usize,
    },
    /// Delivery continuity heartbeat (`event: heartbeat`). Never refreshes
    /// path validation or peer response ages.
    Heartbeat {
        heartbeat: shaman_protocol::NetworkTopologyHeartbeat,
        wire_bytes: usize,
    },
    /// Explicit mid-stream access withdrawal (`event: withdrawn`).
    Withdrawn(shaman_protocol::NetworkTopologyWithdrawn),
}

/// Bounded SSE reader for `GET /v1/network/topology/events` over an existing
/// standing carrier (`#1295`, `#1296`). Drops cleanly when the consumer stops
/// listening.
pub struct NetworkTopologyEventStream {
    connection_id: String,
    reporter_protocol_version: Option<u32>,
    body: AnswerBody,
    buffer: Vec<u8>,
    ended: bool,
}

impl NetworkTopologyEventStream {
    fn new(
        connection_id: String,
        reporter_protocol_version: Option<u32>,
        body: AnswerBody,
    ) -> Self {
        Self {
            connection_id,
            reporter_protocol_version,
            body,
            buffer: Vec::new(),
            ended: false,
        }
    }

    /// Process-local opaque connection ID of the standing carrier carrying
    /// this topology stream, so the viewer can drop the stream immediately if
    /// that carrier is retired/draining (`#1295`).
    pub fn connection_id(&self) -> &str {
        &self.connection_id
    }

    /// Pairing protocol version stated by the reporting server on the SSE
    /// response headers, if present (`#1296`). Used to distinguish v157
    /// reporters (which do not send v158 heartbeats) from v158+ reporters.
    pub fn reporter_protocol_version(&self) -> Option<u32> {
        self.reporter_protocol_version
    }

    /// Reads the next typed [`NetworkTopologyStreamItem`] from the SSE stream,
    /// or returns `None` when the stream closes or errors.
    pub async fn next_item(&mut self) -> Option<NetworkTopologyStreamItem> {
        loop {
            if let Some(frame) = take_sse_frame(&mut self.buffer) {
                if let Some(item) = parse_topology_sse_frame(&frame) {
                    return Some(item);
                }
                continue;
            }
            if self.ended {
                return None;
            }
            match self.body.frame().await {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        if self.buffer.len().saturating_add(data.len()) > PAIRING_ANSWER_BUDGET {
                            self.ended = true;
                            return None;
                        }
                        self.buffer.extend_from_slice(&data);
                    }
                }
                Some(Err(_)) | None => {
                    self.ended = true;
                    return None;
                }
            }
        }
    }

    /// Reads the next [`NetworkTopologyEvent`] (`snapshot` or `changed`),
    /// skipping heartbeats.
    pub async fn next_event(&mut self) -> Option<NetworkTopologyEvent> {
        loop {
            match self.next_item().await? {
                NetworkTopologyStreamItem::Snapshot { event, .. }
                | NetworkTopologyStreamItem::Changed { event, .. } => return Some(event),
                NetworkTopologyStreamItem::Heartbeat { .. } => continue,
                NetworkTopologyStreamItem::Withdrawn(_) => return None,
            }
        }
    }
}

fn take_sse_frame(buffer: &mut Vec<u8>) -> Option<Vec<u8>> {
    // Look for `\n\n` or `\r\n\r\n` frame delimiter.
    let mut i = 0;
    while i + 1 < buffer.len() {
        if buffer[i] == b'\n' && buffer[i + 1] == b'\n' {
            let frame = buffer[..i].to_vec();
            buffer.drain(..i + 2);
            return Some(frame);
        }
        if i + 3 < buffer.len()
            && buffer[i] == b'\r'
            && buffer[i + 1] == b'\n'
            && buffer[i + 2] == b'\r'
            && buffer[i + 3] == b'\n'
        {
            let frame = buffer[..i].to_vec();
            buffer.drain(..i + 4);
            return Some(frame);
        }
        i += 1;
    }
    None
}

fn parse_topology_sse_frame(frame: &[u8]) -> Option<NetworkTopologyStreamItem> {
    let text = std::str::from_utf8(frame).ok()?;
    let mut event_name: Option<&str> = None;
    let mut data_lines = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            event_name = Some(rest.trim());
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    if data_lines.is_empty() {
        return None;
    }
    let payload = data_lines.join("\n");
    let wire_bytes = frame.len();
    match event_name {
        Some(shaman_protocol::NETWORK_TOPOLOGY_HEARTBEAT_EVENT) => {
            let heartbeat =
                serde_json::from_str::<shaman_protocol::NetworkTopologyHeartbeat>(&payload).ok()?;
            Some(NetworkTopologyStreamItem::Heartbeat {
                heartbeat,
                wire_bytes,
            })
        }
        Some(shaman_protocol::NETWORK_TOPOLOGY_WITHDRAWN_EVENT) => {
            let withdrawn =
                serde_json::from_str::<shaman_protocol::NetworkTopologyWithdrawn>(&payload).ok()?;
            Some(NetworkTopologyStreamItem::Withdrawn(withdrawn))
        }
        Some(shaman_protocol::NETWORK_TOPOLOGY_SNAPSHOT_EVENT) => {
            let event = serde_json::from_str::<NetworkTopologyEvent>(&payload).ok()?;
            Some(NetworkTopologyStreamItem::Snapshot { event, wire_bytes })
        }
        Some(shaman_protocol::NETWORK_TOPOLOGY_CHANGED_EVENT) | None => {
            let event = serde_json::from_str::<NetworkTopologyEvent>(&payload).ok()?;
            Some(NetworkTopologyStreamItem::Changed { event, wire_bytes })
        }
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::protocol::PeerGrantPreset;
    use std::{net::SocketAddr, sync::atomic::AtomicUsize, time::Duration};

    use futures_util::{TryStreamExt as _, stream};

    use super::{
        super::{GivenIdentity, PAIRING_PROTOCOL_HEADER, client::paired_http_client},
        *,
    };

    #[derive(Debug)]
    struct AllowAnyClient;

    impl crate::pq::ClientEligibility for AllowAnyClient {
        fn is_eligible(
            &self,
            _identity: &shaman_identity::CanonicalIdentity,
            _enrollment_token: Option<&crate::invite_v2::InviteToken>,
        ) -> bool {
            true
        }
    }

    /// A stand-in Serving Server holding `identity`, at a direct way of its own,
    /// that answers each request as `answer` does.
    async fn answering_at<A, F, B>(identity: &IdentityMaterial, answer: A) -> Way
    where
        A: Fn(http::Request<hyper::body::Incoming>) -> F + Clone + Send + 'static,
        F: Future<Output = http::Response<B>> + Send + 'static,
        B: http_body::Body<Data = Bytes, Error: Into<BoxError>> + Send + 'static,
    {
        let pq = crate::pq::pq_server_config(
            &identity.signer,
            Arc::new(AllowAnyClient),
            vec![super::super::MULTIPLEXED.to_vec()],
            true,
        )
        .unwrap();
        let tls = tokio_rustls::TlsAcceptor::from(pq.config);
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let tls = tls.clone();
                let answer = answer.clone();
                tokio::spawn(async move {
                    let Ok(accepted) = tls.accept(stream).await else {
                        return;
                    };
                    let answering = hyper::service::service_fn(move |request| {
                        let answered = answer(request);
                        async move { Ok::<_, std::convert::Infallible>(answered.await) }
                    });
                    let _ = hyper::server::conn::http2::Builder::new(
                        hyper_util::rt::TokioExecutor::new(),
                    )
                    .serve_connection(hyper_util::rt::TokioIo::new(accepted), answering)
                    .await;
                });
            }
        });
        Way::Direct(address)
    }

    /// How a stand-in Serving Server answers a commit.
    #[derive(Clone)]
    enum Commit {
        /// Refuses it, as one whose Invite died meanwhile does.
        Refused,
        /// Never answers, as one whose redeemer is ended mid-commit sees.
        Unanswered,
        /// Makes the Pairing, once what it holds has been done.
        Made(Arc<dyn Fn() + Send + Sync>),
    }

    /// A stand-in Serving Server holding `identity`, at a direct way of its
    /// own, that answers every preparation and each commit as `commit` says.
    async fn standing_in(identity: &IdentityMaterial, commit: Commit) -> Way {
        answering_at(identity, move |request| {
            let commit = commit.clone();
            async move {
                let body = request.into_body().collect().await.unwrap().to_bytes();
                let asked: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let (status, answer) = if asked["phase"] == "prepare" {
                    (
                        StatusCode::OK,
                        serde_json::json!({
                            "hostname": "workstation",
                            "protocol_version": crate::protocol::PROTOCOL_VERSION,
                        }),
                    )
                } else {
                    match commit {
                        Commit::Refused => (
                            StatusCode::GONE,
                            serde_json::json!({
                                "code": "invite_spent",
                                "message": "Invite has already been spent",
                            }),
                        ),
                        Commit::Unanswered => std::future::pending().await,
                        Commit::Made(first) => {
                            first();
                            (
                                StatusCode::OK,
                                serde_json::json!({
                                    "hostname": "workstation",
                                    "protocol_version": crate::protocol::PROTOCOL_VERSION,
                                }),
                            )
                        }
                    }
                };
                http::Response::builder()
                    .status(status)
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .body(Full::new(Bytes::from(answer.to_string())))
                    .unwrap()
            }
        })
        .await
    }

    /// A synthetic deterministic Fingerprint derived from a label for unit tests.
    fn test_pin(label: &str) -> Fingerprint {
        let mut bytes = [0u8; 32];
        let src = label.as_bytes();
        let len = src.len().min(32);
        bytes[..len].copy_from_slice(&src[..len]);
        Fingerprint::from_bytes(bytes)
    }

    /// A Remote of the pin `server_pin`, named `name`, as a redeemer keeps one.
    fn stored(name: &str, server_pin: Fingerprint) -> StoredRemote {
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: name.to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Direct(SocketAddr::from(([192, 0, 2, 1], 7000)))],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        }
    }

    /// The Remotes a redeemer keeps in `data` before a redemption: the one of
    /// `serving`'s pin between two others, its bytes as kept.
    fn kept_around(data: &tempfile::TempDir, serving: &IdentityMaterial) -> Vec<u8> {
        let remotes = vec![
            stored("laptop", IdentityMaterial::fresh().fingerprint()),
            stored("desk", serving.fingerprint()),
            stored("studio", IdentityMaterial::fresh().fingerprint()),
        ];
        let path = data.path().join(REMOTES_FILE);
        write_private_json(&path, &remotes).unwrap();
        std::fs::read(path).unwrap()
    }

    /// The Invite of `serving`, offering `way`.
    fn invited(serving: &IdentityMaterial, way: Way) -> ParsedInvite {
        let staged_ways = way_to_default_staged_way(&way).into_iter().collect();
        ParsedInvite {
            ways: vec![way],
            staged_ways,
            server_pin: serving.fingerprint(),
            token: crate::invite_v2::InviteToken::from_bytes([7; 32]),
            hostname: "workstation".to_owned(),
        }
    }

    fn replacing_as(name: &str) -> (RedeemInviteRequest, Redemption) {
        (
            RedeemInviteRequest {
                invite: String::new().into(),
                name: Some(name.to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            },
            Redemption {
                peer_name: Some("Pocket".to_owned()),
                replacing: true,
                ..Default::default()
            },
        )
    }

    #[tokio::test]
    async fn invite_verification_refuses_expiry_and_changes_to_records_offers_and_grants() {
        use crate::invite_v2::{InviteV2, encode_invite_v2_with_policy};
        let data = tempfile::tempdir().unwrap();
        let server = IdentityMaterial::fresh();
        let mut desk = redeemer(&data);
        let changed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = changed.clone();
        let commits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = commits.clone();
        let way = answering_at(&server, move |request| {
            let flag = flag.clone();
            let counter = counter.clone();
            async move {
                let body = request.into_body().collect().await.unwrap().to_bytes();
                let asked: serde_json::Value = serde_json::from_slice(&body).unwrap();
                if asked["phase"] != "prepare" {
                    counter.fetch_add(1, Ordering::Relaxed);
                }
                let preset = if flag.load(Ordering::Relaxed) {
                    PeerGrantPreset::Observe
                } else {
                    PeerGrantPreset::Operate
                };
                let mut answer = serde_json::to_value(StatedGrant::from(preset.grant())).unwrap();
                answer["protocol_version"] = crate::protocol::PROTOCOL_VERSION.into();
                answer["hostname"] = "studio".into();
                http::Response::builder()
                    .status(StatusCode::OK)
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .body(Full::new(Bytes::from(answer.to_string())))
                    .unwrap()
            }
        })
        .await;
        let pin = server.fingerprint();
        let text = encode_invite_v2_with_policy(
            &InviteV2 {
                serving_pin: pin,
                hostname: "studio".into(),
                token: crate::new_token(),
                ways: vec![way],
            },
            DirectAddressPolicy::ALLOWING_LOOPBACK,
        )
        .unwrap();
        let prepare = PrepareInviteRequest {
            invite: text,
            ways: vec![],
        };
        let (mut confirm, _) = replacing_as("studio");
        confirm.invite = prepare.invite.clone();
        desk.timings.invite_review_ttl = tokio::time::Duration::from_millis(5);
        let verify = |desk: &Redeemer| {
            let prepare = prepare.clone();
            let desk = desk.clone();
            async move {
                desk.verify_invite(prepare)
                    .await
                    .unwrap_or_else(|e| panic!("{}", e.message))
                    .reference
            }
        };
        let expired = verify(&desk).await;
        tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
        assert!(desk.redeem_review(expired, confirm.clone()).await.is_err());
        desk.timings.invite_review_ttl = tokio::time::Duration::from_secs(10);
        let grant = verify(&desk).await;
        changed.store(true, Ordering::Relaxed);
        assert!(desk.redeem_review(grant, confirm.clone()).await.is_err());
        let record = verify(&desk).await;
        desk.remotes.write().unwrap().push(stored("another", pin));
        assert!(desk.redeem_review(record, confirm.clone()).await.is_err());
        let offer = verify(&desk).await;
        desk.remotes.write().unwrap()[0].offer = Some(StoredMadeOffer {
            id: Uuid::new_v4(),
            made_at: SessionTimestamp::now(),
            withdrawn: false,
            grant: None,
            network_sharing: None,
            reviewed: false,
        });
        assert!(desk.redeem_review(offer, confirm).await.is_err());
        assert_eq!(commits.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn invite_verification_falls_back_after_wrong_proof_and_never_commits() {
        let data = tempfile::tempdir().unwrap();
        let server = IdentityMaterial::fresh();
        let other = IdentityMaterial::fresh();
        let redeemer = redeemer(&data);
        let wrong = standing_in(&other, Commit::Refused).await;
        assert!(
            redeemer
                .prepare_parsed_invite(invited(&server, wrong), vec![])
                .await
                .is_err()
        );
        let wrong = standing_in(&other, Commit::Refused).await;
        let right = standing_in(&server, Commit::Refused).await;
        let mut invite = invited(&server, wrong);
        invite.ways.push(right);
        invite.staged_ways.clear();
        let answer = redeemer
            .prepare_parsed_invite(invite, vec![])
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(answer.fingerprint, server.fingerprint().to_hex());
        assert!(redeemer.list_remotes().is_empty());
    }

    #[tokio::test]
    async fn a_replacing_redemption_whose_commit_fails_leaves_the_remotes_as_they_were_kept() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let before = kept_around(&data, &serving);
        let way = standing_in(&serving, Commit::Refused).await;
        let redeemer = redeemer(&data);

        // Under the name the replaced Remote holds, and under another.
        for name in ["desk", "office"] {
            let (request, redemption) = replacing_as(name);
            let failed = redeemer
                .redeem_as(invited(&serving, way.clone()), request, redemption)
                .await
                .expect_err("the commit was refused");
            assert_eq!(failed.code, SessionErrorCode::InviteSpent);
            assert_eq!(
                std::fs::read(data.path().join(REMOTES_FILE)).unwrap(),
                before,
                "kept as they were, in their order"
            );
            assert_eq!(
                redeemer
                    .list_remotes()
                    .iter()
                    .map(|remote| remote.name.as_str())
                    .collect::<Vec<_>>(),
                ["laptop", "desk", "studio"]
            );
        }
    }

    /// Hooks that note which Remotes the redeemer forgets and redeems.
    #[derive(Default)]
    struct Noted(StdMutex<Vec<String>>);

    impl RedeemerHooks for Noted {
        fn offer(
            &self,
            _redeemer: &Redeemer,
            _server_pin: Fingerprint,
            _ways: &[Way],
        ) -> std::result::Result<StoredMadeOffer, PairingFailure> {
            unreachable!("no offer is asked to be made")
        }

        fn redeemed(&self, _redeemer: &Redeemer, remote: &Remote) {
            self.0
                .lock()
                .unwrap()
                .push(format!("redeemed {}", remote.name));
        }

        fn told(
            &self,
            _redeemer: &Redeemer,
            _remote: &StoredRemote,
            _client: &StrongClient,
            _offer: Option<ToldOffer>,
        ) {
        }

        fn refused(&self, _redeemer: &Redeemer, _pin: Fingerprint) {}

        fn withdrawn(&self, _redeemer: &Redeemer, _pin: Fingerprint) {}

        fn forgotten(&self, _redeemer: &Redeemer, remote: &StoredRemote) {
            self.0
                .lock()
                .unwrap()
                .push(format!("forgot {}", remote.remote.name));
        }

        fn changed(&self, _redeemer: &Redeemer) {}
    }

    #[tokio::test]
    async fn a_pairing_made_whose_records_cannot_be_stored_stands_and_the_next_change_stores_it() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        kept_around(&data, &serving);
        let path = data.path().join(REMOTES_FILE);
        // As the commit lands, nothing can replace the records any more: a
        // directory stands in their place.
        let blocked = path.clone();
        let way = standing_in(
            &serving,
            Commit::Made(Arc::new(move || {
                std::fs::remove_file(&blocked).unwrap();
                std::fs::create_dir(&blocked).unwrap();
                std::fs::write(blocked.join("in the way"), b"").unwrap();
            })),
        )
        .await;
        let redeemer = redeemer(&data);
        let noted = Arc::new(Noted::default());
        redeemer.attach(noted.clone());

        let (request, redemption) = replacing_as("office");
        let made = redeemer
            .redeem_as(invited(&serving, way), request, redemption)
            .await
            .unwrap_or_else(|failure| panic!("refused a Pairing made: {}", failure.message));
        assert_eq!(made.name, "office");
        let held = redeemer.records();
        assert_eq!(
            held.iter()
                .map(|stored| (stored.remote.name.as_str(), stored.uncommitted))
                .collect::<Vec<_>>(),
            [("laptop", false), ("studio", false), ("office", false)],
            "committed, and what it replaced gone"
        );
        assert_eq!(*noted.0.lock().unwrap(), ["forgot desk"]);

        // The next change stores the records whole.
        std::fs::remove_dir_all(&path).unwrap();
        assert!(redeemer.set_remote_icon("laptop", "laptop").is_ok());
        let stored: Vec<StoredRemote> = read_records(&path).unwrap();
        assert_eq!(
            stored
                .iter()
                .map(|stored| (stored.remote.name.as_str(), stored.uncommitted))
                .collect::<Vec<_>>(),
            [("laptop", false), ("studio", false), ("office", false)]
        );
    }

    #[tokio::test]
    async fn a_redemption_ended_mid_commit_is_dropped_as_its_redeemer_opens_again() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let before = kept_around(&data, &serving);
        let way = standing_in(&serving, Commit::Unanswered).await;
        let redeemer = redeemer(&data);

        let (request, redemption) = replacing_as("office");
        let redeeming = tokio::spawn({
            let redeemer = redeemer.clone();
            async move {
                redeemer
                    .redeem_as(invited(&serving, way), request, redemption)
                    .await
            }
        });
        let path = data.path().join(REMOTES_FILE);
        tokio::time::timeout(tokio::time::Duration::from_secs(20), async {
            while std::fs::read(&path).unwrap() == before {
                tokio::time::sleep(tokio::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the Remote is stored ahead of its commit");
        let stored: Vec<StoredRemote> = read_records(&path).unwrap();
        assert_eq!(
            stored
                .iter()
                .map(|stored| (stored.remote.name.as_str(), stored.uncommitted))
                .collect::<Vec<_>>(),
            [
                ("laptop", false),
                ("desk", false),
                ("studio", false),
                ("office", true)
            ],
            "the Remote it replaces stands until the commit lands"
        );
        // The app is ended mid-commit, and opened again.
        redeeming.abort();
        drop(redeemer);

        let reopened = self::redeemer(&data);
        assert!(reopened.drop_uncommitted(), "dropped");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!reopened.drop_uncommitted(), "nothing more");
    }

    /// A redemption under a key given up while it pairs — every Remote
    /// forgotten, as a Server replacing its identity forgets them — keeps
    /// nothing of what it made, and says so, however far it got.
    #[tokio::test]
    async fn a_redemption_under_a_key_given_up_meanwhile_keeps_nothing() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let redeemer = redeemer(&data);
        let forgetting = redeemer.clone();
        let way = standing_in(
            &serving,
            Commit::Made(Arc::new(move || {
                assert!(forgetting.forget_every_remote().is_ok());
            })),
        )
        .await;

        let (request, redemption) = replacing_as("office");
        let Err(refused) = redeemer
            .redeem_as(invited(&serving, way), request, redemption)
            .await
        else {
            panic!("a redemption under a key given up is not kept");
        };
        assert!(
            refused.message.contains("identity changed"),
            "{}",
            refused.message
        );
        assert!(redeemer.list_remotes().is_empty());
        let stored: Vec<StoredRemote> = read_records(&data.path().join(REMOTES_FILE)).unwrap();
        assert!(
            stored.is_empty(),
            "nothing made under the key given up is stored"
        );
    }

    /// A redeemer under `data`, proving itself as a key made for the test,
    /// with the default timings.
    fn redeemer(data: &tempfile::TempDir) -> Redeemer {
        Redeemer::new(
            data.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(IdentityMaterial::fresh())),
            RedeemerTimings {
                direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
                ..RedeemerTimings::default()
            },
        )
        .expect("read the Remotes' records")
    }

    /// A Remote's stored status is only what it last stood as, so one this
    /// build does not know — as the build before it stored for a Remote of
    /// another protocol — reads as not answering just now, and the records
    /// are read rather than the Server refusing to start.
    #[test]
    fn a_stored_status_this_build_does_not_know_reads_as_unavailable() {
        let data = tempfile::tempdir().expect("create a data directory");
        let stored = |status: &str| StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: format!("{status}-remote"),
                fingerprint: "ab12".to_owned(),
                ways: vec![Way::Direct(SocketAddr::from(([192, 0, 2, 1], 7000)))],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: test_pin(status),
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        };
        let records = ["protocol_mismatch", "a_status_added_since_this_build"].map(|status| {
            let mut record = serde_json::to_value(stored(status)).expect("encode a record");
            record["status"] = serde_json::json!(status);
            record
        });
        std::fs::write(
            data.path().join(REMOTES_FILE),
            serde_json::to_vec(&records).expect("encode the records"),
        )
        .expect("write the records");

        let remotes = redeemer(&data).list_remotes();

        assert_eq!(remotes.len(), 2);
        assert!(
            remotes
                .iter()
                .all(|remote| remote.status == RemoteStatus::Unavailable),
            "{remotes:?}"
        );
    }

    /// Whatever is asked of a Remote reads the records, so nothing asked waits
    /// on a change to them being stored; and two changes at once both land.
    #[test]
    fn the_remotes_records_are_read_while_a_change_to_them_is_stored() {
        let data = tempfile::tempdir().expect("create a data directory");
        let redeemer = redeemer(&data);
        let names = |redeemer: &Redeemer| {
            let reading = redeemer.clone();
            let (told, hears) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = told.send(reading.list_remotes().len());
            });
            hears
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("the records are read meanwhile")
        };
        let added = redeemer.change_remotes(|remotes| {
            remotes.push(stored("desk", test_pin("desk-key")));
            assert_eq!(names(&redeemer), 0, "the change has yet to be stored");
            Ok(())
        });
        assert!(added.is_ok());
        assert_eq!(names(&redeemer), 1);
        let dropped = redeemer.change_remotes_done(|remotes| {
            remotes.push(stored("lab", test_pin("lab-key")));
            assert_eq!(names(&redeemer), 1);
        });
        assert!(dropped);

        std::thread::scope(|scope| {
            for at in 0..8 {
                let redeemer = &redeemer;
                scope.spawn(move || {
                    let name = format!("remote-{at}");
                    let added = redeemer.change_remotes(|remotes| {
                        remotes.push(stored(&name, test_pin(&name)));
                        Ok(())
                    });
                    assert!(added.is_ok());
                });
            }
        });
        assert_eq!(names(&redeemer), 10);
        let kept: Vec<StoredRemote> = read_records(&data.path().join(REMOTES_FILE)).unwrap();
        assert_eq!(kept.len(), 10, "and all of it is stored");
    }

    #[test]
    fn a_remote_renamed_keeps_its_place_and_key_and_refuses_a_name_held_or_ruled_out() {
        let data = tempfile::tempdir().expect("create a data directory");
        let redeemer = redeemer(&data);
        let desk_pin = test_pin("desk-key");
        let lab_pin = test_pin("lab-key");
        redeemer
            .change_remotes(|remotes| {
                remotes.extend([stored("desk", desk_pin), stored("lab", lab_pin)]);
                Ok(())
            })
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        let changes = redeemer.pairing_changes();
        let before = *changes.borrow();

        redeemer
            .rename_remote("desk", "study")
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        let names = |redeemer: &Redeemer| {
            redeemer
                .records()
                .into_iter()
                .map(|stored| (stored.remote.name, stored.server_pin))
                .collect::<Vec<_>>()
        };
        let renamed = vec![("study".to_owned(), desk_pin), ("lab".to_owned(), lab_pin)];
        assert_eq!(names(&redeemer), renamed);
        assert_ne!(*changes.borrow(), before, "followers hear of it");
        assert_eq!(names(&self::redeemer(&data)), renamed, "and it is stored");

        let held = redeemer
            .rename_remote("study", "lab")
            .expect_err("a name held");
        assert_eq!(held.code, SessionErrorCode::RemoteNameConflict);
        let ruled_out = redeemer
            .rename_remote("study", "everywhere")
            .expect_err("a name the rule refuses");
        assert_eq!(ruled_out.code, SessionErrorCode::InvalidRemoteName);
        let gone = redeemer
            .rename_remote("desk", "attic")
            .expect_err("no Remote of that name");
        assert_eq!(gone.code, SessionErrorCode::RemoteNotFound);
        redeemer
            .rename_remote("study", "study")
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert_eq!(names(&redeemer), renamed, "nothing changed");
    }

    #[test]
    fn a_remote_keeps_its_direct_ways_and_its_relay_ways_keep_up_with_those_told() {
        let direct = Way::Direct(SocketAddr::from(([192, 0, 2, 1], 7000)));
        let wsl = Way::Wsl { port: 0x5348_0042 };
        let relay = |address: &str| Way::Relay(address.to_owned());
        let ways = vec![
            relay("https://dropped.example.com"),
            direct.clone(),
            wsl.clone(),
            relay("https://kept.example.com"),
        ];
        assert_eq!(
            kept_up(
                &ways,
                &[
                    "https://new.example.com".to_owned(),
                    "https://kept.example.com".to_owned()
                ]
            ),
            [
                direct.clone(),
                wsl.clone(),
                relay("https://kept.example.com"),
                relay("https://new.example.com")
            ],
            "a Relay way still told stays where it was, and one told newly comes after"
        );
        assert_eq!(
            kept_up(&ways, &[]),
            [direct, wsl],
            "the direct and WSL ways stay"
        );
    }

    #[test]
    fn only_relays_told_as_a_serving_server_tells_them_are_taken_up() {
        let told = |relays: serde_json::Value| {
            let line = serde_json::to_vec(&serde_json::json!({
                "direct": { "state": "open_unavailable", "hostnames": null },
                "relays": relays,
            }))
            .unwrap();
            let update: crate::PairingUpdate = serde_json::from_slice(&line).ok()?;
            validate_pairing_update(&update).ok()?;
            Some(update.relays)
        };
        assert_eq!(
            told(serde_json::json!(["https://relay.example.com"])),
            Some(vec!["https://relay.example.com".to_owned()])
        );
        assert_eq!(told(serde_json::json!([])), Some(Vec::new()));
        for unwritten in [
            "relay.example.com",
            "https://Relay.example.com",
            "https://relay.example.com/",
            "https://someone:secret@relay.example.com",
            "https://relay.example.com?next=elsewhere",
            "ftp://relay.example.com",
            "",
        ] {
            assert_eq!(
                told(serde_json::json!([unwritten])),
                None,
                "{unwritten:?} is no Relay's address written the one way"
            );
        }
        assert_eq!(
            told(serde_json::json!([
                "https://relay.example.com",
                "https://relay.example.com"
            ])),
            None,
            "a Relay told twice"
        );
        let many = (0..=crate::protocol::MAX_TOLD_RELAYS)
            .map(|relay| format!("https://relay{relay}.example.com"))
            .collect::<Vec<_>>();
        assert!(told(serde_json::json!(many[..crate::protocol::MAX_TOLD_RELAYS])).is_some());
        assert_eq!(told(serde_json::json!(many)), None, "too many Relays told");
        let long = format!(
            "https://relay.example.com/{}",
            "a".repeat(crate::protocol::MAX_TOLD_RELAY_LEN)
        );
        assert_eq!(told(serde_json::json!([long])), None, "too long an address");
        let with_extra: crate::PairingUpdate = serde_json::from_slice(
            br#"{"direct":{"state":"open_unavailable","hostnames":null},"relays":[],"future_field":["192.0.2.1:7000"]}"#,
        )
        .unwrap();
        assert!(validate_pairing_update(&with_extra).is_ok());
        assert_eq!(with_extra.relays, Vec::<String>::new());
        assert!(
            serde_json::from_slice::<crate::PairingUpdate>(b"not what a Serving Server says")
                .is_err()
        );
    }

    /// Nothing a Serving Server tells in a PairingUpdate is taken in past the
    /// budget, however it comes: in one piece or across several, ending its
    /// line or not.
    #[tokio::test]
    async fn no_telling_is_taken_in_past_the_budget() {
        let telling = |pieces: Vec<Vec<u8>>| {
            PairingUpdateStream::new(http_body_util::StreamBody::new(stream::iter(
                pieces.into_iter().map(|piece| {
                    Ok::<_, std::convert::Infallible>(hyper::body::Frame::data(Bytes::from(piece)))
                }),
            )))
        };
        let told =
            br#"{"direct":{"state":"open_unavailable","hostnames":null},"relays":["https://relay.example.com"]}"#;
        let mut whole = vec![b' '; PAIRING_ANSWER_BUDGET - told.len() - 1];
        whole.extend_from_slice(told);
        whole.push(b'\n');
        let (first, rest) = whole.split_at(PAIRING_ANSWER_BUDGET / 2);
        assert_eq!(
            telling(vec![first.to_vec(), rest.to_vec()])
                .next()
                .await
                .ok()
                .map(|said| said.relays),
            Some(vec!["https://relay.example.com".to_owned()]),
            "a telling as long as the budget, in two pieces"
        );

        let mut past = vec![b' '; PAIRING_ANSWER_BUDGET];
        past.extend_from_slice(
            b"{\"direct\":{\"state\":\"open_unavailable\",\"hostnames\":null},\"relays\":[]}\n",
        );
        for pieces in [
            vec![
                vec![b' '; PAIRING_ANSWER_BUDGET],
                b"{\"direct\":{\"state\":\"open_unavailable\",\"hostnames\":null},\"relays\":[]}\n"
                    .to_vec(),
            ],
            vec![past],
            vec![vec![b' '; PAIRING_ANSWER_BUDGET + 1]],
        ] {
            assert!(
                matches!(
                    telling(pieces).next().await,
                    Err(PairingUpdateStreamError::Invalid(_))
                ),
                "a telling past the budget is refused"
            );
        }
    }

    #[tokio::test]
    async fn the_proxy_looks_no_further_into_a_conflict_than_the_budget() {
        let data = tempfile::tempdir().expect("create a data directory");
        let controller = redeemer(&data);
        let way = Way::Direct(SocketAddr::from(([127, 0, 0, 1], 9)));
        let conflict = |body: Vec<u8>| {
            http::Response::builder()
                .status(StatusCode::CONFLICT)
                .header(
                    PAIRING_PROTOCOL_HEADER,
                    PairingProtocol::CURRENT.header_value(),
                )
                .body(RemoteBody::whole(Bytes::from(body)))
                .expect("a conflict")
        };
        let mismatch = serde_json::to_vec(&SessionError::new(
            SessionErrorCode::PairingPeerBehind,
            "Update Shaman here",
        ))
        .expect("encode a refusal");
        let serving_identity = IdentityMaterial::fresh();
        let remote = StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "workstation".to_owned(),
                fingerprint: serving_identity.fingerprint().to_hex(),
                ways: vec![way.clone()],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: serving_identity.fingerprint(),
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        };
        let server_auth =
            AuthenticatedServerConnection::for_test(serving_identity.identity().clone());
        let client = Arc::new(
            paired_http_client(
                remote.server_pin,
                &controller
                    .identity
                    .material()
                    .await
                    .ok()
                    .expect("make an identity"),
                None,
                controller.way_dialer(remote.server_pin),
            )
            .expect("make a client for the Remote"),
        );
        let obs1 = controller.next_observation();
        assert!(
            controller
                .classify_remote_response(
                    &remote,
                    &client,
                    Answered {
                        way: way.clone(),
                        direct_key: None,
                        server: server_auth.clone(),
                        observation: obs1,
                        value: conflict(mismatch),
                    },
                )
                .await
                .is_ok_and(|response| response.status() == StatusCode::CONFLICT),
            "a conflict within the budget is passed on"
        );
        let obs2 = controller.next_observation();
        let refusal = controller
            .classify_remote_response(
                &remote,
                &client,
                Answered {
                    way,
                    direct_key: None,
                    server: server_auth,
                    observation: obs2,
                    value: conflict(vec![b' '; PAIRING_ANSWER_BUDGET + 1]),
                },
            )
            .await
            .err()
            .expect("a conflict past the budget is not read");
        assert_eq!(
            refusal.code,
            SessionErrorCode::PairingOutcomeUnknown,
            "the Remote answered, so what it was asked may have been done"
        );
    }

    /// How a stand-in Serving Server answers a Peer's `Accept-Encoding`.
    #[derive(Clone, Copy)]
    enum Encoding {
        /// Gzips what it answers where asked, as the Serving listener does.
        Gzipping,
        /// Answers plain whatever was asked, as one older than gzip does.
        Ignoring,
    }

    /// The JSON a stand-in Serving Server answers a listing with.
    fn listing() -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "sessions": vec![serde_json::json!({"title": "Map the workspace"}); 200]
        }))
        .unwrap()
    }

    /// A stand-in Serving Server holding `identity`, at a direct way of its
    /// own, answering its Session API as `encoding` says and telling the
    /// headers of each request it was carried: a listing on `/v1/sessions`,
    /// a refusal of the Peer as behind on `/v1/behind`, and an image's bytes
    /// on anything else. What is asked of it outside its Session API is told
    /// too, and answered as not found.
    async fn serving_api(
        identity: &IdentityMaterial,
        encoding: Encoding,
    ) -> (Way, tokio::sync::mpsc::UnboundedReceiver<http::HeaderMap>) {
        let (seen, asked) = tokio::sync::mpsc::unbounded_channel();
        let way = answering_at(identity, move |request| {
            let seen = seen.clone();
            async move {
                let path = request.uri().path().to_owned();
                let mut answer = http::Response::builder().header(
                    PAIRING_PROTOCOL_HEADER,
                    PairingProtocol::CURRENT.header_value(),
                );
                if path == "/health" {
                    let body = serde_json::json!({
                        "protocol_version": PairingProtocol::CURRENT.version,
                    });
                    return answer
                        .status(StatusCode::OK)
                        .body(Full::new(Bytes::from(body.to_string())))
                        .unwrap()
                        .map(|body| {
                            body.map_err(|never| -> BoxError { match never {} })
                                .boxed_unsync()
                        });
                }
                let _ = seen.send(request.headers().clone());
                if !path.starts_with(PEER_API_PREFIX) {
                    let answer = answer
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::<Bytes>::default());
                    return answer.unwrap().map(|body| {
                        body.map_err(|never| -> BoxError { match never {} })
                            .boxed_unsync()
                    });
                }
                let gzip = matches!(encoding, Encoding::Gzipping)
                    && compression::asks_for_gzip(request.headers());
                let (status, content_type, body) = match path.strip_prefix(PEER_API_PREFIX).unwrap()
                {
                    "/v1/sessions" => (StatusCode::OK, "application/json", listing()),
                    "/v1/behind" => (
                        StatusCode::CONFLICT,
                        "application/json",
                        serde_json::to_vec(&SessionError::new(
                            SessionErrorCode::PairingServerBehind,
                            "Update Shaman on this Server",
                        ))
                        .unwrap(),
                    ),
                    _ => (StatusCode::OK, "image/png", b"\x89PNG".repeat(64)),
                };
                answer = answer
                    .status(status)
                    .header(http::header::CONTENT_TYPE, content_type)
                    .header(http::header::CONTENT_LENGTH, body.len());
                let mut headers = answer.headers_ref().unwrap().clone();
                let body = Bytes::from(body);
                let compressing =
                    compression::compressing(&http::Method::GET, status, &headers).filter(|_| gzip);
                let body = match compressing {
                    Some(compressing) => {
                        let gzipped = compression::compressed(
                            compressing,
                            &mut headers,
                            stream::iter([Ok::<_, BoxError>(body)]),
                        );
                        http_body_util::StreamBody::new(gzipped.map_ok(http_body::Frame::data))
                            .boxed_unsync()
                    }
                    None => Full::new(body)
                        .map_err(|never| match never {})
                        .boxed_unsync(),
                };
                let mut answer = answer.body(body).unwrap();
                *answer.headers_mut() = headers;
                answer
            }
        })
        .await;
        (way, asked)
    }

    /// What a request carrying `headers` asked of `Accept-Encoding`.
    fn accepted(headers: &http::HeaderMap) -> Vec<String> {
        headers
            .get_all(http::header::ACCEPT_ENCODING)
            .iter()
            .map(|value| value.to_str().unwrap().to_owned())
            .collect()
    }

    /// Enrolling states what the Peer speaks, as everything else it asks a
    /// Serving Server does.
    #[tokio::test]
    async fn an_enrollment_states_the_protocol_the_peer_speaks() {
        let serving = IdentityMaterial::fresh();
        let (way, mut seen) = serving_api(&serving, Encoding::Gzipping).await;
        let older = PairingProtocol {
            version: PairingProtocol::CURRENT.floor,
            floor: PairingProtocol::CURRENT.floor,
        };
        let data = tempfile::tempdir().unwrap();
        let dialer = redeemer(&data)
            .with_direct_proxies(DirectProxies::given("", ""))
            .way_dialer(serving.fingerprint());
        let enrollment_token = crate::invite_v2::InviteToken::from_bytes([9; 32]);
        let _ = crate::client::dial_enrollment(
            &[way],
            serving.fingerprint(),
            &enrollment_token,
            &IdentityMaterial::fresh(),
            dialer,
            older,
            &EnrollmentRequest {
                protocol_version: older.version,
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
        )
        .await;
        let headers = seen.recv().await.unwrap();
        assert_eq!(
            crate::speaking::stated_version(&headers),
            Some(older.version)
        );
        assert_eq!(
            headers[crate::PAIRING_FLOOR_HEADER],
            older.floor.to_string()
        );
    }

    /// `redeemer` holding the Remote "workstation", proving `serving`'s pin
    /// at `way`.
    fn holding(redeemer: Redeemer, serving: &IdentityMaterial, way: Way) -> Redeemer {
        let redeemer = redeemer.with_direct_proxies(DirectProxies::given("", ""));
        let server_pin = serving.fingerprint();
        redeemer
            .change_remotes(|remotes| {
                remotes.push(StoredRemote {
                    remote: Remote {
                        edit_revision: Default::default(),
                        name: "workstation".to_owned(),
                        fingerprint: server_pin.to_hex(),
                        ways: vec![way],
                        status: RemoteStatus::Available,
                        icon: None,
                        capabilities: None,
                        posture_ceiling: None,
                        identity: None,
                        network_sharing: Default::default(),
                    },
                    server_pin,
                    answered: Vec::new(),
                    generation: 0,
                    offer: None,
                    uncommitted: false,
                    direct_ways: StoredDirectWays::default(),
                });
                Ok(())
            })
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        redeemer
    }

    /// A stand-in Serving Server's word on what its Peer may do, which a test
    /// changes, and how often it was asked for it.
    #[derive(Clone)]
    struct Granting {
        /// What it says, or that it ends telling it.
        says: watch::Sender<Option<serde_json::Value>>,
        probes: Arc<AtomicUsize>,
    }

    impl Granting {
        /// One saying `capabilities`, or nothing of them, and `version` of what
        /// it speaks; and a redeemer holding it as "workstation".
        async fn held(
            data: &tempfile::TempDir,
            capabilities: Option<&[&str]>,
            version: u32,
        ) -> (Self, Redeemer) {
            let granting = Self {
                says: watch::Sender::new(Some(Self::grant(capabilities))),
                probes: Arc::default(),
            };
            let serving = IdentityMaterial::fresh();
            let answering = granting.clone();
            let way = answering_at(&serving, move |request| {
                let Granting { says, probes } = answering.clone();
                async move {
                    let answer = http::Response::builder().header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    );
                    if request.uri().path() == PAIRING_UPDATES_PATH {
                        let telling = stream::unfold(
                            (says.subscribe(), true),
                            |(mut says, first)| async move {
                                if !first {
                                    says.changed().await.ok()?;
                                }
                                let mut told = says.borrow_and_update().clone()?;
                                told["direct"] = serde_json::json!({ "state": "open_unavailable", "hostnames": null });
                                told["relays"] = serde_json::json!([]);
                                let line = http_body::Frame::data(Bytes::from(format!("{told}\n")));
                                Some((Ok::<_, BoxError>(line), (says, false)))
                            },
                        );
                        return answer
                            .body(http_body_util::StreamBody::new(telling).boxed_unsync())
                            .unwrap();
                    }
                    probes.fetch_add(1, Ordering::SeqCst);
                    let mut health = says.borrow().clone().unwrap_or_default();
                    health["protocol_version"] = version.into();
                    let health = Full::new(Bytes::from(health.to_string()))
                        .map_err(|never| match never {})
                        .boxed_unsync();
                    answer.body(health).unwrap()
                }
            })
            .await;
            (granting, holding(redeemer(data), &serving, way))
        }

        fn grant(capabilities: Option<&[&str]>) -> serde_json::Value {
            capabilities.map_or_else(
                || serde_json::json!({}),
                |capabilities| {
                    serde_json::json!({
                        "capabilities": capabilities,
                        "posture_ceiling": "ask",
                    })
                },
            )
        }

        fn says(&self, capabilities: Option<&[&str]>) {
            self.says.send_replace(Some(Self::grant(capabilities)));
        }

        fn probed(&self) -> usize {
            self.probes.load(Ordering::SeqCst)
        }
    }

    /// Waits on "workstation" for `wanted` through `redeemer`.
    fn waiting(redeemer: &Redeemer, wanted: Option<PeerCapability>) -> tokio::task::JoinHandle<()> {
        let redeemer = redeemer.clone();
        tokio::spawn(async move { redeemer.allowed_again("workstation", wanted).await })
    }

    /// That `wait` ends.
    async fn ends(wait: tokio::task::JoinHandle<()>, why: &str) {
        tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .unwrap_or_else(|_| panic!("the wait never ends: {why}"))
            .unwrap();
    }

    /// That `wait` goes on, having asked `granting` how it stands and no more.
    async fn goes_on(wait: &mut tokio::task::JoinHandle<()>, granting: &Granting, probed: usize) {
        assert!(
            tokio::time::timeout(Duration::from_millis(75), wait)
                .await
                .is_err(),
            "it still refuses"
        );
        assert_eq!(granting.probed(), probed);
    }

    /// Nothing is waited for of a Remote that is not there to wait on, or that
    /// refuses nothing by now.
    #[tokio::test]
    async fn a_remote_that_no_longer_refuses_is_worth_asking_at_once() {
        const CURRENT: u32 = PairingProtocol::CURRENT.version;
        let reads = Some(PeerCapability::SessionsRead);
        let data = || tempfile::tempdir().unwrap();

        let kept = data();
        let (granting, redeemer) = Granting::held(&kept, Some(&[]), CURRENT).await;
        tokio::time::timeout(
            Duration::from_secs(10),
            redeemer.allowed_again("laptop", reads),
        )
        .await
        .expect("no Remote goes by that name");
        assert_eq!(granting.probed(), 0);

        for (says, version, why) in [
            (Some(&["sessions:read"][..]), CURRENT, "it allows it by now"),
            (None, CURRENT, "it says nothing of what it allows"),
            (
                Some(&[]),
                PairingProtocol::CURRENT.floor - 1,
                "it is behind, which whoever asks is told of",
            ),
        ] {
            let kept = data();
            let (granting, redeemer) = Granting::held(&kept, says, version).await;
            ends(waiting(&redeemer, reads), why).await;
            assert_eq!(granting.probed(), 1, "{why}");
        }

        // A port that was free a moment ago, and that nothing listens at.
        let nobody = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .and_then(|listener| listener.local_addr())
            .unwrap();
        let kept = data();
        let away = holding(
            self::redeemer(&kept),
            &IdentityMaterial::fresh(),
            Way::Direct(nobody),
        );
        ends(waiting(&away, reads), "it is out of reach").await;
    }

    /// Refused still, it is asked once how it stands and then only listened to,
    /// until it allows what was wanted or comes to refuse for another reason.
    #[tokio::test]
    async fn a_remote_that_refuses_still_is_waited_on_until_something_else_is_so() {
        type Ending = fn(&Granting, &Redeemer);
        let endings: [(&str, Ending); 5] = [
            ("it allows it", |granting, _| {
                granting.says(Some(&["usage:read", "sessions:read"]));
            }),
            ("it says no longer what it allows", |granting, _| {
                granting.says(None);
            }),
            ("it tells nothing more", |granting, _| {
                granting.says.send_replace(None);
            }),
            ("it goes by another name", |_, redeemer| {
                redeemer
                    .rename_remote("workstation", "desk")
                    .unwrap_or_else(|failure| panic!("{}", failure.message));
            }),
            ("it was removed", |_, redeemer| {
                redeemer
                    .delete_remote("workstation")
                    .unwrap_or_else(|failure| panic!("{}", failure.message));
            }),
        ];
        for (why, ending) in endings {
            let data = tempfile::tempdir().unwrap();
            let (granting, redeemer) =
                Granting::held(&data, Some(&[]), PairingProtocol::CURRENT.version).await;
            let mut wait = waiting(&redeemer, Some(PeerCapability::SessionsRead));
            goes_on(&mut wait, &granting, 1).await;
            granting.says(Some(&["usage:read"]));
            goes_on(&mut wait, &granting, 1).await;
            ending(&granting, &redeemer);
            ends(wait, why).await;
            assert_eq!(granting.probed(), 1, "{why}");
        }

        // Where what was wanted has no name here, any change may be it.
        let data = tempfile::tempdir().unwrap();
        let (granting, redeemer) =
            Granting::held(&data, Some(&[]), PairingProtocol::CURRENT.version).await;
        let mut wait = waiting(&redeemer, None);
        goes_on(&mut wait, &granting, 1).await;
        granting.says(Some(&["usage:read"]));
        ends(wait, "what it allows moved").await;
    }

    /// What the Remote answers `path`, carried with `accept_encoding` as the
    /// caller's own: its headers and its body as read.
    async fn asked(
        redeemer: &Redeemer,
        path: &str,
        accept_encoding: Option<&str>,
    ) -> (http::HeaderMap, Bytes) {
        let mut request = Request::get(path);
        if let Some(accept_encoding) = accept_encoding {
            request = request.header(http::header::ACCEPT_ENCODING, accept_encoding);
        }
        let Ok(Carried::Answered(answer)) = redeemer
            .ask_remote(
                "workstation",
                request.body(Full::<Bytes>::default()).unwrap(),
                None,
                1024,
            )
            .await
        else {
            panic!("the Remote answers {path}");
        };
        let (parts, body) = answer.into_parts();
        (parts.headers, body.collect().await.unwrap().to_bytes())
    }

    /// Hooks that count each Remote said to have refused this Server's key.
    #[derive(Default)]
    struct Refusals(std::sync::atomic::AtomicUsize);

    impl RedeemerHooks for Refusals {
        fn offer(
            &self,
            _redeemer: &Redeemer,
            _server_pin: Fingerprint,
            _ways: &[Way],
        ) -> std::result::Result<StoredMadeOffer, PairingFailure> {
            unreachable!("no offer is asked to be made")
        }

        fn redeemed(&self, _redeemer: &Redeemer, _remote: &Remote) {}

        fn told(
            &self,
            _redeemer: &Redeemer,
            _remote: &StoredRemote,
            _client: &StrongClient,
            _offer: Option<ToldOffer>,
        ) {
        }

        fn refused(&self, _redeemer: &Redeemer, _pin: Fingerprint) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }

        fn withdrawn(&self, _redeemer: &Redeemer, _pin: Fingerprint) {}

        fn forgotten(&self, _redeemer: &Redeemer, _remote: &StoredRemote) {}

        fn changed(&self, _redeemer: &Redeemer) {}
    }

    /// What a Remote refuses this Server, asked while their Pairing stood and
    /// answered once this Server removed it, is that removal and never the
    /// Remote's own: nobody hears the Remote refused this Server's key, and
    /// what was asked is answered as of a Remote no longer held here.
    #[tokio::test]
    async fn a_refusal_answered_after_this_server_removed_the_remote_is_that_removal() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let answer = Arc::new(tokio::sync::Notify::new());
        let asked = Arc::new(tokio::sync::Notify::new());
        let way = answering_at(&serving, {
            let answer = answer.clone();
            let asked = asked.clone();
            move |_request| {
                let answer = answer.clone();
                let asked = asked.clone();
                async move {
                    asked.notify_one();
                    answer.notified().await;
                    http::Response::builder()
                        .status(StatusCode::UNAUTHORIZED)
                        .header(
                            PAIRING_PROTOCOL_HEADER,
                            PairingProtocol::CURRENT.header_value(),
                        )
                        .body(Full::<Bytes>::default())
                        .unwrap()
                        .map(|body| {
                            body.map_err(|never| -> BoxError { match never {} })
                                .boxed_unsync()
                        })
                }
            }
        })
        .await;
        let redeemer = holding(redeemer(&data), &serving, way);
        let refusals = Arc::new(Refusals::default());
        redeemer.attach(refusals.clone());

        let asking = tokio::spawn({
            let redeemer = redeemer.clone();
            async move {
                redeemer
                    .ask_remote(
                        "workstation",
                        Request::get("/v1/sessions")
                            .body(Full::<Bytes>::default())
                            .unwrap(),
                        None,
                        1024,
                    )
                    .await
            }
        });
        asked.notified().await;
        assert!(redeemer.delete_remote("workstation").is_ok());
        answer.notify_one();
        let Err(failure) = asking.await.unwrap() else {
            panic!("a refusal is no answer");
        };
        assert_eq!(failure.code, SessionErrorCode::RemoteNotFound);
        assert_eq!(
            refusals.0.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "nobody hears the Remote refused this Server"
        );
        redeemer.shutdown().await;
    }

    /// A redeemer asks for gzip in place of whatever its caller asked, and
    /// reads what came gzipped plain, before even a refusal is judged: so a
    /// reader over it, and a Client of the Server it serves, never learn of
    /// the coding. An Attachment's bytes come as they are.
    #[tokio::test]
    async fn a_remote_is_asked_for_gzip_and_what_it_gzips_is_read_plain() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let (way, mut seen) = serving_api(&serving, Encoding::Gzipping).await;
        let redeemer = holding(redeemer(&data), &serving, way);

        let (headers, body) = asked(&redeemer, "/v1/sessions", Some("br")).await;
        assert_eq!(
            accepted(&seen.recv().await.unwrap()),
            ["gzip"],
            "the redeemer's ask alone"
        );
        assert_eq!(body, listing());
        assert!(!headers.contains_key(http::header::CONTENT_ENCODING));
        assert!(!headers.contains_key(http::header::CONTENT_LENGTH));

        let (headers, body) = asked(&redeemer, "/v1/attachments/a", None).await;
        assert_eq!(accepted(&seen.recv().await.unwrap()), ["gzip"]);
        assert_eq!(
            body,
            b"\x89PNG".repeat(64),
            "an image's bytes come as they are"
        );
        assert_eq!(headers[http::header::CONTENT_LENGTH], "256");

        let (_, body) = asked(&redeemer, "/v1/behind", None).await;
        assert_eq!(
            serde_json::from_slice::<SessionError>(&body).unwrap().code,
            SessionErrorCode::PairingServerBehind
        );
        assert_eq!(
            redeemer.list_remotes()[0].status,
            RemoteStatus::Behind,
            "a gzipped refusal is judged as one sent plain"
        );
        redeemer.shutdown().await;
    }

    /// A Peer that does not ask is answered plain, and a Serving Server that
    /// ignores the ask is read as it answered.
    #[tokio::test]
    async fn a_peer_that_does_not_ask_and_a_server_that_ignores_the_ask_speak_plain() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let (way, mut seen) = serving_api(&serving, Encoding::Gzipping).await;
        let plain = holding(redeemer(&data).asking_plain(), &serving, way);

        let (headers, body) = asked(&plain, "/v1/sessions", None).await;
        assert!(
            accepted(&seen.recv().await.unwrap()).is_empty(),
            "nothing is asked"
        );
        assert_eq!(body, listing());
        assert_eq!(
            headers[http::header::CONTENT_LENGTH],
            listing().len().to_string()
        );
        plain.shutdown().await;

        let data = tempfile::tempdir().unwrap();
        let older = IdentityMaterial::fresh();
        let (way, mut seen) = serving_api(&older, Encoding::Ignoring).await;
        let asking = holding(redeemer(&data), &older, way);

        let (headers, body) = asked(&asking, "/v1/sessions", None).await;
        assert_eq!(accepted(&seen.recv().await.unwrap()), ["gzip"]);
        assert_eq!(body, listing());
        assert_eq!(
            headers[http::header::CONTENT_LENGTH],
            listing().len().to_string()
        );
        asking.shutdown().await;
    }

    /// A redeemer is bounded by the timings it is given, not a Server's: a
    /// Remote that takes its connection and never answers is removed,
    /// unacknowledged, within the withdrawal timeout injected here, however
    /// long its handshake is given.
    #[tokio::test]
    async fn a_redeemer_gives_a_silent_remote_no_longer_than_its_own_timings_say() {
        let data = tempfile::tempdir().unwrap();
        let silent = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let way = Way::Direct(silent.local_addr().unwrap());
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = silent.accept().await {
                held.push(socket);
            }
        });
        let redeemer = Redeemer::new(
            data.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(IdentityMaterial::fresh())),
            RedeemerTimings {
                handshake_timeout: tokio::time::Duration::from_secs(60),
                withdrawal_timeout: tokio::time::Duration::from_millis(50),
                direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
                ..RedeemerTimings::default()
            },
        )
        .unwrap()
        .with_direct_proxies(DirectProxies::given("", ""));
        let server_pin = IdentityMaterial::fresh().fingerprint();
        redeemer
            .change_remotes(|remotes| {
                remotes.push(StoredRemote {
                    remote: Remote {
                        edit_revision: Default::default(),
                        name: "silent".to_owned(),
                        fingerprint: server_pin.to_hex(),
                        ways: vec![way],
                        status: RemoteStatus::Available,
                        icon: None,
                        capabilities: None,
                        posture_ceiling: None,
                        identity: None,
                        network_sharing: Default::default(),
                    },
                    server_pin,
                    answered: Vec::new(),
                    generation: 0,
                    offer: None,
                    uncommitted: false,
                    direct_ways: StoredDirectWays::default(),
                });
                Ok(())
            })
            .unwrap_or_else(|failure| panic!("{}", failure.message));

        let removal = tokio::time::timeout(
            tokio::time::Duration::from_secs(2),
            redeemer.remove_remote("silent"),
        )
        .await
        .expect("removing waits out the injected withdrawal timeout, not the handshake's")
        .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert!(!removal.acknowledged);
        assert!(redeemer.list_remotes().is_empty());
        assert_eq!(
            std::fs::read_to_string(data.path().join(REMOTES_FILE))
                .unwrap()
                .trim(),
            "[]"
        );
    }

    /// A `/health` probe started before a live `OFFERED_RELAYS_PATH` Grant
    /// update arrives cannot overwrite that newer Grant when its older response
    /// finishes later.
    #[tokio::test]
    async fn a_stale_health_probe_cannot_overwrite_a_newer_grant_told_over_the_live_stream() {
        let data = tempfile::tempdir().unwrap();
        let says = watch::Sender::new(Some(Granting::grant(Some(&[]))));
        let probes = Arc::new(AtomicUsize::new(0));
        let stale_probe_reached = Arc::new(tokio::sync::Notify::new());
        let release_stale_probe = Arc::new(tokio::sync::Notify::new());
        let serving = IdentityMaterial::fresh();
        let way = answering_at(&serving, {
            let says = says.clone();
            let probes = Arc::clone(&probes);
            let stale_probe_reached = Arc::clone(&stale_probe_reached);
            let release_stale_probe = Arc::clone(&release_stale_probe);
            move |request| {
                let says = says.clone();
                let probes = Arc::clone(&probes);
                let stale_probe_reached = Arc::clone(&stale_probe_reached);
                let release_stale_probe = Arc::clone(&release_stale_probe);
                async move {
                    let answer = http::Response::builder().header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    );
                    if request.uri().path() == PAIRING_UPDATES_PATH {
                        let telling = stream::unfold(
                            (says.subscribe(), true),
                            |(mut says, first)| async move {
                                if !first {
                                    says.changed().await.ok()?;
                                }
                                let mut told = says.borrow_and_update().clone()?;
                                told["direct"] = serde_json::json!({ "state": "open_unavailable", "hostnames": null });
                                told["relays"] = serde_json::json!([]);
                                let line = http_body::Frame::data(Bytes::from(format!("{told}\n")));
                                Some((Ok::<_, BoxError>(line), (says, false)))
                            },
                        );
                        return answer
                            .body(http_body_util::StreamBody::new(telling).boxed_unsync())
                            .unwrap();
                    }
                    let attempt = probes.fetch_add(1, Ordering::SeqCst) + 1;
                    // Snapshot the older Grant before pausing so the response
                    // is genuinely stale when released after the live update.
                    let mut health = says.borrow().clone().unwrap_or_default();
                    health["protocol_version"] = PairingProtocol::CURRENT.version.into();
                    if attempt == 2 {
                        stale_probe_reached.notify_one();
                        release_stale_probe.notified().await;
                    }
                    let health = Full::new(Bytes::from(health.to_string()))
                        .map_err(|never| match never {})
                        .boxed_unsync();
                    answer.body(health).unwrap()
                }
            }
        })
        .await;
        let redeemer = holding(redeemer(&data), &serving, way);
        let reads = Some(PeerCapability::SessionsRead);

        // First waiter probes `/health`, begins live following, and parks on `[]`.
        let first = waiting(&redeemer, reads);
        let workstation = redeemer
            .stored_remote("workstation")
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        tokio::time::timeout(Duration::from_secs(5), async {
            while redeemer.grant_told_epoch(&workstation) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("live stream delivered initial Grant");

        // Second waiter starts `/health` while paused; server snapshots `[]`
        // and holds the response.
        let second = waiting(&redeemer, reads);
        tokio::time::timeout(Duration::from_secs(5), stale_probe_reached.notified())
            .await
            .expect("second probe reached the server");

        // Live stream delivers the updated Grant (`sessions:read`).
        let mut told_changes = redeemer.told_changes();
        says.send_replace(Some(Granting::grant(Some(&["sessions:read"]))));
        tokio::time::timeout(Duration::from_secs(5), told_changes.changed())
            .await
            .expect("live stream updated Grant to sessions:read")
            .unwrap();

        // Release the stale `/health` response carrying `[]`: it must not
        // clobber `sessions:read`.
        release_stale_probe.notify_one();
        ends(first, "first waiter wakes on live Grant").await;
        ends(second, "second waiter sees live Grant, not its stale probe").await;

        let held = redeemer
            .stored_remote("workstation")
            .unwrap_or_else(|failure| panic!("{}", failure.message))
            .remote
            .grant()
            .expect("Grant held");
        assert!(
            held.allows(PeerCapability::SessionsRead),
            "stale /health response must not overwrite newer live Grant: {held:?}"
        );
        redeemer.shutdown().await;
    }

    /// Starts a stand-in direct server using a custom `TlsAcceptor` that
    /// answers `200 OK` to every request.
    async fn custom_tls_way(tls: tokio_rustls::TlsAcceptor) -> Way {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let tls = tls.clone();
                tokio::spawn(async move {
                    let Ok(accepted) = tls.accept(stream).await else {
                        return;
                    };
                    let answering = hyper::service::service_fn(|_req| async {
                        Ok::<_, std::convert::Infallible>(
                            http::Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::from_static(b"{}")))
                                .unwrap(),
                        )
                    });
                    let _ = hyper::server::conn::http2::Builder::new(
                        hyper_util::rt::TokioExecutor::new(),
                    )
                    .serve_connection(hyper_util::rt::TokioIo::new(accepted), answering)
                    .await;
                });
            }
        });
        Way::Direct(address)
    }

    fn holding_with_ways(
        redeemer: Redeemer,
        serving: &IdentityMaterial,
        ways: Vec<Way>,
        grant: PeerGrant,
    ) -> Redeemer {
        let redeemer = redeemer.with_direct_proxies(DirectProxies::given("", ""));
        let server_pin = serving.fingerprint();
        let mut remote = Remote {
            edit_revision: Default::default(),
            name: "workstation".to_owned(),
            fingerprint: server_pin.to_hex(),
            ways,
            status: RemoteStatus::Available,
            icon: Some("desktop".to_owned()),
            capabilities: None,
            posture_ceiling: None,
            identity: Some(saved_identity_details(serving.identity())),
            network_sharing: Default::default(),
        };
        remote.hear_grant(Some(grant));
        redeemer
            .change_remotes(|remotes| {
                remotes.push(StoredRemote {
                    remote,
                    server_pin,
                    answered: Vec::new(),
                    generation: 1,
                    offer: None,
                    uncommitted: false,
                    direct_ways: StoredDirectWays::default(),
                });
                Ok(())
            })
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        redeemer
    }

    /// Wrong pins, unsupported identity strategies, and failed cryptographic
    /// proofs keep trying other eligible ways and, when none succeed, preserve
    /// the pairing, grants, and saved state without ever marking the remote
    /// revoked.
    #[tokio::test]
    async fn wrong_pin_unsupported_strategy_and_failed_proof_preserve_pairing_grants_and_state() {
        let serving = IdentityMaterial::fresh();
        let impostor_a = IdentityMaterial::fresh();
        let impostor_b = IdentityMaterial::fresh();

        let valid_way = answering_at(&serving, |request| async move {
            let answer = http::Response::builder()
                .status(StatusCode::OK)
                .header(
                    PAIRING_PROTOCOL_HEADER,
                    PairingProtocol::CURRENT.header_value(),
                );
            if request.uri().path() == "/health" {
                let body = serde_json::json!({
                    "protocol_version": PairingProtocol::CURRENT.version,
                    "capabilities": ["sessions:read", "sessions:operate"],
                    "posture_ceiling": "ask",
                });
                return answer
                    .body(Full::new(Bytes::from(body.to_string())))
                    .unwrap();
            }
            if request.uri().path() == PAIRING_UPDATES_PATH {
                return answer
                    .body(Full::new(Bytes::from(
                        "{\"direct\":{\"state\":\"open_unavailable\",\"hostnames\":null},\"relays\":[],\"capabilities\":[\"sessions:read\",\"sessions:operate\"],\"posture_ceiling\":\"ask\"}\n",
                    )))
                    .unwrap();
            }
            answer.body(Full::new(Bytes::from_static(b"ok"))).unwrap()
        })
        .await;
        let wrong_a = answering_at(&impostor_a, |_| async {
            http::Response::builder()
                .status(StatusCode::OK)
                .body(Full::new(Bytes::from_static(b"{}")))
                .unwrap()
        })
        .await;
        let wrong_b = answering_at(&impostor_b, |_| async {
            http::Response::builder()
                .status(StatusCode::OK)
                .body(Full::new(Bytes::from_static(b"{}")))
                .unwrap()
        })
        .await;
        let unsupported_way = custom_tls_way(crate::pq::tls::test_acceptors::unsupported_strategy(
            &serving,
        ))
        .await;
        let bad_proof_way =
            custom_tls_way(crate::pq::tls::test_acceptors::corrupt_proof(&serving)).await;

        let saved_grant = PeerGrant::new(
            [
                PeerCapability::SessionsRead,
                PeerCapability::SessionsOperate,
            ],
            crate::protocol::PostureCeiling::Ask,
        );
        let saved_identity = Some(saved_identity_details(serving.identity()));

        // 1. Wrong pin + unsupported strategy + failed proof ahead of valid route -> valid wins.
        {
            let data = tempfile::tempdir().unwrap();
            let redeemer = holding_with_ways(
                redeemer(&data),
                &serving,
                vec![
                    wrong_a.clone(),
                    unsupported_way.clone(),
                    bad_proof_way.clone(),
                    valid_way.clone(),
                ],
                saved_grant.clone(),
            );
            let refusals = Arc::new(Refusals::default());
            redeemer.attach(refusals.clone());

            let health = redeemer
                .probe_remote("workstation")
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert_eq!(health.status, RemoteStatus::Available);
            let carried = redeemer
                .ask_remote(
                    "workstation",
                    Request::get("/v1/sessions")
                        .body(Full::<Bytes>::default())
                        .unwrap(),
                    None,
                    1024,
                )
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert!(matches!(carried, Carried::Answered(_)));
            assert_eq!(refusals.0.load(Ordering::SeqCst), 0);
            let stored = redeemer.stored_remote("workstation").ok().unwrap();
            assert_eq!(stored.remote.status, RemoteStatus::Available);
            assert_eq!(stored.remote.grant(), Some(saved_grant.clone()));
            assert_eq!(stored.remote.identity, saved_identity);
            redeemer.shutdown().await;
        }

        // 2. All wrong pins, unsupported strategy only, and failed proof only:
        //    NONE may mark Revoked or clobber pairing, grants, or saved state.
        for (label, bad_ways) in [
            ("all wrong pins", vec![wrong_a.clone(), wrong_b.clone()]),
            ("unsupported strategy", vec![unsupported_way.clone()]),
            ("failed proof", vec![bad_proof_way.clone()]),
        ] {
            let data = tempfile::tempdir().unwrap();
            let redeemer = holding_with_ways(
                redeemer(&data),
                &serving,
                bad_ways.clone(),
                saved_grant.clone(),
            );
            let refusals = Arc::new(Refusals::default());
            redeemer.attach(refusals.clone());

            // ask_remote fails with PairingConnectionFailed and does not mutate stored status/state.
            let ask_err = redeemer
                .ask_remote(
                    "workstation",
                    Request::get("/v1/sessions")
                        .body(Full::<Bytes>::default())
                        .unwrap(),
                    None,
                    1024,
                )
                .await
                .err()
                .expect("bad ways cannot answer ask_remote");
            assert_eq!(
                ask_err.code,
                SessionErrorCode::PairingConnectionFailed,
                "{label}: must never report PairingAuthenticationFailed"
            );
            assert_eq!(refusals.0.load(Ordering::SeqCst), 0, "{label}");
            let after_ask = redeemer.stored_remote("workstation").ok().unwrap();
            assert_eq!(after_ask.remote.status, RemoteStatus::Available, "{label}");
            assert_eq!(
                after_ask.remote.grant(),
                Some(saved_grant.clone()),
                "{label}"
            );
            assert_eq!(after_ask.remote.identity, saved_identity, "{label}");
            assert_eq!(after_ask.remote.icon.as_deref(), Some("desktop"), "{label}");
            assert_eq!(after_ask.remote.ways, bad_ways, "{label}");

            // probe_remote reports Unavailable (never Revoked) and preserves pairing, grants, and saved state.
            let health = redeemer
                .probe_remote("workstation")
                .await
                .unwrap_or_else(|failure| panic!("{label}: {}", failure.message));
            assert_eq!(
                health.status,
                RemoteStatus::Unavailable,
                "{label}: probe must report Unavailable, never Revoked"
            );
            assert_eq!(refusals.0.load(Ordering::SeqCst), 0, "{label}");
            let after_probe = redeemer.stored_remote("workstation").ok().unwrap();
            assert_eq!(
                after_probe.remote.status,
                RemoteStatus::Unavailable,
                "{label}"
            );
            assert_eq!(
                after_probe.remote.grant(),
                Some(saved_grant.clone()),
                "{label}: grants must be preserved"
            );
            assert_eq!(
                after_probe.remote.identity, saved_identity,
                "{label}: saved identity details must be preserved"
            );
            assert_eq!(
                after_probe.remote.icon.as_deref(),
                Some("desktop"),
                "{label}: icon must be preserved"
            );
            assert_eq!(
                after_probe.remote.ways, bad_ways,
                "{label}: ways must be preserved"
            );
            redeemer.shutdown().await;
        }
    }

    /// Concurrent `probe_ways` hitting a wrong-pin way on the same `Redeemer`
    /// client does not interfere with concurrent `probe_remote` / `ask_remote`
    /// calls against a valid way.
    #[tokio::test]
    async fn shared_diagnostic_timeout_keeps_fast_answer_and_history() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let fast = answering_at(&serving, |_| async {
            http::Response::builder()
                .status(StatusCode::OK)
                .header(
                    PAIRING_PROTOCOL_HEADER,
                    PairingProtocol::CURRENT.header_value(),
                )
                .body(Full::new(Bytes::from(
                    serde_json::json!({"protocol_version":PairingProtocol::CURRENT.version})
                        .to_string(),
                )))
                .unwrap()
        })
        .await;
        let slow = answering_at(&serving, |_| {
            std::future::pending::<http::Response<Full<Bytes>>>()
        })
        .await;
        let owner = holding_with_ways(
            redeemer(&data),
            &serving,
            vec![slow, fast],
            PeerGrant::new(PeerCapability::ALL, crate::protocol::PostureCeiling::Ask),
        );
        let answer = owner
            .check_with_deadline("workstation", std::time::Duration::from_millis(500))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(answer.status, RemoteStatus::Available);
        let snapshot = owner.connectivity_snapshot("workstation");
        assert!(snapshot.last_check_age_ms.is_some());
        assert_eq!(
            snapshot.way_checks,
            [
                shaman_protocol::WayCheck::NoAnswer,
                shaman_protocol::WayCheck::Answered
            ]
        );
        assert!(
            snapshot.history.iter().any(
                |e| e.transition == shaman_protocol::ConnectivityTransitionKind::CheckCompleted
            )
        );
    }

    #[tokio::test]
    async fn shared_diagnostic_does_not_follow_a_reused_name() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let grant = PeerGrant::new(PeerCapability::ALL, crate::protocol::PostureCeiling::Ask);
        let slow = answering_at(&serving, |_| {
            std::future::pending::<http::Response<Full<Bytes>>>()
        })
        .await;
        let owner = holding_with_ways(redeemer(&data), &serving, vec![slow], grant.clone());
        let mut pending = Box::pin(owner.check_connectivity("workstation"));
        assert!(futures_util::poll!(&mut pending).is_pending());
        assert_eq!(
            owner
                .forget_every_remote()
                .unwrap_or_else(|e| panic!("{}", e.message)),
            1
        );
        assert!(owner.checks.lock().unwrap().is_empty());
        let replacement =
            holding_with_ways(owner.clone(), &IdentityMaterial::fresh(), vec![], grant);
        assert!(pending.await.is_err());
        let snapshot = replacement.connectivity_snapshot("workstation");
        assert!(snapshot.history.is_empty());
        assert!(snapshot.last_check_age_ms.is_none());
    }

    /// Installing a connection records it with the Remotes' records held. A
    /// change waiting to be written to them keeps out whoever reads them next,
    /// so recording it must not.
    #[tokio::test]
    async fn a_connection_is_recorded_while_a_change_to_the_records_waits_on_its_install() {
        let data = tempfile::tempdir().unwrap();
        let owner = holding(
            redeemer(&data),
            &IdentityMaterial::fresh(),
            Way::Direct("192.168.1.20:7791".parse().unwrap()),
        );
        let stored = owner.stored_remote("workstation").ok().unwrap();
        let client = owner.pairing_client(&stored).await.ok().unwrap();
        let observer = client.connectivity_observer.clone().expect("an observer");
        let fence = owner.promotion_fence(&stored);

        let (installed, heard) = std::sync::mpsc::channel();
        let installing = owner.clone();
        std::thread::spawn(move || {
            let promoted = installing.promote_if_fenced(fence, &client, None, None, |_| {
                let remotes = Arc::clone(&installing.remotes);
                std::thread::spawn(move || drop(remotes.write()));
                // Held here to be read, they can't be read again once the change waits.
                while installing.remotes.try_read().is_ok() {
                    std::thread::yield_now();
                }
                observer(shaman_protocol::ConnectivityHistoryEvent::outgoing(
                    shaman_protocol::ConnectivityTransitionKind::Connected,
                ));
            });
            let _ = installed.send(promoted.is_some());
        });
        let promoted = heard
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the install ends");
        assert!(promoted);
        let recorded = |name: &str| owner.connectivity_snapshot(name).history.len();
        assert_eq!(recorded("workstation"), 1);
    }

    #[tokio::test]
    async fn a_connection_is_recorded_under_the_name_its_remote_goes_by_now() {
        let data = tempfile::tempdir().unwrap();
        let owner = holding(
            redeemer(&data),
            &IdentityMaterial::fresh(),
            Way::Direct("192.168.1.20:7791".parse().unwrap()),
        );
        let stored = owner.stored_remote("workstation").ok().unwrap();
        let client = owner.pairing_client(&stored).await.ok().unwrap();
        let observer = client.connectivity_observer.clone().expect("an observer");
        let connects = || {
            observer(shaman_protocol::ConnectivityHistoryEvent::outgoing(
                shaman_protocol::ConnectivityTransitionKind::Connected,
            ));
        };
        let recorded = |name: &str| {
            owner
                .connectivity_history
                .lock()
                .unwrap()
                .entries_for_remote(name, owner.history_now_ms())
                .len()
        };

        owner
            .change_remotes(|remotes| {
                remotes[0].remote.name = "desk".to_owned();
                Ok(())
            })
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        connects();
        assert_eq!((recorded("workstation"), recorded("desk")), (0, 1));

        owner
            .change_remotes(|remotes| {
                remotes.clear();
                Ok(())
            })
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        connects();
        assert_eq!(recorded("desk"), 1, "nothing is recorded of one forgotten");
    }

    #[tokio::test]
    async fn a_check_whose_network_changes_under_it_is_made_again() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let calls = Arc::new(AtomicU64::new(0));
        let count = calls.clone();
        // It says nothing to the first asked of it, and answers from then on.
        let way = answering_at(&serving, move |_| {
            let first = count.fetch_add(1, Ordering::Relaxed) == 0;
            async move {
                if first {
                    std::future::pending::<()>().await;
                }
                http::Response::builder()
                    .status(StatusCode::OK)
                    .header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    )
                    .body(Full::new(Bytes::from(
                        serde_json::json!({"protocol_version":PairingProtocol::CURRENT.version})
                            .to_string(),
                    )))
                    .unwrap()
            }
        })
        .await;
        let owner = holding_with_ways(
            redeemer(&data),
            &serving,
            vec![way],
            PeerGrant::new(PeerCapability::ALL, crate::protocol::PostureCeiling::Ask),
        );
        let change = async {
            while calls.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            owner.note_network_change();
        };
        let (answer, ()) = tokio::join!(owner.check_connectivity("workstation"), change);
        assert_eq!(
            answer.unwrap_or_else(|e| panic!("{}", e.message)).status,
            RemoteStatus::Available
        );
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn shared_diagnostic_survives_close_and_expires_on_network_change() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let calls = Arc::new(AtomicU64::new(0));
        let count = calls.clone();
        let way = answering_at(&serving, move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            async {
                http::Response::builder()
                    .status(StatusCode::OK)
                    .header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    )
                    .body(Full::new(Bytes::from(
                        serde_json::json!({"protocol_version":PairingProtocol::CURRENT.version})
                            .to_string(),
                    )))
                    .unwrap()
            }
        })
        .await;
        let owner = holding_with_ways(
            redeemer(&data),
            &serving,
            vec![way],
            PeerGrant::new(PeerCapability::ALL, crate::protocol::PostureCeiling::Ask),
        );
        assert!(
            owner
                .connectivity_snapshot("workstation")
                .last_check_age_ms
                .is_none()
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        {
            let mut first = Box::pin(owner.check_connectivity("workstation"));
            assert!(futures_util::poll!(&mut first).is_pending());
        }
        let (a, b) = tokio::join!(
            owner.check_connectivity("workstation"),
            owner.check_connectivity("workstation")
        );
        for answer in [a, b] {
            assert_eq!(
                answer.unwrap_or_else(|e| panic!("{}", e.message)).status,
                RemoteStatus::Available
            );
        }
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            owner.connectivity_snapshot("workstation").way_checks,
            vec![shaman_protocol::WayCheck::Answered]
        );
        assert!(
            owner
                .connectivity_snapshot("workstation")
                .last_check_age_ms
                .is_some()
        );
        owner.note_network_change();
        assert!(
            owner
                .connectivity_snapshot("workstation")
                .last_check_age_ms
                .is_none()
        );
    }

    #[tokio::test]
    async fn concurrent_probe_ways_hitting_wrong_pin_does_not_poison_unrelated_calls() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let impostor = IdentityMaterial::fresh();
        let wrong_way = answering_at(&impostor, |_| async {
            http::Response::builder()
                .status(StatusCode::OK)
                .body(Full::new(Bytes::from_static(b"{}")))
                .unwrap()
        })
        .await;
        let valid_way = answering_at(&serving, |request| async move {
            let answer = http::Response::builder().status(StatusCode::OK).header(
                PAIRING_PROTOCOL_HEADER,
                PairingProtocol::CURRENT.header_value(),
            );
            if request.uri().path() == "/health" {
                let body = serde_json::json!({
                    "protocol_version": PairingProtocol::CURRENT.version,
                });
                return answer
                    .body(Full::new(Bytes::from(body.to_string())))
                    .unwrap();
            }
            if request.uri().path() == PAIRING_UPDATES_PATH {
                return answer
                    .body(Full::new(Bytes::from_static(
                        b"{\"direct\":{\"state\":\"open_unavailable\",\"hostnames\":null},\"relays\":[]}\n",
                    )))
                    .unwrap();
            }
            answer.body(Full::new(Bytes::from_static(b"ok"))).unwrap()
        })
        .await;

        let redeemer = holding_with_ways(
            redeemer(&data),
            &serving,
            vec![wrong_way.clone(), valid_way.clone()],
            PeerGrant::new(PeerCapability::ALL, crate::protocol::PostureCeiling::Ask),
        );
        let refusals = Arc::new(Refusals::default());
        redeemer.attach(refusals.clone());

        let (ways_res, probe_res, ask_res) = tokio::join!(
            redeemer.probe_ways("workstation"),
            redeemer.probe_remote("workstation"),
            redeemer.ask_remote(
                "workstation",
                Request::get("/v1/sessions")
                    .body(Full::<Bytes>::default())
                    .unwrap(),
                None,
                1024,
            ),
        );
        let standings = ways_res.unwrap_or_else(|failure| panic!("{}", failure.message));
        assert_eq!(
            standings,
            vec![
                (wrong_way, WayStanding::WrongPin),
                (valid_way, WayStanding::Answering),
            ]
        );
        assert_eq!(
            probe_res
                .unwrap_or_else(|failure| panic!("{}", failure.message))
                .status,
            RemoteStatus::Available
        );
        assert!(matches!(ask_res, Ok(Carried::Answered(_))));
        assert_eq!(refusals.0.load(Ordering::SeqCst), 0);
        assert_eq!(
            redeemer
                .stored_remote("workstation")
                .ok()
                .unwrap()
                .remote
                .status,
            RemoteStatus::Available
        );
        redeemer.shutdown().await;
    }

    /// Obsolete responses — a delayed `200 OK` arriving after a newer
    /// authenticated `401`, a delayed `401` arriving after a newer `200 OK`,
    /// or an older failed probe finishing after a newer success — cannot write
    /// stale status or fire stale revocation hooks.
    #[tokio::test]
    async fn obsolete_responses_never_overwrite_newer_status_or_fire_revocation() {
        // 1. Stale `200 OK` arriving after a newer authenticated `401` (tombstone)
        //    must not overwrite `Revoked` back to `Available`.
        {
            let data = tempfile::tempdir().unwrap();
            let serving = IdentityMaterial::fresh();
            let first_reached = Arc::new(tokio::sync::Notify::new());
            let release_first = Arc::new(tokio::sync::Notify::new());
            let health_calls = Arc::new(AtomicUsize::new(0));
            let way = answering_at(&serving, {
                let first_reached = Arc::clone(&first_reached);
                let release_first = Arc::clone(&release_first);
                let health_calls = Arc::clone(&health_calls);
                move |request| {
                    let first_reached = Arc::clone(&first_reached);
                    let release_first = Arc::clone(&release_first);
                    let health_calls = Arc::clone(&health_calls);
                    async move {
                        let base = http::Response::builder().header(
                            PAIRING_PROTOCOL_HEADER,
                            PairingProtocol::CURRENT.header_value(),
                        );
                        if request.uri().path() != "/health" {
                            return base
                                .status(StatusCode::NOT_FOUND)
                                .body(Full::<Bytes>::default())
                                .unwrap();
                        }
                        let call = health_calls.fetch_add(1, Ordering::SeqCst) + 1;
                        if call == 1 {
                            first_reached.notify_one();
                            release_first.notified().await;
                            let body = serde_json::json!({
                                "protocol_version": PairingProtocol::CURRENT.version,
                            });
                            base.status(StatusCode::OK)
                                .body(Full::new(Bytes::from(body.to_string())))
                                .unwrap()
                        } else {
                            base.status(StatusCode::UNAUTHORIZED)
                                .body(Full::<Bytes>::default())
                                .unwrap()
                        }
                    }
                }
            })
            .await;

            let redeemer = holding(redeemer(&data), &serving, way);
            let refusals = Arc::new(Refusals::default());
            redeemer.attach(refusals.clone());

            let stale_probe = tokio::spawn({
                let redeemer = redeemer.clone();
                async move { redeemer.probe_remote("workstation").await }
            });
            first_reached.notified().await;

            let revoked = redeemer
                .probe_remote("workstation")
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert_eq!(revoked.status, RemoteStatus::Revoked);
            assert_eq!(
                redeemer
                    .stored_remote("workstation")
                    .ok()
                    .unwrap()
                    .remote
                    .status,
                RemoteStatus::Revoked
            );
            assert_eq!(refusals.0.load(Ordering::SeqCst), 1);

            release_first.notify_one();
            let _ = stale_probe.await.unwrap();
            assert_eq!(
                redeemer
                    .stored_remote("workstation")
                    .ok()
                    .unwrap()
                    .remote
                    .status,
                RemoteStatus::Revoked,
                "obsolete 200 OK must not overwrite newer authenticated Revoked status"
            );
            redeemer.shutdown().await;
        }

        // 2. Stale `401 Unauthorized` arriving after a newer `200 OK` must not
        //    overwrite `Available` with `Revoked` or fire `hooks.refused`.
        {
            let data = tempfile::tempdir().unwrap();
            let serving = IdentityMaterial::fresh();
            let first_reached = Arc::new(tokio::sync::Notify::new());
            let release_first = Arc::new(tokio::sync::Notify::new());
            let health_calls = Arc::new(AtomicUsize::new(0));
            let way = answering_at(&serving, {
                let first_reached = Arc::clone(&first_reached);
                let release_first = Arc::clone(&release_first);
                let health_calls = Arc::clone(&health_calls);
                move |request| {
                    let first_reached = Arc::clone(&first_reached);
                    let release_first = Arc::clone(&release_first);
                    let health_calls = Arc::clone(&health_calls);
                    async move {
                        let base = http::Response::builder().header(
                            PAIRING_PROTOCOL_HEADER,
                            PairingProtocol::CURRENT.header_value(),
                        );
                        if request.uri().path() != "/health" {
                            return base
                                .status(StatusCode::NOT_FOUND)
                                .body(Full::<Bytes>::default())
                                .unwrap();
                        }
                        let call = health_calls.fetch_add(1, Ordering::SeqCst) + 1;
                        if call == 1 {
                            first_reached.notify_one();
                            release_first.notified().await;
                            base.status(StatusCode::UNAUTHORIZED)
                                .body(Full::<Bytes>::default())
                                .unwrap()
                        } else {
                            let body = serde_json::json!({
                                "protocol_version": PairingProtocol::CURRENT.version,
                            });
                            base.status(StatusCode::OK)
                                .body(Full::new(Bytes::from(body.to_string())))
                                .unwrap()
                        }
                    }
                }
            })
            .await;

            let redeemer = holding(redeemer(&data), &serving, way);
            let refusals = Arc::new(Refusals::default());
            redeemer.attach(refusals.clone());

            let stale_revocation = tokio::spawn({
                let redeemer = redeemer.clone();
                async move { redeemer.probe_remote("workstation").await }
            });
            first_reached.notified().await;

            let healthy = redeemer
                .probe_remote("workstation")
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert_eq!(healthy.status, RemoteStatus::Available);

            release_first.notify_one();
            let stale_health = stale_revocation
                .await
                .unwrap()
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert_eq!(
                stale_health.status,
                RemoteStatus::Available,
                "obsolete 401 probe must not return RemoteStatus::Revoked to caller"
            );
            assert_eq!(
                redeemer
                    .stored_remote("workstation")
                    .ok()
                    .unwrap()
                    .remote
                    .status,
                RemoteStatus::Available,
                "obsolete 401 must not overwrite newer Available status"
            );
            assert_eq!(
                refusals.0.load(Ordering::SeqCst),
                0,
                "obsolete 401 must not fire revocation hooks"
            );
            redeemer.shutdown().await;
        }

        // 2b. Stale `401 Unauthorized` on `ask_remote` (`classify_remote_response`)
        //     arriving after a newer `200 OK` must not return
        //     `PairingAuthenticationFailed`, overwrite `Available`, or fire hooks.
        {
            let data = tempfile::tempdir().unwrap();
            let serving = IdentityMaterial::fresh();
            let first_reached = Arc::new(tokio::sync::Notify::new());
            let release_first = Arc::new(tokio::sync::Notify::new());
            let api_calls = Arc::new(AtomicUsize::new(0));
            let way = answering_at(&serving, {
                let first_reached = Arc::clone(&first_reached);
                let release_first = Arc::clone(&release_first);
                let api_calls = Arc::clone(&api_calls);
                move |request| {
                    let first_reached = Arc::clone(&first_reached);
                    let release_first = Arc::clone(&release_first);
                    let api_calls = Arc::clone(&api_calls);
                    async move {
                        let base = http::Response::builder().header(
                            PAIRING_PROTOCOL_HEADER,
                            PairingProtocol::CURRENT.header_value(),
                        );
                        if request.uri().path() == "/health" {
                            let body = serde_json::json!({
                                "protocol_version": PairingProtocol::CURRENT.version,
                            });
                            return base
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::from(body.to_string())))
                                .unwrap();
                        }
                        if !request.uri().path().starts_with(PEER_API_PREFIX) {
                            return base
                                .status(StatusCode::NOT_FOUND)
                                .body(Full::<Bytes>::default())
                                .unwrap();
                        }
                        let call = api_calls.fetch_add(1, Ordering::SeqCst) + 1;
                        if call == 1 {
                            first_reached.notify_one();
                            release_first.notified().await;
                            base.status(StatusCode::UNAUTHORIZED)
                                .body(Full::<Bytes>::default())
                                .unwrap()
                        } else {
                            base.status(StatusCode::OK)
                                .body(Full::new(Bytes::from_static(b"ok")))
                                .unwrap()
                        }
                    }
                }
            })
            .await;

            let redeemer = holding(redeemer(&data), &serving, way);
            let refusals = Arc::new(Refusals::default());
            redeemer.attach(refusals.clone());

            let stale_ask = tokio::spawn({
                let redeemer = redeemer.clone();
                async move {
                    redeemer
                        .ask_remote(
                            "workstation",
                            Request::get("/v1/sessions")
                                .body(Full::<Bytes>::default())
                                .unwrap(),
                            None,
                            1024,
                        )
                        .await
                }
            });
            first_reached.notified().await;

            let newer_ask = redeemer
                .ask_remote(
                    "workstation",
                    Request::get("/v1/sessions")
                        .body(Full::<Bytes>::default())
                        .unwrap(),
                    None,
                    1024,
                )
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert!(matches!(newer_ask, Carried::Answered(_)));

            release_first.notify_one();
            let stale_err = stale_ask
                .await
                .unwrap()
                .err()
                .expect("superseded 401 returns a non-revocation failure");
            assert_eq!(
                stale_err.code,
                SessionErrorCode::PairingConnectionFailed,
                "obsolete 401 on ask_remote must not return PairingAuthenticationFailed"
            );
            assert_eq!(
                redeemer
                    .stored_remote("workstation")
                    .ok()
                    .unwrap()
                    .remote
                    .status,
                RemoteStatus::Available
            );
            assert_eq!(refusals.0.load(Ordering::SeqCst), 0);
            redeemer.shutdown().await;
        }

        // 3. Stale failed probe (`Unavailable`) started before a newer `Available`
        //    observation must not overwrite `Available` with `Unavailable`.
        {
            let data = tempfile::tempdir().unwrap();
            let serving = IdentityMaterial::fresh();
            let silent = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            let silent_way = Way::Direct(silent.local_addr().unwrap());
            let silent_accepted = Arc::new(tokio::sync::Notify::new());
            let accepted_notify = Arc::clone(&silent_accepted);
            let silent_task = tokio::spawn(async move {
                let mut held = Vec::new();
                while let Ok((socket, _)) = silent.accept().await {
                    accepted_notify.notify_one();
                    held.push(socket);
                }
            });

            let redeemer = Redeemer::new(
                data.path(),
                PairingProtocol::CURRENT,
                Arc::new(GivenIdentity(IdentityMaterial::fresh())),
                RedeemerTimings {
                    handshake_timeout: Duration::from_millis(120),
                    direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
                    ..RedeemerTimings::default()
                },
            )
            .unwrap();
            let redeemer = holding(redeemer, &serving, silent_way);
            let remote = redeemer.stored_remote("workstation").ok().unwrap();

            let stale_probe = tokio::spawn({
                let redeemer = redeemer.clone();
                async move { redeemer.probe_remote("workstation").await }
            });
            silent_accepted.notified().await;

            // A newer observation succeeds while the stale probe is still timing out.
            let newer_obs = redeemer.next_observation();
            assert!(redeemer.record_remote_status(&remote, RemoteStatus::Available, newer_obs));

            let stale_health = stale_probe
                .await
                .unwrap()
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert_eq!(stale_health.status, RemoteStatus::Unavailable);
            assert_eq!(
                redeemer
                    .stored_remote("workstation")
                    .ok()
                    .unwrap()
                    .remote
                    .status,
                RemoteStatus::Available,
                "stale Unavailable probe must not overwrite newer Available status"
            );
            silent_task.abort();
            redeemer.shutdown().await;
        }
    }

    /// Paused peers stay `Available` on `/health` (recording their empty grant)
    /// and on `403 Forbidden` proxied calls; only a real authenticated `401`
    /// tombstone from the pinned server marks the remote `Revoked`.
    #[tokio::test]
    async fn paused_health_stays_available_and_only_authenticated_tombstone_marks_revoked() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let revoked = Arc::new(AtomicBool::new(false));
        let way = answering_at(&serving, {
            let revoked = Arc::clone(&revoked);
            move |request| {
                let revoked = Arc::clone(&revoked);
                async move {
                    let base = http::Response::builder().header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    );
                    if revoked.load(Ordering::Acquire) {
                        return base
                            .status(StatusCode::UNAUTHORIZED)
                            .body(Full::<Bytes>::default())
                            .unwrap();
                    }
                    if request.uri().path() == "/health" {
                        let body = serde_json::json!({
                            "protocol_version": PairingProtocol::CURRENT.version,
                            "capabilities": [],
                            "posture_ceiling": "ask",
                        });
                        return base
                            .status(StatusCode::OK)
                            .body(Full::new(Bytes::from(body.to_string())))
                            .unwrap();
                    }
                    if request.uri().path() == PAIRING_UPDATES_PATH {
                        return base
                            .status(StatusCode::OK)
                            .body(Full::new(Bytes::from_static(
                                b"{\"direct\":{\"state\":\"open_unavailable\",\"hostnames\":null},\"relays\":[],\"capabilities\":[],\"posture_ceiling\":\"ask\"}\n",
                            )))
                            .unwrap();
                    }
                    // Proxied API request while paused returns 403 Forbidden.
                    let err = SessionError::capability_required(PeerCapability::SessionsRead);
                    base.status(StatusCode::FORBIDDEN)
                        .body(Full::new(Bytes::from(serde_json::to_vec(&err).unwrap())))
                        .unwrap()
                }
            }
        })
        .await;

        let redeemer = holding(redeemer(&data), &serving, way);
        let refusals = Arc::new(Refusals::default());
        redeemer.attach(refusals.clone());

        // 1. Paused peer: /health is Available with empty grant, never Revoked.
        let health = redeemer
            .probe_remote("workstation")
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert_eq!(health.status, RemoteStatus::Available);
        let stored = redeemer.stored_remote("workstation").ok().unwrap();
        assert_eq!(stored.remote.status, RemoteStatus::Available);
        assert_eq!(
            stored.remote.grant(),
            Some(PeerGrant::new([], crate::protocol::PostureCeiling::Ask))
        );
        assert_eq!(refusals.0.load(Ordering::SeqCst), 0);

        // 2. Paused peer: proxied 403 Forbidden keeps status Available, never Revoked.
        let Ok(Carried::Answered(forbidden)) = redeemer
            .ask_remote(
                "workstation",
                Request::get("/v1/sessions")
                    .body(Full::<Bytes>::default())
                    .unwrap(),
                None,
                1024,
            )
            .await
        else {
            panic!("paused peer answers 403 Forbidden");
        };
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            redeemer
                .stored_remote("workstation")
                .ok()
                .unwrap()
                .remote
                .status,
            RemoteStatus::Available
        );
        assert_eq!(refusals.0.load(Ordering::SeqCst), 0);

        // 3. Real authenticated tombstone 401 from the pinned server marks Revoked.
        revoked.store(true, Ordering::Release);
        let probe_revoked = redeemer
            .probe_remote("workstation")
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert_eq!(probe_revoked.status, RemoteStatus::Revoked);
        assert_eq!(
            redeemer
                .stored_remote("workstation")
                .ok()
                .unwrap()
                .remote
                .status,
            RemoteStatus::Revoked
        );
        assert_eq!(refusals.0.load(Ordering::SeqCst), 1);

        let ask_revoked = redeemer
            .ask_remote(
                "workstation",
                Request::get("/v1/sessions")
                    .body(Full::<Bytes>::default())
                    .unwrap(),
                None,
                1024,
            )
            .await
            .err()
            .expect("revoked server refuses ask_remote");
        assert_eq!(
            ask_revoked.code,
            SessionErrorCode::PairingAuthenticationFailed
        );
        assert_eq!(
            redeemer
                .stored_remote("workstation")
                .ok()
                .unwrap()
                .remote
                .status,
            RemoteStatus::Revoked
        );
        redeemer.shutdown().await;
    }

    /// Withdrawal (`remove_remote`) and removal + re-pair under the same name
    /// suppress stale `401` and status writes from earlier in-flight requests
    /// on the previous pairing generation.
    #[tokio::test]
    async fn withdrawal_removal_and_re_pair_suppress_stale_revocations_and_status_writes() {
        // 1. Concurrent withdrawal: an in-flight probe seeing 401 while
        //    `remove_remote` is withdrawing must return `RemoteNotFound` and
        //    never fire `hooks.refused`.
        {
            let data = tempfile::tempdir().unwrap();
            let serving = IdentityMaterial::fresh();
            let withdraw_reached = Arc::new(tokio::sync::Notify::new());
            let release_withdraw = Arc::new(tokio::sync::Notify::new());
            let way = answering_at(&serving, {
                let withdraw_reached = Arc::clone(&withdraw_reached);
                let release_withdraw = Arc::clone(&release_withdraw);
                move |request| {
                    let withdraw_reached = Arc::clone(&withdraw_reached);
                    let release_withdraw = Arc::clone(&release_withdraw);
                    async move {
                        let base = http::Response::builder().header(
                            PAIRING_PROTOCOL_HEADER,
                            PairingProtocol::CURRENT.header_value(),
                        );
                        if request.uri().path() == PAIRING_WITHDRAWAL_PATH {
                            withdraw_reached.notify_one();
                            release_withdraw.notified().await;
                            return base
                                .status(StatusCode::NO_CONTENT)
                                .body(Full::<Bytes>::default())
                                .unwrap();
                        }
                        base.status(StatusCode::UNAUTHORIZED)
                            .body(Full::<Bytes>::default())
                            .unwrap()
                    }
                }
            })
            .await;

            let redeemer = holding(redeemer(&data), &serving, way);
            let refusals = Arc::new(Refusals::default());
            redeemer.attach(refusals.clone());

            assert!(
                redeemer
                    .remove_reviewed_remote("workstation", Some("different"))
                    .await
                    .is_err()
            );
            assert_eq!(redeemer.list_remotes().len(), 1);
            let removing = tokio::spawn({
                let redeemer = redeemer.clone();
                async move { redeemer.remove_remote("workstation").await }
            });
            withdraw_reached.notified().await;

            let err = redeemer
                .probe_remote("workstation")
                .await
                .expect_err("probe during active withdrawal returns RemoteNotFound");
            assert_eq!(err.code, SessionErrorCode::RemoteNotFound);
            assert_eq!(refusals.0.load(Ordering::SeqCst), 0);

            release_withdraw.notify_one();
            let removed = removing
                .await
                .unwrap()
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert!(removed.acknowledged);
            assert!(redeemer.list_remotes().is_empty());
            assert_eq!(refusals.0.load(Ordering::SeqCst), 0);
            redeemer.shutdown().await;
        }

        // 2. Removal + re-pair under the same name and same server pin:
        //    in-flight `401` and `200` from generation 1 must never overwrite
        //    generation 2's status or fire `hooks.refused`.
        {
            let data = tempfile::tempdir().unwrap();
            let serving = IdentityMaterial::fresh();
            let old_probe_reached = Arc::new(tokio::sync::Notify::new());
            let release_old_probe = Arc::new(tokio::sync::Notify::new());
            let health_calls = Arc::new(AtomicUsize::new(0));
            let way = answering_at(&serving, {
                let old_probe_reached = Arc::clone(&old_probe_reached);
                let release_old_probe = Arc::clone(&release_old_probe);
                let health_calls = Arc::clone(&health_calls);
                move |request| {
                    let old_probe_reached = Arc::clone(&old_probe_reached);
                    let release_old_probe = Arc::clone(&release_old_probe);
                    let health_calls = Arc::clone(&health_calls);
                    async move {
                        let base = http::Response::builder().header(
                            PAIRING_PROTOCOL_HEADER,
                            PairingProtocol::CURRENT.header_value(),
                        );
                        if request.uri().path() == "/v1/pairing/enroll" {
                            let body = serde_json::json!({
                                "hostname": "workstation",
                                "protocol_version": PairingProtocol::CURRENT.version,
                                "capabilities": ["sessions:read"],
                                "posture_ceiling": "ask",
                            });
                            return base
                                .status(StatusCode::OK)
                                .header(http::header::CONTENT_TYPE, "application/json")
                                .body(Full::new(Bytes::from(body.to_string())))
                                .unwrap();
                        }
                        if request.uri().path() == "/health" {
                            let call = health_calls.fetch_add(1, Ordering::SeqCst) + 1;
                            if call == 1 {
                                old_probe_reached.notify_one();
                                release_old_probe.notified().await;
                                return base
                                    .status(StatusCode::UNAUTHORIZED)
                                    .body(Full::<Bytes>::default())
                                    .unwrap();
                            }
                            let body = serde_json::json!({
                                "protocol_version": PairingProtocol::CURRENT.version,
                                "capabilities": ["sessions:read"],
                                "posture_ceiling": "ask",
                            });
                            return base
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::from(body.to_string())))
                                .unwrap();
                        }
                        base.status(StatusCode::NOT_FOUND)
                            .body(Full::<Bytes>::default())
                            .unwrap()
                    }
                }
            })
            .await;

            let redeemer = holding(redeemer(&data), &serving, way.clone());
            let refusals = Arc::new(Refusals::default());
            redeemer.attach(refusals.clone());
            let old_gen = redeemer
                .stored_remote("workstation")
                .ok()
                .unwrap()
                .generation;

            let old_probe = tokio::spawn({
                let redeemer = redeemer.clone();
                async move { redeemer.probe_remote("workstation").await }
            });
            old_probe_reached.notified().await;

            // Remove old pairing and re-pair under the same name & pin (new generation).
            redeemer
                .delete_remote("workstation")
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            let repaired = redeemer
                .redeem_as(
                    invited(&serving, way),
                    RedeemInviteRequest {
                        invite: String::new().into(),
                        name: Some("workstation".to_owned()),
                        ways: Vec::new(),
                        pair_back: false,
                        network_sharing: None,
                        network_sharing_reviewed: false,
                        acked_serving_share: None,
                        pair_back_grant: None,
                        pair_back_network_sharing: None,
                        pair_back_reviewed: false,
                    },
                    Redemption::default(),
                )
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert_eq!(repaired.status, RemoteStatus::Available);
            let new_stored = redeemer.stored_remote("workstation").ok().unwrap();
            assert_ne!(new_stored.generation, old_gen);

            // Release the old generation's held 401 response: it must be
            // treated as removed-here and leave the new pairing untouched.
            release_old_probe.notify_one();
            let old_err = old_probe
                .await
                .unwrap()
                .expect_err("old generation probe sees RemoteNotFound after removal + re-pair");
            assert_eq!(old_err.code, SessionErrorCode::RemoteNotFound);
            assert_eq!(refusals.0.load(Ordering::SeqCst), 0);
            let final_stored = redeemer.stored_remote("workstation").ok().unwrap();
            assert_eq!(final_stored.generation, new_stored.generation);
            assert_eq!(final_stored.remote.status, RemoteStatus::Available);
            assert_eq!(
                final_stored.remote.grant(),
                Some(PeerGrant::new(
                    [PeerCapability::SessionsRead],
                    crate::protocol::PostureCeiling::Ask,
                ))
            );
            redeemer.shutdown().await;
        }
    }

    /// When a stale direct address presents a wrong pin while the paired Relay
    /// way returns an actionable refusal (login needed or account cap reached),
    /// the probe prefers the Relay's actionable `UnreachableReason`, keeps
    /// `wrong_pin_on_wsl: false` for the non-WSL direct address, and never
    /// marks the remote `Revoked`.
    #[tokio::test]
    async fn mixed_wrong_pin_and_relay_refusal_prefers_actionable_relay_remedy() {
        struct RefusingRelays {
            refusal: crate::RelayRefusal,
        }

        impl RelayWays for RefusingRelays {
            fn served_through(&self, _relay: &str) -> Option<String> {
                None
            }

            fn chosen(&self, _relay: &str) -> bool {
                true
            }

            fn join(
                &self,
                _relay: String,
                _server: Fingerprint,
                _wanted: crate::Wanted,
            ) -> crate::RelayJoin {
                let refusal = self.refusal.clone();
                Box::pin(async move { Err(std::io::Error::other(refusal)) })
            }
        }

        let serving = IdentityMaterial::fresh();
        let impostor = IdentityMaterial::fresh();
        let wrong_way = answering_at(&impostor, |_| async {
            http::Response::builder()
                .status(StatusCode::OK)
                .body(Full::new(Bytes::from_static(b"{}")))
                .unwrap()
        })
        .await;
        let relay_url = "https://relay.example.com".to_owned();
        let relay_way = Way::Relay(relay_url.clone());

        for (code, unreachable) in [
            (
                SessionErrorCode::RelayLoginNeeded,
                crate::protocol::UnreachableReason::RelayLoginNeeded {
                    relay: relay_url.clone(),
                },
            ),
            (
                SessionErrorCode::RelayCapReached,
                crate::protocol::UnreachableReason::RelayCapReached {
                    relay: relay_url.clone(),
                    limit: 4,
                },
            ),
        ] {
            let data = tempfile::tempdir().unwrap();
            let redeemer = holding_with_ways(
                redeemer(&data),
                &serving,
                vec![wrong_way.clone(), relay_way.clone()],
                PeerGrant::new(
                    [PeerCapability::SessionsRead],
                    crate::protocol::PostureCeiling::Ask,
                ),
            );
            redeemer.reach_relays_through(Arc::new(RefusingRelays {
                refusal: crate::RelayRefusal {
                    code,
                    message: "relay refused join".to_owned(),
                    unreachable: Some(unreachable.clone()),
                },
            }));
            let refusals = Arc::new(Refusals::default());
            redeemer.attach(refusals.clone());

            let diagnostic = redeemer
                .check_connectivity("workstation")
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert_eq!(diagnostic.unreachable, Some(unreachable.clone()));
            assert!(diagnostic.wrong_pin);
            let probe = redeemer
                .probe_remote_with_facts("workstation")
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert_eq!(probe.health.status, RemoteStatus::Unavailable);
            assert_eq!(
                probe.health.unreachable,
                Some(unreachable.clone()),
                "actionable relay refusal must win over stale wrong-pin direct address"
            );
            assert!(
                !probe.wrong_pin_on_wsl,
                "non-WSL wrong pin must not trip wrong_pin_on_wsl"
            );
            assert_eq!(refusals.0.load(Ordering::SeqCst), 0);
            assert_eq!(
                redeemer
                    .stored_remote("workstation")
                    .ok()
                    .unwrap()
                    .remote
                    .status,
                RemoteStatus::Unavailable
            );

            let ask_err = redeemer
                .ask_remote(
                    "workstation",
                    Request::get("/v1/sessions")
                        .body(Full::<Bytes>::default())
                        .unwrap(),
                    None,
                    1024,
                )
                .await
                .err()
                .expect("mixed wrong pin + relay refusal cannot answer ask_remote");
            assert_eq!(ask_err.unreachable, Some(unreachable));
            assert_ne!(ask_err.code, SessionErrorCode::PairingAuthenticationFailed);
            redeemer.shutdown().await;
        }
    }

    /// Two concurrent genuine `401 Unauthorized` responses on the same Pairing
    /// where the higher observation sequence lands first must BOTH return
    /// `PairingAuthenticationFailed` (while firing `hooks.refused` once).
    #[tokio::test]
    async fn concurrent_genuine_401s_on_same_pairing_both_report_revocation() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let first_reached = Arc::new(tokio::sync::Notify::new());
        let release_first = Arc::new(tokio::sync::Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let way = answering_at(&serving, {
            let first_reached = Arc::clone(&first_reached);
            let release_first = Arc::clone(&release_first);
            let calls = Arc::clone(&calls);
            move |request| {
                let first_reached = Arc::clone(&first_reached);
                let release_first = Arc::clone(&release_first);
                let calls = Arc::clone(&calls);
                async move {
                    let base = http::Response::builder().header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    );
                    if request.uri().path() == "/health" {
                        let body = serde_json::json!({
                            "protocol_version": PairingProtocol::CURRENT.version,
                        });
                        return base
                            .status(StatusCode::OK)
                            .body(Full::new(Bytes::from(body.to_string())))
                            .unwrap();
                    }
                    if !request.uri().path().starts_with(PEER_API_PREFIX) {
                        return base
                            .status(StatusCode::NOT_FOUND)
                            .body(Full::<Bytes>::default())
                            .unwrap();
                    }
                    let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    if call == 1 {
                        first_reached.notify_one();
                        release_first.notified().await;
                    }
                    base.status(StatusCode::UNAUTHORIZED)
                        .body(Full::<Bytes>::default())
                        .unwrap()
                }
            }
        })
        .await;

        let redeemer = holding(redeemer(&data), &serving, way);
        let refusals = Arc::new(Refusals::default());
        redeemer.attach(refusals.clone());

        let earlier = tokio::spawn({
            let redeemer = redeemer.clone();
            async move {
                redeemer
                    .ask_remote(
                        "workstation",
                        Request::get("/v1/sessions")
                            .body(Full::<Bytes>::default())
                            .unwrap(),
                        None,
                        1024,
                    )
                    .await
            }
        });
        first_reached.notified().await;

        // Second request (higher observation sequence) completes its 401 first.
        let later_err = redeemer
            .ask_remote(
                "workstation",
                Request::get("/v1/sessions")
                    .body(Full::<Bytes>::default())
                    .unwrap(),
                None,
                1024,
            )
            .await
            .err()
            .expect("second 401 refuses ask_remote");
        assert_eq!(
            later_err.code,
            SessionErrorCode::PairingAuthenticationFailed
        );
        assert_eq!(refusals.0.load(Ordering::SeqCst), 1);

        // First request (lower observation sequence) finishes its 401 second:
        // because the current pairing IS genuinely Revoked, it must also return
        // PairingAuthenticationFailed (without double-firing hooks.refused).
        release_first.notify_one();
        let earlier_err = earlier
            .await
            .unwrap()
            .err()
            .expect("earlier concurrent 401 still reports revocation");
        assert_eq!(
            earlier_err.code,
            SessionErrorCode::PairingAuthenticationFailed
        );
        assert_eq!(
            redeemer
                .stored_remote("workstation")
                .ok()
                .unwrap()
                .remote
                .status,
            RemoteStatus::Revoked
        );
        assert_eq!(
            refusals.0.load(Ordering::SeqCst),
            1,
            "hooks.refused fires once for the revocation"
        );
        redeemer.shutdown().await;
    }

    /// Hooks offering a provisional pair-back offer during `redeem_as` tests.
    struct OfferingHooks;

    impl RedeemerHooks for OfferingHooks {
        fn offer(
            &self,
            _redeemer: &Redeemer,
            _server_pin: Fingerprint,
            _ways: &[Way],
        ) -> std::result::Result<StoredMadeOffer, PairingFailure> {
            Ok(StoredMadeOffer {
                id: Uuid::new_v4(),
                made_at: SessionTimestamp::now(),
                withdrawn: false,
                grant: None,
                network_sharing: None,
                reviewed: false,
            })
        }

        fn redeemed(&self, _redeemer: &Redeemer, _remote: &Remote) {}
        fn told(
            &self,
            _redeemer: &Redeemer,
            _remote: &StoredRemote,
            _client: &StrongClient,
            _offer: Option<ToldOffer>,
        ) {
        }
        fn refused(&self, _redeemer: &Redeemer, _pin: Fingerprint) {}
        fn withdrawn(&self, _redeemer: &Redeemer, _pin: Fingerprint) {}
        fn forgotten(&self, _redeemer: &Redeemer, _remote: &StoredRemote) {}
        fn changed(&self, _redeemer: &Redeemer) {}
    }

    /// `Redeemer::redeem_as` opens fresh independent Prepare and Commit
    /// connections, spends the token atomically only on Commit, never retries
    /// Commit across other ways when the reply is lost after spend, never
    /// probes `/health` to infer success, discards provisional remote and
    /// pair-back changes (even if rollback disk persistence fails), preserves
    /// a previous pairing on failed replacement, and requires a new invite.
    #[tokio::test]
    async fn redeem_as_lost_commit_reply_submits_once_preserves_previous_and_requires_new_invite() {
        let data = tempfile::tempdir().unwrap();
        let server = crate::EnrollmentStandIn::start("workstation").await;
        let redeemer = redeemer(&data);
        redeemer.attach(Arc::new(OfferingHooks));

        let ways = vec![
            Way::Direct(server.primary_addr()),
            Way::Direct(server.backup_addr()),
        ];

        // 1. New pairing with lost reply immediately after atomic spend:
        //    provisional remote AND provisional pair-back offer are discarded,
        //    exactly 1 Commit is submitted across both ways, 0 /health probes
        //    are sent, and retrying the spent invite fails with InviteSpent.
        server.set_drop_reply_after_spend(true);
        let (first_invite, _) = server.issue_invite(ways.clone());
        let first_err = redeemer
            .redeem_as(
                first_invite.clone(),
                RedeemInviteRequest {
                    invite: String::new().into(),
                    name: Some("desk".to_owned()),
                    ways: Vec::new(),
                    pair_back: true,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
                Redemption {
                    peer_name: Some("laptop".to_owned()),
                    replacing: false,
                    ..Default::default()
                },
            )
            .await
            .expect_err("lost Commit reply must surface explicit uncertainty");
        assert_eq!(first_err.code, SessionErrorCode::PairingOutcomeUnknown);
        assert_eq!(
            server.connections(),
            2,
            "fresh Prepare + fresh Commit connections"
        );
        assert_eq!(server.prepares(), 1);
        assert_eq!(server.commits(), 1, "exactly one Commit across all ways");
        assert_eq!(
            server.health_checks(),
            0,
            "no inference of success via /health"
        );
        assert!(server.is_token_spent(&first_invite.token));
        assert!(
            redeemer.list_remotes().is_empty(),
            "provisional remote discarded"
        );
        assert!(
            redeemer.offers_made_to(server.pin()).is_empty(),
            "provisional pair-back offer discarded"
        );
        assert!(!redeemer.holds_remote_of(server.pin()));

        // Reusing the same invite fails with InviteSpent (fresh invite required).
        server.set_drop_reply_after_spend(false);
        let reuse_err = redeemer
            .redeem_as(
                first_invite,
                RedeemInviteRequest {
                    invite: String::new().into(),
                    name: Some("desk".to_owned()),
                    ways: Vec::new(),
                    pair_back: false,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
                Redemption::default(),
            )
            .await
            .expect_err("spent invite cannot be reused");
        assert_eq!(reuse_err.code, SessionErrorCode::InviteSpent);

        // 2. Fresh invite succeeds for a new pairing over fresh Prepare + Commit connections.
        server.reset_counters();
        let (good_invite, _) = server.issue_invite(ways.clone());
        let paired = redeemer
            .redeem_as(
                good_invite.clone(),
                RedeemInviteRequest {
                    invite: String::new().into(),
                    name: Some("desk".to_owned()),
                    ways: Vec::new(),
                    pair_back: true,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
                Redemption {
                    peer_name: Some("laptop".to_owned()),
                    replacing: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap_or_else(|e| panic!("fresh invite pairs cleanly: {}", e.message));
        assert_eq!(paired.name, "desk");
        assert_eq!(
            server.connections(),
            2,
            "fresh Prepare + fresh Commit connections"
        );
        assert_eq!(server.prepares(), 1);
        assert_eq!(server.commits(), 1);
        assert_eq!(server.health_checks(), 0);
        let original_offer = redeemer.offers_made_to(server.pin());
        assert_eq!(original_offer.len(), 1);

        // 3. Replacement with lost reply after spend: submits Commit once across
        //    all ways, does NOT probe /health, discards provisional replacement
        //    and provisional offer, and preserves the existing `"desk"` pairing
        //    and its original offer intact.
        server.reset_counters();
        server.set_drop_reply_after_spend(true);
        let (replace_invite, _) = server.issue_invite(ways.clone());
        let replace_err = redeemer
            .redeem_as(
                replace_invite.clone(),
                RedeemInviteRequest {
                    invite: String::new().into(),
                    name: Some("studio".to_owned()),
                    ways: Vec::new(),
                    pair_back: true,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
                Redemption {
                    peer_name: Some("laptop".to_owned()),
                    replacing: true,
                    ..Default::default()
                },
            )
            .await
            .expect_err("lost replacement Commit reply must surface uncertainty");
        assert_eq!(replace_err.code, SessionErrorCode::PairingOutcomeUnknown);
        assert_eq!(
            server.connections(),
            2,
            "fresh Prepare + fresh Commit connections"
        );
        assert_eq!(server.prepares(), 1);
        assert_eq!(
            server.commits(),
            1,
            "exactly one replacement Commit across all ways"
        );
        assert_eq!(
            server.health_checks(),
            0,
            "no /health probe after lost Commit"
        );
        assert!(server.is_token_spent(&replace_invite.token));
        assert_eq!(
            redeemer
                .list_remotes()
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            ["desk"],
            "previous pairing preserved after failed replacement"
        );
        assert_eq!(
            redeemer.offers_made_to(server.pin()),
            original_offer,
            "previous pairing's offer preserved and provisional offer discarded"
        );

        // 4. Fresh invite replaces `"desk"` -> `"studio"` cleanly.
        server.reset_counters();
        server.set_drop_reply_after_spend(false);
        let (final_invite, _) = server.issue_invite(ways);
        let replaced = redeemer
            .redeem_as(
                final_invite,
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
                Redemption {
                    peer_name: Some("laptop".to_owned()),
                    replacing: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap_or_else(|e| panic!("fresh replacement invite succeeds: {}", e.message));
        assert_eq!(replaced.name, "studio");
        assert_eq!(
            redeemer
                .list_remotes()
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            ["studio"]
        );
        redeemer.shutdown().await;
    }

    /// Double redemption (sequential and concurrent) and stale tokens (expired,
    /// superseded) are rejected cleanly without corrupting an existing pairing.
    #[tokio::test]
    async fn redeem_as_rejects_double_redemption_and_stale_tokens() {
        let data_a = tempfile::tempdir().unwrap();
        let data_b = tempfile::tempdir().unwrap();
        let server = crate::EnrollmentStandIn::start("workstation").await;
        let redeemer_a = redeemer(&data_a);
        let redeemer_b = redeemer(&data_b);
        let ways = vec![Way::Direct(server.primary_addr())];

        // Superseded token is rejected.
        let (superseded_invite, _) = server.issue_invite(ways.clone());
        let (expired_invite, _) = server.issue_invite(ways.clone());
        let superseded_err = redeemer_a
            .redeem_as(
                superseded_invite,
                RedeemInviteRequest {
                    invite: String::new().into(),
                    name: Some("desk".to_owned()),
                    ways: Vec::new(),
                    pair_back: false,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
                Redemption::default(),
            )
            .await
            .expect_err("superseded invite must be rejected");
        assert_eq!(superseded_err.code, SessionErrorCode::InviteSuperseded);
        assert!(redeemer_a.list_remotes().is_empty());

        // Expired token is rejected.
        server.expire_token(&expired_invite.token);
        let expired_err = redeemer_a
            .redeem_as(
                expired_invite,
                RedeemInviteRequest {
                    invite: String::new().into(),
                    name: Some("desk".to_owned()),
                    ways: Vec::new(),
                    pair_back: false,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
                Redemption::default(),
            )
            .await
            .expect_err("expired invite must be rejected");
        assert_eq!(expired_err.code, SessionErrorCode::InviteExpired);
        assert!(redeemer_a.list_remotes().is_empty());

        // Concurrent double redemption of one live invite: exactly one wins,
        // the other fails with InviteSpent, and only one peer is enrolled.
        let (race_invite, _) = server.issue_invite(ways);
        let (res_a, res_b) = tokio::join!(
            redeemer_a.redeem_as(
                race_invite.clone(),
                RedeemInviteRequest {
                    invite: String::new().into(),
                    name: Some("desk".to_owned()),
                    ways: Vec::new(),
                    pair_back: false,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
                Redemption {
                    peer_name: Some("peer-a".to_owned()),
                    replacing: false,
                    ..Default::default()
                },
            ),
            redeemer_b.redeem_as(
                race_invite,
                RedeemInviteRequest {
                    invite: String::new().into(),
                    name: Some("desk".to_owned()),
                    ways: Vec::new(),
                    pair_back: false,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
                Redemption {
                    peer_name: Some("peer-b".to_owned()),
                    replacing: false,
                    ..Default::default()
                },
            ),
        );
        match (res_a, res_b) {
            (Ok(_), Err(err)) | (Err(err), Ok(_)) => {
                assert_eq!(err.code, SessionErrorCode::InviteSpent);
            }
            (Ok(_), Ok(_)) => panic!("double redemption must never succeed twice"),
            (Err(a), Err(b)) => panic!(
                "expected one winner, got errors: {:?} ({}) and {:?} ({})",
                a.code, a.message, b.code, b.message
            ),
        }
        assert_eq!(
            server.enrolled_peer_count(),
            1,
            "atomic Commit enrolls exactly one peer"
        );

        redeemer_a.shutdown().await;
        redeemer_b.shutdown().await;
    }

    /// Even if `remotes.json` becomes unwritable during Commit rollback, the
    /// provisional remote and its provisional pair-back offer are discarded
    /// immediately in memory and dropped from disk on restart via
    /// `drop_uncommitted`.
    #[tokio::test]
    async fn rollback_discards_provisional_remote_in_memory_and_on_restart_if_write_fails() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let before = kept_around(&data, &serving);
        let path = data.path().join(REMOTES_FILE);
        let blocked = path.clone();

        // Make `remotes.json` unwritable right as Commit is refused.
        let way = answering_at(&serving, move |request| {
            let blocked = blocked.clone();
            async move {
                let body = request.into_body().collect().await.unwrap().to_bytes();
                let asked: serde_json::Value = serde_json::from_slice(&body).unwrap();
                if asked["phase"] == "prepare" {
                    http::Response::builder()
                        .status(StatusCode::OK)
                        .header(http::header::CONTENT_TYPE, "application/json")
                        .body(Full::new(Bytes::from(
                            serde_json::json!({
                                "hostname": "workstation",
                                "protocol_version": crate::protocol::PROTOCOL_VERSION,
                            })
                            .to_string(),
                        )))
                        .unwrap()
                } else {
                    // Preserve the uncommitted file's bytes, then block writes by replacing it with a directory.
                    let uncommitted_bytes = std::fs::read(&blocked).unwrap();
                    std::fs::remove_file(&blocked).unwrap();
                    std::fs::create_dir(&blocked).unwrap();
                    std::fs::write(blocked.join("uncommitted.bak"), uncommitted_bytes).unwrap();
                    http::Response::builder()
                        .status(StatusCode::GONE)
                        .header(http::header::CONTENT_TYPE, "application/json")
                        .body(Full::new(Bytes::from(
                            serde_json::json!({
                                "code": "invite_spent",
                                "message": "Invite has already been spent",
                            })
                            .to_string(),
                        )))
                        .unwrap()
                }
            }
        })
        .await;

        let redeemer = redeemer(&data);
        redeemer.attach(Arc::new(OfferingHooks));
        let err = redeemer
            .redeem_as(
                invited(&serving, way),
                RedeemInviteRequest {
                    invite: String::new().into(),
                    name: Some("office".to_owned()),
                    ways: Vec::new(),
                    pair_back: true,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
                Redemption {
                    peer_name: Some("laptop".to_owned()),
                    replacing: true,
                    ..Default::default()
                },
            )
            .await
            .expect_err("refused Commit fails");
        assert_eq!(err.code, SessionErrorCode::InviteSpent);
        assert_eq!(
            redeemer
                .list_remotes()
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            ["laptop", "desk", "studio"],
            "provisional replacement is discarded immediately in memory even when disk write fails"
        );
        assert!(
            redeemer.offers_made_to(serving.fingerprint()).is_empty(),
            "provisional pair-back offer is discarded immediately in memory"
        );

        // Simulate restart with the uncommitted file still on disk.
        let uncommitted_bytes = std::fs::read(path.join("uncommitted.bak")).unwrap();
        std::fs::remove_dir_all(&path).unwrap();
        std::fs::write(&path, uncommitted_bytes).unwrap();
        let reopened = self::redeemer(&data);
        assert!(reopened.drop_uncommitted());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "restart cleans up uncommitted remote and restores original pairings"
        );
    }

    #[test]
    fn loading_stored_remotes_skips_ineligible_direct_ways_without_losing_other_ways_or_trust() {
        use std::net::{SocketAddr, SocketAddrV6};

        let data = tempfile::tempdir().unwrap();
        let pin_a = IdentityMaterial::fresh().fingerprint();
        let pin_b = IdentityMaterial::fresh().fingerprint();
        let scoped = SocketAddr::V6(SocketAddrV6::new("fe80::1".parse().unwrap(), 7777, 0, 2));
        let stored = vec![
            StoredRemote {
                remote: Remote {
                    edit_revision: Default::default(),
                    name: "mixed".to_owned(),
                    fingerprint: pin_a.to_hex(),
                    ways: vec![
                        Way::Direct(scoped),
                        Way::Direct("169.254.1.2:7777".parse().unwrap()),
                        Way::Direct("127.0.0.1:7777".parse().unwrap()),
                        Way::Direct("[::1]:7777".parse().unwrap()),
                        Way::Direct("0.0.0.0:7777".parse().unwrap()),
                        Way::Direct("224.0.0.1:7777".parse().unwrap()),
                        Way::Direct("255.255.255.255:7777".parse().unwrap()),
                        Way::Direct("[::ffff:192.168.1.20]:7777".parse().unwrap()),
                        Way::Direct("192.168.1.20:7777".parse().unwrap()),
                        Way::Direct("100.64.0.7:7777".parse().unwrap()),
                        Way::Direct("[fd7a:115c::1]:7777".parse().unwrap()),
                        Way::Wsl { port: 4096 },
                        Way::Relay("http://127.0.0.1:8080".to_owned()),
                    ],
                    status: RemoteStatus::Available,
                    icon: None,
                    capabilities: None,
                    posture_ceiling: None,
                    identity: None,
                    network_sharing: Default::default(),
                },
                server_pin: pin_a,
                answered: vec![
                    Way::Direct(scoped),
                    Way::Direct("[::ffff:192.168.1.20]:7777".parse().unwrap()),
                ],
                generation: 1,
                offer: None,
                uncommitted: false,
                direct_ways: StoredDirectWays::default(),
            },
            StoredRemote {
                remote: Remote {
                    edit_revision: Default::default(),
                    name: "only-ineligible".to_owned(),
                    fingerprint: pin_b.to_hex(),
                    ways: vec![
                        Way::Direct("[fe80::1]:7777".parse().unwrap()),
                        Way::Direct("169.254.10.20:7777".parse().unwrap()),
                    ],
                    status: RemoteStatus::Available,
                    icon: None,
                    capabilities: None,
                    posture_ceiling: None,
                    identity: None,
                    network_sharing: Default::default(),
                },
                server_pin: pin_b,
                answered: vec![Way::Direct("[fe80::1]:7777".parse().unwrap())],
                generation: 2,
                offer: None,
                uncommitted: false,
                direct_ways: StoredDirectWays::default(),
            },
        ];
        write_private_json(&data.path().join(REMOTES_FILE), &stored).unwrap();

        // Standard production timings must sanitize on load while preserving both pairings.
        let redeemer = Redeemer::new(
            data.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(IdentityMaterial::fresh())),
            RedeemerTimings::default(),
        )
        .unwrap();

        let mixed = redeemer
            .stored_remote("mixed")
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(
            mixed.remote.ways,
            vec![
                Way::Direct("192.168.1.20:7777".parse().unwrap()),
                Way::Direct("100.64.0.7:7777".parse().unwrap()),
                Way::Direct("[fd7a:115c::1]:7777".parse().unwrap()),
                Way::Wsl { port: 4096 },
                Way::Relay("http://127.0.0.1:8080".to_owned()),
            ]
        );
        assert_eq!(
            mixed.answered,
            vec![Way::Direct("192.168.1.20:7777".parse().unwrap())]
        );

        // Existing trust is preserved even if every stored way was ineligible.
        let only_ineligible = redeemer
            .stored_remote("only-ineligible")
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(only_ineligible.server_pin, pin_b);
        assert!(only_ineligible.remote.ways.is_empty());
        assert!(only_ineligible.answered.is_empty());
    }

    #[tokio::test]
    async fn standard_redeem_skips_ineligible_direct_ways_and_fails_cleanly_when_none_remain() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let standard = Redeemer::new(
            data.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(IdentityMaterial::fresh())),
            RedeemerTimings::default(),
        )
        .unwrap();

        let ineligible_only = ParsedInvite {
            hostname: "workstation".to_owned(),
            server_pin: serving.fingerprint(),
            token: crate::new_token(),
            staged_ways: Vec::new(),
            ways: vec![
                Way::Direct("[fe80::1]:7777".parse().unwrap()),
                Way::Direct("169.254.1.2:7777".parse().unwrap()),
                Way::Direct("127.0.0.1:7777".parse().unwrap()),
                Way::Direct("0.0.0.0:7777".parse().unwrap()),
                Way::Direct("224.0.0.1:7777".parse().unwrap()),
                Way::Direct("255.255.255.255:7777".parse().unwrap()),
            ],
        };
        let err = standard
            .redeem(
                ineligible_only,
                RedeemInviteRequest {
                    invite: String::new().into(),
                    name: Some("workstation".to_owned()),
                    ways: Vec::new(),
                    pair_back: false,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
            )
            .await
            .expect_err("invite with only ineligible direct ways must be refused");
        assert_eq!(err.code, SessionErrorCode::InvalidInviteWays);

        // With a surviving WSL way alongside ineligible direct ways, redemption succeeds
        // and stores only the eligible way.
        let bus = crate::wsl::testing::VirtualWslBus::new(crate::VmId(uuid::Uuid::new_v4()));
        let wsl_port = 0x5348_00C1;
        let wsl_listener = bus.wsl_transport().bind(None, wsl_port).unwrap();
        let pq = crate::pq::pq_server_config(
            &serving.signer,
            Arc::new(AllowAnyClient),
            vec![super::super::MULTIPLEXED.to_vec()],
            true,
        )
        .unwrap();
        let tls = tokio_rustls::TlsAcceptor::from(pq.config);
        let server_task = tokio::spawn(async move {
            loop {
                let Ok(stream) = wsl_listener.accept().await else {
                    break;
                };
                let tls = tls.clone();
                tokio::spawn(async move {
                    let Ok(accepted) = tls.accept(stream).await else {
                        return;
                    };
                    let service = hyper::service::service_fn(|_req| async {
                        let body = serde_json::json!({
                            "hostname": "workstation",
                            "protocol_version": crate::protocol::PROTOCOL_VERSION,
                        });
                        Ok::<_, std::convert::Infallible>(
                            http::Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::from(serde_json::to_vec(&body).unwrap())))
                                .unwrap(),
                        )
                    });
                    let _ = hyper::server::conn::http2::Builder::new(
                        hyper_util::rt::TokioExecutor::new(),
                    )
                    .serve_connection(hyper_util::rt::TokioIo::new(accepted), service)
                    .await;
                });
            }
        });
        let standard = standard.with_wsl_transport(bus.windows_transport());
        let mixed_invite = ParsedInvite {
            hostname: "workstation".to_owned(),
            server_pin: serving.fingerprint(),
            token: crate::new_token(),
            staged_ways: Vec::new(),
            ways: vec![
                Way::Direct("[fe80::1]:7777".parse().unwrap()),
                Way::Direct("169.254.1.2:7777".parse().unwrap()),
                Way::Direct("127.0.0.1:7777".parse().unwrap()),
                Way::Wsl { port: wsl_port },
            ],
        };
        let remote = standard
            .redeem(
                mixed_invite,
                RedeemInviteRequest {
                    invite: String::new().into(),
                    name: Some("workstation".to_owned()),
                    ways: Vec::new(),
                    pair_back: false,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
            )
            .await
            .unwrap_or_else(|e| {
                panic!(
                    "ineligible direct ways are skipped without discarding WSL way: {}",
                    e.message
                )
            });
        assert_eq!(remote.ways, vec![Way::Wsl { port: wsl_port }]);
        server_task.abort();
    }

    #[tokio::test]
    async fn late_discovery_update_after_authenticated_revocation_is_rejected_and_does_not_match() {
        use crate::{
            discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret},
            protocol::PostureCeiling,
        };

        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let server_pin = serving.fingerprint();

        // Pinned Serving Server that returns authenticated 401 Unauthorized on `/health`.
        let way = answering_at(&serving, |_request| async move {
            http::Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .header(
                    PAIRING_PROTOCOL_HEADER,
                    PairingProtocol::CURRENT.header_value(),
                )
                .body(Full::<Bytes>::default())
                .unwrap()
        })
        .await;

        let redeemer = holding(redeemer(&data), &serving, way);
        let stored = redeemer
            .stored_remote("workstation")
            .unwrap_or_else(|e| panic!("{}", e.message));
        let epoch = redeemer.identity_epoch();
        let s1 = DiscoverySecret::from_bytes([0x61; 32]);
        let s2 = DiscoverySecret::from_bytes([0x62; 32]);
        let nonce = DiscoveryNonce::from_bytes([0x63; 16]);
        let beacon_s1 = DiscoveryInstance::for_announcement(&s1, &server_pin, nonce).encode();
        let beacon_s2 = DiscoveryInstance::for_announcement(&s2, &server_pin, nonce).encode();

        let upd = |secret| PairingUpdate {
            direct: crate::DirectListenerOffer::Closed,
            relays: vec![],
            offer: None,
            grant: PeerGrant::new(Vec::<PeerCapability>::new(), PostureCeiling::Ask).into(),
            discovery_secret: secret,
            transport_support: crate::TransportSupport::empty(),
            network_sharing: None,
        };

        let seq1 = redeemer.next_discovery_update_seq();
        assert_eq!(
            redeemer.apply_staged_update_discovery(&stored, epoch, seq1, &upd(Some(s1.clone()))),
            DiscoveryApplyOutcome::Applied
        );
        assert_eq!(redeemer.match_discovery_instance(&beacon_s1).len(), 1);

        // Capture a late update sequence before the authenticated 401 lands.
        let late_seq = redeemer.next_discovery_update_seq();

        // Probe hits pinned server and receives authenticated 401 -> marks Remote Revoked
        // and clears local discovery material immediately.
        let health = redeemer
            .probe_remote("workstation")
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(health.status, RemoteStatus::Revoked);
        assert!(redeemer.discovery_secret_for("workstation").is_none());
        assert!(redeemer.match_discovery_instance(&beacon_s1).is_empty());

        // Late/in-flight update arriving after authenticated revocation MUST be rejected
        // and MUST NOT restore discovery material or allow matching!
        assert_eq!(
            redeemer.apply_staged_update_discovery(
                &stored,
                epoch,
                late_seq,
                &upd(Some(s2.clone()))
            ),
            DiscoveryApplyOutcome::RejectedRevoked
        );
        let newer_seq = redeemer.next_discovery_update_seq();
        assert_eq!(
            redeemer.apply_staged_update_discovery(&stored, epoch, newer_seq, &upd(Some(s2))),
            DiscoveryApplyOutcome::RejectedRevoked
        );
        assert!(redeemer.discovery_secret_for("workstation").is_none());
        assert!(redeemer.match_discovery_instance(&beacon_s1).is_empty());
        assert!(redeemer.match_discovery_instance(&beacon_s2).is_empty());

        // Restarting Redeemer also loads no discovery secret for the revoked remote.
        let restarted = Redeemer::new(
            data.path(),
            PairingProtocol::CURRENT,
            Arc::clone(&redeemer.identity),
            RedeemerTimings {
                direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
                ..RedeemerTimings::default()
            },
        )
        .unwrap();
        assert!(restarted.discovery_secret_for("workstation").is_none());
        assert!(restarted.match_discovery_instance(&beacon_s1).is_empty());
    }

    fn loopback_discovery_interface() -> crate::DiscoveryInterface {
        let iface = if_addrs::get_if_addrs()
            .expect("enumerate OS interfaces")
            .into_iter()
            .find(|iface| iface.ip() == std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
            .expect("loopback IPv4 interface exists on every desktop OS");
        let index = iface
            .index
            .filter(|idx| *idx != 0)
            .expect("loopback interface has nonzero OS index");
        crate::DiscoveryInterface {
            index,
            name: iface.name,
            on_link_prefixes: vec![
                crate::IpPrefix::v4(std::net::Ipv4Addr::new(127, 0, 0, 0), 8).unwrap(),
            ],
        }
    }

    fn health_ok_json() -> Bytes {
        Bytes::from(
            serde_json::to_vec(&PairingHealth {
                protocol_version: PairingProtocol::CURRENT.version,
                host: None,
                grant: PeerGrant::new(
                    [PeerCapability::SessionsRead],
                    crate::protocol::PostureCeiling::Ask,
                )
                .into(),
                transport_support: TransportSupport::empty(),
            })
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn interface_confined_socket_connects_on_real_loopback_and_rejects_uncertain_confinement()
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accept = tokio::spawn(async move { listener.accept().await });

        // Uncertain confinement (index 0 or empty name) MUST fail closed.
        assert!(
            crate::client::open_direct_socket_on_interface(
                addr,
                0,
                "lo0",
                DirectAddressPolicy::ALLOWING_LOOPBACK
            )
            .await
            .is_err()
        );
        assert!(
            crate::client::open_direct_socket_on_interface(
                addr,
                1,
                "",
                DirectAddressPolicy::ALLOWING_LOOPBACK
            )
            .await
            .is_err()
        );
        // Standard policy rejects loopback even on a valid interface.
        let lo = loopback_discovery_interface();
        assert!(
            crate::client::open_direct_socket_on_interface(
                addr,
                lo.index,
                &lo.name,
                DirectAddressPolicy::STANDARD
            )
            .await
            .is_err()
        );
        // Real interface-confined TCP connect succeeds on the real loopback OS interface.
        let _stream = crate::client::open_direct_socket_on_interface(
            addr,
            lo.index,
            &lo.name,
            DirectAddressPolicy::ALLOWING_LOOPBACK,
        )
        .await
        .expect("interface-confined TCP connect succeeds on loopback interface");
        assert!(accept.await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn suspended_remote_allows_only_bounded_fresh_lan_match_requires_proof_and_health_and_waits_for_authenticated_reopening()
     {
        use crate::discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret};

        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let impostor = IdentityMaterial::fresh();
        let lo = loopback_discovery_interface();

        // 1. Saved manual listener: MUST NEVER be dialled while suspended!
        let manual_hits = Arc::new(AtomicUsize::new(0));
        let manual_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let manual_addr = manual_listener.local_addr().unwrap();
        let manual_hits_task = Arc::clone(&manual_hits);
        let _manual_task = tokio::spawn(async move {
            while manual_listener.accept().await.is_ok() {
                manual_hits_task.fetch_add(1, Ordering::SeqCst);
            }
        });

        // 2. Real pinned server answering `/health` with 200 OK on a new port
        //    (unknown to saved ways — discoverable ONLY via LAN announcement!).
        let lan_health_hits = Arc::new(AtomicUsize::new(0));
        let lan_way = answering_at(&serving, {
            let lan_health_hits = Arc::clone(&lan_health_hits);
            move |request| {
                let lan_health_hits = Arc::clone(&lan_health_hits);
                async move {
                    let base = http::Response::builder().header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    );
                    if request.uri().path() == "/health" {
                        lan_health_hits.fetch_add(1, Ordering::SeqCst);
                        return base
                            .status(StatusCode::OK)
                            .header(http::header::CONTENT_TYPE, "application/json")
                            .body(Full::new(health_ok_json()))
                            .unwrap();
                    }
                    base.status(StatusCode::NOT_FOUND)
                        .body(Full::<Bytes>::default())
                        .unwrap()
                }
            }
        })
        .await;
        let Way::Direct(lan_addr) = lan_way else {
            panic!("expected direct way");
        };

        // 3. Impostor (wrong pin) answering on another port.
        let impostor_way = answering_at(&impostor, |_| async move {
            http::Response::builder()
                .status(StatusCode::OK)
                .body(Full::<Bytes>::default())
                .unwrap()
        })
        .await;
        let Way::Direct(impostor_addr) = impostor_way else {
            panic!("expected direct way");
        };

        // Seed remote with saved manual IP + automatic IP, then apply authenticated `Closed` update.
        let redeemer = holding(redeemer(&data), &serving, Way::Direct(manual_addr));
        let refusals = Arc::new(Refusals::default());
        redeemer.attach(refusals.clone());
        {
            let mut remotes = redeemer.remotes.write().unwrap();
            let stored = remotes
                .iter_mut()
                .find(|r| r.remote.name == "workstation")
                .unwrap();
            stored.direct_ways = StoredDirectWays {
                tracked: true,
                listener_state: crate::StoredListenerState::Open,
                automatic_ips: vec![],
                configured_hostnames: vec![],
                manual_ips: vec![
                    DirectIpOffer::from_socket_addr(
                        manual_addr,
                        DirectAddressPolicy::ALLOWING_LOOPBACK,
                    )
                    .unwrap(),
                ],
                invite_only_hostnames: vec![],
                answered_direct: vec![],
            };
        }
        let mut stored = redeemer.stored_remote("workstation").ok().unwrap();
        let client = redeemer.pairing_client(&stored).await.ok().unwrap();
        let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();
        let secret = DiscoverySecret::from_bytes([0x66; 32]);
        let closed_update = PairingUpdate {
            direct: crate::DirectListenerOffer::Closed,
            relays: vec![],
            offer: None,
            grant: PeerGrant::new(
                [PeerCapability::SessionsRead],
                crate::protocol::PostureCeiling::Ask,
            )
            .into(),
            discovery_secret: Some(secret.clone()),
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        };
        assert!(matches!(
            redeemer.apply_staged_pairing_update(
                &mut stored,
                &mut fence,
                &closed_update,
                PairingProtocol::CURRENT.version
            ),
            PairingUpdateApplyOutcome::Applied { .. }
        ));
        assert!(redeemer.is_direct_suspended("workstation"));
        // Browsing MUST stay eligible even when the last update said `Closed`!
        assert!(redeemer.has_discovery_eligible_remotes());

        // Without any fresh LAN candidate: returns NoFreshCandidates and NEVER touches manual_addr.
        assert!(matches!(
            redeemer.probe_suspended_remote_via_lan("workstation").await,
            LanSuspendedProbeOutcome::NoFreshCandidates
        ));
        assert_eq!(manual_hits.load(Ordering::SeqCst), 0);

        // Wrong-pin impostor matched on LAN: fails attempt-locally and NEVER revokes trust!
        let nonce_imp = DiscoveryNonce::from_bytes([0x01; 16]);
        let inst_imp =
            DiscoveryInstance::for_announcement(&secret, &serving.fingerprint(), nonce_imp)
                .encode();
        let browse_gen = redeemer.lan_discovery_cache().browse_generation();
        let ingest_imp = redeemer.ingest_lan_discovery(&ObservedLanService {
            instance_name: inst_imp.clone(),
            tcp_port: impostor_addr.port(),
            udp_port: None,
            addresses: vec![impostor_addr.ip()],
            interface: lo.clone(),
            ttl: tokio::time::Duration::from_secs(30),
            browse_generation: browse_gen,
        });
        assert_eq!(ingest_imp.admitted, 1);
        match redeemer.probe_suspended_remote_via_lan("workstation").await {
            LanSuspendedProbeOutcome::Unreached(failures) => {
                assert!(matches!(failures.primary(), PrimaryUnreached::WrongPin));
            }
            _ => panic!("expected Unreached(WrongPin)"),
        }
        assert_eq!(
            refusals.0.load(Ordering::SeqCst),
            0,
            "wrong pin MUST NOT revoke trust"
        );
        assert_eq!(
            redeemer
                .stored_remote("workstation")
                .ok()
                .unwrap()
                .remote
                .status,
            RemoteStatus::Available
        );
        assert_eq!(manual_hits.load(Ordering::SeqCst), 0);

        // Withdraw impostor and ingest genuine pinned server's LAN announcement!
        redeemer
            .lan_discovery_cache()
            .remove_instance(&inst_imp, lo.index);
        let nonce_real = DiscoveryNonce::from_bytes([0x02; 16]);
        let inst_real =
            DiscoveryInstance::for_announcement(&secret, &serving.fingerprint(), nonce_real)
                .encode();
        let ingest_real = redeemer.ingest_lan_discovery(&ObservedLanService {
            instance_name: inst_real,
            tcp_port: lan_addr.port(),
            udp_port: None,
            addresses: vec![lan_addr.ip()],
            interface: lo.clone(),
            ttl: tokio::time::Duration::from_secs(30),
            browse_generation: browse_gen,
        });
        assert_eq!(ingest_real.admitted, 1);

        let proved = redeemer.probe_suspended_remote_via_lan("workstation").await;
        match proved {
            LanSuspendedProbeOutcome::Proved { candidate, .. } => {
                assert_eq!(candidate.tcp_socket_addr(), lan_addr);
                assert_eq!(candidate.interface_index, lo.index);
            }
            _ => panic!("expected Proved on genuine pinned server LAN match"),
        }
        assert_eq!(lan_health_hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            manual_hits.load(Ordering::SeqCst),
            0,
            "saved manual IP MUST NOT be dialled while suspended"
        );

        // CRITICAL INVARIANTS after bounded LAN recovery proof:
        // 1. Saved manual & automatic ways REMAIN SUSPENDED until authenticated reopening!
        assert!(redeemer.is_direct_suspended("workstation"));
        let stored_after_probe = redeemer.stored_remote("workstation").ok().unwrap();
        assert!(stored_after_probe.direct_ways_suspended());
        assert!(
            stored_after_probe
                .staged_dialling_order(DirectAddressPolicy::ALLOWING_LOOPBACK)
                .is_empty(),
            "saved manual ways must remain suspended before authenticated PairingUpdate(Open)"
        );
        // 2. Discovered LAN address MUST NOT be persisted to remotes.json!
        redeemer.flush_pending_writes_sync();
        let remotes_json = std::fs::read_to_string(data.path().join(REMOTES_FILE)).unwrap();
        assert!(
            !remotes_json.contains(&lan_addr.port().to_string()),
            "discovered LAN candidate must NEVER be persisted to remotes.json"
        );

        // 3. Authenticated reopening (`PairingUpdate` with `Open`) lifts suspension and restores saved manual ways!
        let open_update = PairingUpdate {
            direct: crate::DirectListenerOffer::Open {
                addresses: vec![],
                hostnames: vec![],
            },
            relays: vec![],
            offer: None,
            grant: PeerGrant::new(
                [PeerCapability::SessionsRead],
                crate::protocol::PostureCeiling::Ask,
            )
            .into(),
            discovery_secret: Some(secret.clone()),
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        };
        assert!(matches!(
            redeemer.apply_staged_pairing_update(
                &mut stored,
                &mut fence,
                &open_update,
                PairingProtocol::CURRENT.version
            ),
            PairingUpdateApplyOutcome::Applied { .. }
        ));
        assert!(!redeemer.is_direct_suspended("workstation"));
        let restored = redeemer
            .stored_remote("workstation")
            .ok()
            .unwrap()
            .staged_dialling_order(DirectAddressPolicy::ALLOWING_LOOPBACK);
        assert_eq!(restored.len(), 1);

        // 4. Wake clears ephemeral standing LAN carrier and evicts cache!
        assert!(client.standing_lan_direct().is_some());
        redeemer.note_system_wake();
        assert!(client.standing_lan_direct().is_none());
        assert!(redeemer.fresh_lan_candidates_for(&stored).is_empty());

        redeemer.shutdown().await;
    }

    #[tokio::test]
    async fn suspended_lan_probe_records_authenticated_401_revocation_and_coalesces_concurrent_probes()
     {
        use crate::discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret};

        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let lo = loopback_discovery_interface();

        let entered_health = Arc::new(tokio::sync::Notify::new());
        let release_health = Arc::new(tokio::sync::Notify::new());
        let health_calls = Arc::new(AtomicUsize::new(0));
        let lan_way = answering_at(&serving, {
            let entered_health = Arc::clone(&entered_health);
            let release_health = Arc::clone(&release_health);
            let health_calls = Arc::clone(&health_calls);
            move |request| {
                let entered_health = Arc::clone(&entered_health);
                let release_health = Arc::clone(&release_health);
                let health_calls = Arc::clone(&health_calls);
                async move {
                    let base = http::Response::builder().header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    );
                    if request.uri().path() == "/health" {
                        health_calls.fetch_add(1, Ordering::SeqCst);
                        entered_health.notify_one();
                        release_health.notified().await;
                        return base
                            .status(StatusCode::UNAUTHORIZED)
                            .body(Full::<Bytes>::default())
                            .unwrap();
                    }
                    base.status(StatusCode::NOT_FOUND)
                        .body(Full::<Bytes>::default())
                        .unwrap()
                }
            }
        })
        .await;
        let Way::Direct(lan_addr) = lan_way else {
            panic!("expected direct way");
        };

        let redeemer = holding(redeemer(&data), &serving, Way::Direct(lan_addr));
        let refusals = Arc::new(Refusals::default());
        redeemer.attach(refusals.clone());
        let mut stored = redeemer.stored_remote("workstation").ok().unwrap();
        let client = redeemer.pairing_client(&stored).await.ok().unwrap();
        let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();
        let secret = DiscoverySecret::from_bytes([0x77; 32]);
        let closed = PairingUpdate {
            direct: crate::DirectListenerOffer::Closed,
            relays: vec![],
            offer: None,
            grant: PeerGrant::new(
                [PeerCapability::SessionsRead],
                crate::protocol::PostureCeiling::Ask,
            )
            .into(),
            discovery_secret: Some(secret.clone()),
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        };
        assert!(matches!(
            redeemer.apply_staged_pairing_update(
                &mut stored,
                &mut fence,
                &closed,
                PairingProtocol::CURRENT.version
            ),
            PairingUpdateApplyOutcome::Applied { .. }
        ));

        let nonce = DiscoveryNonce::from_bytes([0x12; 16]);
        let inst =
            DiscoveryInstance::for_announcement(&secret, &serving.fingerprint(), nonce).encode();
        let browse_gen = redeemer.lan_discovery_cache().browse_generation();
        assert_eq!(
            redeemer
                .ingest_lan_discovery(&ObservedLanService {
                    instance_name: inst.clone(),
                    tcp_port: lan_addr.port(),
                    udp_port: None,
                    addresses: vec![lan_addr.ip()],
                    interface: lo,
                    ttl: tokio::time::Duration::from_secs(30),
                    browse_generation: browse_gen,
                })
                .admitted,
            1
        );

        let first = tokio::spawn({
            let redeemer = redeemer.clone();
            async move { redeemer.probe_suspended_remote_via_lan("workstation").await }
        });
        entered_health.notified().await;

        // Second concurrent probe MUST coalesce instead of starting another dial!
        assert!(matches!(
            redeemer.probe_suspended_remote_via_lan("workstation").await,
            LanSuspendedProbeOutcome::AlreadyInFlight
        ));
        assert_eq!(health_calls.load(Ordering::SeqCst), 1);

        // Release the 401 from the pinned server -> MUST mark revoked and clear discovery!
        release_health.notify_one();
        assert!(matches!(
            first.await.unwrap(),
            LanSuspendedProbeOutcome::Revoked
        ));
        assert_eq!(refusals.0.load(Ordering::SeqCst), 1);
        assert_eq!(
            redeemer
                .stored_remote("workstation")
                .ok()
                .unwrap()
                .remote
                .status,
            RemoteStatus::Revoked
        );
        assert!(redeemer.discovery_secret_for("workstation").is_none());
        assert!(redeemer.fresh_lan_candidates_for(&stored).is_empty());
        assert!(!redeemer.has_discovery_eligible_remotes());

        redeemer.shutdown().await;
    }

    #[tokio::test]
    async fn shared_scheduler_races_fresh_lan_ahead_of_slow_dns_and_unproven_ways_and_never_uses_proxy_for_lan()
     {
        use crate::discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret};

        struct HangingResolver;
        impl HostResolver for HangingResolver {
            fn lookup(
                &self,
                _ascii_host: &str,
                _port: u16,
            ) -> futures_util::future::BoxFuture<'static, std::io::Result<Vec<SocketAddr>>>
            {
                Box::pin(async {
                    std::future::pending::<()>().await;
                    Ok(Vec::new())
                })
            }
        }

        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let lo = loopback_discovery_interface();

        // Fast LAN endpoint (pinned server).
        let lan_way = answering_at(&serving, |_| async move {
            http::Response::builder()
                .header(
                    PAIRING_PROTOCOL_HEADER,
                    PairingProtocol::CURRENT.header_value(),
                )
                .status(StatusCode::OK)
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Full::new(health_ok_json()))
                .unwrap()
        })
        .await;
        let Way::Direct(lan_addr) = lan_way else {
            panic!("expected direct way");
        };

        // Unproven saved dead port (listening socket that never responds / blackhole-like delay
        // — we accept TCP and stall before TLS so stagger would otherwise delay anything behind it).
        let stalled_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stalled_addr = stalled_listener.local_addr().unwrap();
        let _stall_task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = stalled_listener.accept().await {
                held.push(stream);
            }
        });

        let redeemer = holding(redeemer(&data), &serving, Way::Direct(stalled_addr));
        let stored = redeemer.stored_remote("workstation").ok().unwrap();
        let secret = DiscoverySecret::from_bytes([0x88; 32]);
        let epoch = redeemer.identity_epoch();
        let seq = redeemer.next_discovery_update_seq();
        assert_eq!(
            redeemer.apply_staged_commit_discovery(
                &stored,
                epoch,
                seq,
                &EnrollmentResponse::commit(
                    "workstation".to_owned(),
                    PairingProtocol::CURRENT.version,
                    PeerGrant::new(
                        [PeerCapability::SessionsRead],
                        crate::protocol::PostureCeiling::Ask,
                    )
                    .into(),
                    Some(secret.clone()),
                ),
            ),
            DiscoveryApplyOutcome::Applied
        );

        let nonce = DiscoveryNonce::from_bytes([0x24; 16]);
        let inst =
            DiscoveryInstance::for_announcement(&secret, &serving.fingerprint(), nonce).encode();
        let browse_gen = redeemer.lan_discovery_cache().browse_generation();
        assert_eq!(
            redeemer
                .ingest_lan_discovery(&ObservedLanService {
                    instance_name: inst.clone(),
                    tcp_port: lan_addr.port(),
                    udp_port: None,
                    addresses: vec![lan_addr.ip()],
                    interface: lo.clone(),
                    ttl: tokio::time::Duration::from_secs(60),
                    browse_generation: browse_gen,
                })
                .admitted,
            1
        );

        let lan_candidates = redeemer.fresh_lan_candidates_for(&stored);
        assert_eq!(lan_candidates.len(), 1);

        // Build input with unproven stalled IP + hanging hostname + fresh LAN candidate.
        // LAN candidate MUST race FIRST ahead of unproven ways and NEVER wait on hanging DNS!
        let mut input = crate::StagedDialInput {
            wsl_ports: vec![],
            recent_direct: vec![],
            lan_candidates: lan_candidates.clone(),
            unproven_direct: vec![
                StagedDirectWay::Ip(
                    crate::DirectIpEndpoint::new(
                        stalled_addr,
                        None,
                        IpProvenance::Automatic,
                        DirectAddressPolicy::ALLOWING_LOOPBACK,
                    )
                    .unwrap(),
                ),
                StagedDirectWay::Hostname(crate::DirectHostnameEndpoint {
                    host: crate::DirectHostname::parse("slow.example.invalid").unwrap(),
                    ports: crate::DirectPorts::from_tcp(7777).unwrap(),
                    provenance: crate::HostnameProvenance::Persistent,
                    follows_listener: false,
                }),
            ],
            relays: vec![],
            allow_unchosen_relays: false,
        };

        let client = redeemer.pairing_client(&stored).await.ok().unwrap();
        let (_tx, rx) = watch::channel(());
        let limits = DirectDialLimits {
            lookup_timeout: tokio::time::Duration::from_secs(2),
            max_addresses_per_name: 16,
            max_concurrent_direct_attempts: 4,
            address_attempt_stagger: tokio::time::Duration::from_millis(500),
            direct_attempt_timeout: tokio::time::Duration::from_secs(2),
            ..DirectDialLimits::default()
        };
        let started = tokio::time::Instant::now();
        let winner = crate::dial_staged_input(
            input.clone(),
            client.tls.clone(),
            client.dialer.clone(),
            Arc::new(HangingResolver),
            limits,
            crate::Wanted(rx),
        )
        .await
        .expect("fresh LAN candidate wins immediately without waiting for slow DNS or stalled unproven way");
        assert!(
            started.elapsed() < tokio::time::Duration::from_millis(450),
            "fresh LAN candidate must beat stagger + hanging DNS"
        );
        assert_eq!(winner.lan_candidate, Some(lan_candidates[0].key()));
        assert_eq!(winner.resolved_address, Some(lan_addr));

        // Proxy policy enforcement: if a proxy would intercept the LAN candidate,
        // the scheduler MUST skip the LAN candidate and NEVER dial it through the proxy!
        let mut proxied_dialer = client.dialer.clone();
        proxied_dialer.proxies = DirectProxies::given("http://127.0.0.1:1", "");
        input.unproven_direct.clear();
        let (_tx2, rx2) = watch::channel(());
        let failed = crate::dial_staged_input(
            input,
            client.tls.clone(),
            proxied_dialer,
            Arc::new(HangingResolver),
            limits,
            crate::Wanted(rx2),
        )
        .await;
        assert!(
            failed.is_err(),
            "proxied LAN discovery candidate must be skipped, never tunnelled through proxy"
        );

        redeemer.shutdown().await;
    }

    #[tokio::test]
    async fn active_relay_upgrades_to_ephemeral_lan_candidate_without_probing_idle_remotes_or_persisting()
     {
        use crate::discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret};

        struct DirectToRelayServer {
            relay_url: String,
            target: SocketAddr,
        }

        impl RelayWays for DirectToRelayServer {
            fn chosen(&self, address: &str) -> bool {
                address == self.relay_url
            }

            fn join(
                &self,
                _address: String,
                _server: Fingerprint,
                _wanted: crate::Wanted,
            ) -> futures_util::future::BoxFuture<'static, std::io::Result<Box<dyn crate::ByteStream>>>
            {
                let target = self.target;
                Box::pin(async move {
                    let stream = tokio::net::TcpStream::connect(target).await?;
                    Ok(Box::new(stream) as Box<dyn crate::ByteStream>)
                })
            }

            fn served_through(&self, relay: &str) -> Option<String> {
                (relay == self.relay_url).then(|| self.relay_url.clone())
            }
        }

        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let lo = loopback_discovery_interface();

        // Two distinct listeners for the same pinned server: one representing
        // the Relay path and one representing the fresh LAN path!
        let relay_hits = Arc::new(AtomicUsize::new(0));
        let relay_listener_way = answering_at(&serving, {
            let relay_hits = Arc::clone(&relay_hits);
            move |request| {
                let relay_hits = Arc::clone(&relay_hits);
                async move {
                    let base = http::Response::builder().header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    );
                    if request.uri().path() == "/health" {
                        return base
                            .status(StatusCode::OK)
                            .header(http::header::CONTENT_TYPE, "application/json")
                            .body(Full::new(health_ok_json()))
                            .unwrap();
                    }
                    if request.uri().path().starts_with(PEER_API_PREFIX) {
                        relay_hits.fetch_add(1, Ordering::SeqCst);
                        return base
                            .status(StatusCode::OK)
                            .body(Full::new(Bytes::from_static(b"via-relay")))
                            .unwrap();
                    }
                    base.status(StatusCode::NOT_FOUND)
                        .body(Full::<Bytes>::default())
                        .unwrap()
                }
            }
        })
        .await;
        let Way::Direct(relay_target) = relay_listener_way else {
            panic!("expected direct target");
        };

        let lan_hits = Arc::new(AtomicUsize::new(0));
        let lan_way = answering_at(&serving, {
            let lan_hits = Arc::clone(&lan_hits);
            move |request| {
                let lan_hits = Arc::clone(&lan_hits);
                async move {
                    let base = http::Response::builder().header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    );
                    if request.uri().path() == "/health" {
                        return base
                            .status(StatusCode::OK)
                            .header(http::header::CONTENT_TYPE, "application/json")
                            .body(Full::new(health_ok_json()))
                            .unwrap();
                    }
                    if request.uri().path().starts_with(PEER_API_PREFIX) {
                        lan_hits.fetch_add(1, Ordering::SeqCst);
                        return base
                            .status(StatusCode::OK)
                            .body(Full::new(Bytes::from_static(b"via-lan")))
                            .unwrap();
                    }
                    base.status(StatusCode::NOT_FOUND)
                        .body(Full::<Bytes>::default())
                        .unwrap()
                }
            }
        })
        .await;
        let Way::Direct(lan_addr) = lan_way else {
            panic!("expected direct target");
        };

        let relay_url = "https://relay.example.com".to_owned();
        let redeemer = holding(redeemer(&data), &serving, Way::Relay(relay_url.clone()));
        redeemer.reach_relays_through(Arc::new(DirectToRelayServer {
            relay_url: relay_url.clone(),
            target: relay_target,
        }));

        let stored = redeemer.stored_remote("workstation").ok().unwrap();
        let secret = DiscoverySecret::from_bytes([0x99; 32]);
        let epoch = redeemer.identity_epoch();
        let seq = redeemer.next_discovery_update_seq();
        assert_eq!(
            redeemer.apply_staged_commit_discovery(
                &stored,
                epoch,
                seq,
                &EnrollmentResponse::commit(
                    "workstation".to_owned(),
                    PairingProtocol::CURRENT.version,
                    PeerGrant::new(
                        [PeerCapability::SessionsRead],
                        crate::protocol::PostureCeiling::Ask,
                    )
                    .into(),
                    Some(secret.clone()),
                ),
            ),
            DiscoveryApplyOutcome::Applied
        );
        let nonce = DiscoveryNonce::from_bytes([0x31; 16]);
        let inst =
            DiscoveryInstance::for_announcement(&secret, &serving.fingerprint(), nonce).encode();
        let browse_gen = redeemer.lan_discovery_cache().browse_generation();
        assert_eq!(
            redeemer
                .ingest_lan_discovery(&ObservedLanService {
                    instance_name: inst.clone(),
                    tcp_port: lan_addr.port(),
                    udp_port: None,
                    addresses: vec![lan_addr.ip()],
                    interface: lo.clone(),
                    ttl: tokio::time::Duration::from_secs(60),
                    browse_generation: browse_gen,
                })
                .admitted,
            1
        );

        // 1. Idle remote (no standing Relay connection): MUST NOT start a probe
        //    even when a fresh LAN candidate is present!
        assert!(
            !redeemer.trigger_lan_upgrade_on_active_relay("workstation"),
            "idle remote must not be probed"
        );

        // 2. Clear the LAN cache temporarily so the initial request establishes
        //    an active standing Relay connection, then ingest the fresh LAN match
        //    while the Relay is standing.
        redeemer.lan_discovery_cache.on_interface_removed(lo.index);
        let Carried::Answered(first_resp) = redeemer
            .ask_remote(
                "workstation",
                Request::get("/v1/sessions")
                    .body(Full::<Bytes>::default())
                    .unwrap(),
                None,
                1024,
            )
            .await
            .ok()
            .unwrap()
        else {
            panic!("expected Carried::Answered via relay");
        };
        assert_eq!(first_resp.status(), StatusCode::OK);
        assert_eq!(relay_hits.load(Ordering::SeqCst), 1);

        let browse_gen = redeemer.lan_discovery_cache.browse_generation();
        assert_eq!(
            redeemer
                .ingest_lan_discovery(&ObservedLanService {
                    instance_name: inst,
                    tcp_port: lan_addr.port(),
                    udp_port: None,
                    addresses: vec![lan_addr.ip()],
                    interface: lo.clone(),
                    ttl: tokio::time::Duration::from_secs(60),
                    browse_generation: browse_gen,
                })
                .admitted,
            1
        );

        // 3. Now trigger LAN upgrade on active Relay -> MUST start ONE bounded pass
        //    and promote future requests onto the ephemeral LAN carrier!
        assert!(redeemer.trigger_lan_upgrade_on_active_relay("workstation"));

        let client = redeemer.client_of("workstation").unwrap();
        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(3);
        while client.standing_lan_direct().is_none() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for LAN direct upgrade"
            );
            tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
        }

        // Next request MUST go over the promoted direct LAN carrier (NOT Relay),
        // while the existing Relay connection remains standing for draining streams!
        assert!(client.has_standing_relay(&[Way::Relay(relay_url)]));
        let Carried::Answered(second_resp) = redeemer
            .ask_remote(
                "workstation",
                Request::get("/v1/sessions")
                    .body(Full::<Bytes>::default())
                    .unwrap(),
                None,
                1024,
            )
            .await
            .ok()
            .unwrap()
        else {
            panic!("expected Carried::Answered via promoted LAN carrier");
        };
        assert_eq!(second_resp.status(), StatusCode::OK);
        assert_eq!(lan_hits.load(Ordering::SeqCst), 1);
        assert_eq!(relay_hits.load(Ordering::SeqCst), 1);

        // Discovered LAN address MUST NEVER be persisted to remotes.json!
        redeemer.flush_pending_writes_sync();
        let remotes_json = std::fs::read_to_string(data.path().join(REMOTES_FILE)).unwrap();
        assert!(
            !remotes_json.contains(&lan_addr.port().to_string()),
            "promoted LAN candidate must NEVER be persisted to remotes.json"
        );

        // Removing the LAN interface clears both cache and ephemeral standing_direct_lan!
        assert_eq!(redeemer.on_interface_removed(lo.index), 1);
        assert!(client.standing_lan_direct().is_none());
        assert!(redeemer.fresh_lan_candidates_for(&stored).is_empty());

        redeemer.shutdown().await;
    }

    #[tokio::test]
    async fn staged_dial_input_for_separates_recent_successes_lan_matches_unproven_ways_and_suspends_on_closed()
     {
        use crate::discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret};

        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let lo = loopback_discovery_interface();

        let recent_ip = DirectIpOffer::from_socket_addr(
            "127.0.0.1:7101".parse().unwrap(),
            DirectAddressPolicy::ALLOWING_LOOPBACK,
        )
        .unwrap();
        let unproven_ip = DirectIpOffer::from_socket_addr(
            "127.0.0.1:7102".parse().unwrap(),
            DirectAddressPolicy::ALLOWING_LOOPBACK,
        )
        .unwrap();
        let manual_ip = DirectIpOffer::from_socket_addr(
            "127.0.0.1:7103".parse().unwrap(),
            DirectAddressPolicy::ALLOWING_LOOPBACK,
        )
        .unwrap();

        let custom_cache = Arc::new(LanDiscoveryCache::with_ttl_bounds(
            tokio::time::Duration::from_millis(10),
            tokio::time::Duration::from_secs(60),
        ));
        let redeemer = holding_with_ways(
            redeemer(&data).with_lan_discovery_cache(custom_cache),
            &serving,
            vec![
                Way::Wsl { port: 4096 },
                Way::Direct(recent_ip.tcp_socket_addr()),
                Way::Direct(unproven_ip.tcp_socket_addr()),
                Way::Relay("https://relay.example.com".to_owned()),
            ],
            PeerGrant::new(
                [PeerCapability::SessionsRead],
                crate::protocol::PostureCeiling::Ask,
            ),
        );
        {
            let mut remotes = redeemer.remotes.write().unwrap();
            let stored = remotes
                .iter_mut()
                .find(|r| r.remote.name == "workstation")
                .unwrap();
            stored.direct_ways = StoredDirectWays {
                tracked: true,
                listener_state: crate::StoredListenerState::Open,
                automatic_ips: vec![unproven_ip, recent_ip],
                configured_hostnames: vec![],
                manual_ips: vec![manual_ip],
                invite_only_hostnames: vec![],
                answered_direct: vec![recent_ip.direct_key()],
            };
        }

        let stored = redeemer.stored_remote("workstation").ok().unwrap();
        let secret = DiscoverySecret::from_bytes([0x51; 32]);
        let epoch = redeemer.identity_epoch();
        let seq = redeemer.next_discovery_update_seq();
        assert_eq!(
            redeemer.apply_staged_commit_discovery(
                &stored,
                epoch,
                seq,
                &EnrollmentResponse::commit(
                    "workstation".to_owned(),
                    PairingProtocol::CURRENT.version,
                    PeerGrant::new(
                        [PeerCapability::SessionsRead],
                        crate::protocol::PostureCeiling::Ask,
                    )
                    .into(),
                    Some(secret.clone()),
                ),
            ),
            DiscoveryApplyOutcome::Applied
        );

        let inst = DiscoveryInstance::for_announcement(
            &secret,
            &serving.fingerprint(),
            DiscoveryNonce::from_bytes([0x61; 16]),
        )
        .encode();
        let browse_gen = redeemer.lan_discovery_cache().browse_generation();
        assert_eq!(
            redeemer
                .ingest_lan_discovery(&ObservedLanService {
                    instance_name: inst,
                    tcp_port: 7199,
                    udp_port: None,
                    addresses: vec!["127.0.0.1".parse().unwrap()],
                    interface: lo,
                    ttl: tokio::time::Duration::from_secs(30),
                    browse_generation: browse_gen,
                })
                .admitted,
            1
        );

        // Active (Open): WSL preserved, recent_direct carries ONLY recent_ip,
        // lan_candidates carries the fresh match, unproven_direct carries manual_ip + unproven_ip!
        let open_input = redeemer.staged_dial_input_for(&stored);
        assert_eq!(open_input.wsl_ports, vec![4096]);
        assert_eq!(open_input.recent_direct.len(), 1);
        assert_eq!(open_input.recent_direct[0].key(), recent_ip.direct_key());
        assert_eq!(open_input.lan_candidates.len(), 1);
        assert_eq!(open_input.lan_candidates[0].ports.tcp.get(), 7199);
        assert_eq!(open_input.unproven_direct.len(), 2);
        assert!(
            open_input
                .unproven_direct
                .iter()
                .any(|w| w.key() == unproven_ip.direct_key())
        );
        assert!(
            open_input
                .unproven_direct
                .iter()
                .any(|w| w.key() == manual_ip.direct_key())
        );
        assert_eq!(open_input.relays, vec!["https://relay.example.com"]);

        // Suspended (Closed): BOTH recent_direct AND unproven_direct MUST be empty,
        // while fresh lan_candidates, WSL, and Relays remain eligible!
        let mut closed_stored = stored.clone();
        closed_stored.direct_ways.listener_state = crate::StoredListenerState::Closed;
        let closed_input = redeemer.staged_dial_input_for(&closed_stored);
        assert!(closed_input.recent_direct.is_empty());
        assert!(closed_input.unproven_direct.is_empty());
        assert_eq!(closed_input.lan_candidates.len(), 1);
        assert_eq!(closed_input.wsl_ports, vec![4096]);
        assert_eq!(closed_input.relays, vec!["https://relay.example.com"]);

        redeemer.shutdown().await;
    }

    #[tokio::test]
    async fn changed_pairing_update_offer_preserves_and_races_fresh_lan_candidates_ahead_of_unproven_ways()
     {
        use crate::discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret};

        struct DirectToRelayServer {
            relay_url: String,
            target: SocketAddr,
        }

        impl RelayWays for DirectToRelayServer {
            fn chosen(&self, address: &str) -> bool {
                address == self.relay_url
            }

            fn join(
                &self,
                _address: String,
                _server: Fingerprint,
                _wanted: crate::Wanted,
            ) -> futures_util::future::BoxFuture<'static, std::io::Result<Box<dyn crate::ByteStream>>>
            {
                let target = self.target;
                Box::pin(async move {
                    let stream = tokio::net::TcpStream::connect(target).await?;
                    Ok(Box::new(stream) as Box<dyn crate::ByteStream>)
                })
            }

            fn served_through(&self, relay: &str) -> Option<String> {
                (relay == self.relay_url).then(|| self.relay_url.clone())
            }
        }

        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let lo = loopback_discovery_interface();

        // Active relay server, fast LAN server, and an unproven blackholed saved IP.
        let relay_way = answering_at(&serving, |request| async move {
            let base = http::Response::builder().header(
                PAIRING_PROTOCOL_HEADER,
                PairingProtocol::CURRENT.header_value(),
            );
            if request.uri().path() == "/health" {
                return base
                    .status(StatusCode::OK)
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .body(Full::new(health_ok_json()))
                    .unwrap();
            }
            base.status(StatusCode::OK)
                .body(Full::new(Bytes::from_static(b"ok")))
                .unwrap()
        })
        .await;
        let Way::Direct(relay_target) = relay_way else {
            panic!("expected direct target");
        };

        let lan_way = answering_at(&serving, |request| async move {
            let base = http::Response::builder().header(
                PAIRING_PROTOCOL_HEADER,
                PairingProtocol::CURRENT.header_value(),
            );
            if request.uri().path() == "/health" {
                return base
                    .status(StatusCode::OK)
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .body(Full::new(health_ok_json()))
                    .unwrap();
            }
            base.status(StatusCode::NOT_FOUND)
                .body(Full::<Bytes>::default())
                .unwrap()
        })
        .await;
        let Way::Direct(lan_addr) = lan_way else {
            panic!("expected direct target");
        };

        // Unproven saved IP that accepts TCP and stalls forever before TLS!
        let stalled_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stalled_addr = stalled_listener.local_addr().unwrap();
        let stall_task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = stalled_listener.accept().await {
                held.push(stream);
            }
        });

        let relay_url = "https://relay.example.com".to_owned();
        let redeemer = holding(redeemer(&data), &serving, Way::Relay(relay_url.clone()));
        redeemer.reach_relays_through(Arc::new(DirectToRelayServer {
            relay_url: relay_url.clone(),
            target: relay_target,
        }));

        // Establish standing Relay connection.
        let _ = redeemer
            .ask_remote(
                "workstation",
                Request::get("/v1/sessions")
                    .body(Full::<Bytes>::default())
                    .unwrap(),
                None,
                1024,
            )
            .await
            .ok()
            .unwrap();

        let mut stored = redeemer.stored_remote("workstation").ok().unwrap();
        let client = redeemer.client_of("workstation").unwrap();
        let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();
        let secret = DiscoverySecret::from_bytes([0xA7; 32]);

        // First update installs the same secret (no direct ways yet).
        let init_update = PairingUpdate {
            direct: crate::DirectListenerOffer::Open {
                addresses: vec![],
                hostnames: vec![],
            },
            relays: vec![relay_url.clone()],
            offer: None,
            grant: PeerGrant::new(
                [PeerCapability::SessionsRead],
                crate::protocol::PostureCeiling::Ask,
            )
            .into(),
            discovery_secret: Some(secret.clone()),
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        };
        assert!(matches!(
            redeemer.apply_staged_pairing_update(
                &mut stored,
                &mut fence,
                &init_update,
                PairingProtocol::CURRENT.version
            ),
            PairingUpdateApplyOutcome::Applied { .. }
        ));

        // Cache a fresh LAN match for the remote!
        let inst = DiscoveryInstance::for_announcement(
            &secret,
            &serving.fingerprint(),
            DiscoveryNonce::from_bytes([0xB7; 16]),
        )
        .encode();
        let browse_gen = redeemer.lan_discovery_cache().browse_generation();
        assert_eq!(
            redeemer
                .ingest_lan_discovery(&ObservedLanService {
                    instance_name: inst.clone(),
                    tcp_port: lan_addr.port(),
                    udp_port: None,
                    addresses: vec![lan_addr.ip()],
                    interface: lo,
                    ttl: tokio::time::Duration::from_secs(60),
                    browse_generation: browse_gen,
                })
                .admitted,
            1
        );

        // Now a changed PairingUpdate arrives offering ONLY the unproven stalled IP
        // (with the same discovery_secret): the changed-offer retry MUST NOT drop
        // the cached fresh LAN candidate — it must race the LAN candidate ahead
        // of the unproven stalled IP and promote `standing_direct_lan`!
        let changed_update = PairingUpdate {
            direct: crate::DirectListenerOffer::Open {
                addresses: vec![
                    DirectIpOffer::from_socket_addr(
                        stalled_addr,
                        DirectAddressPolicy::ALLOWING_LOOPBACK,
                    )
                    .unwrap(),
                ],
                hostnames: vec![],
            },
            relays: vec![relay_url],
            offer: None,
            grant: PeerGrant::new(
                [PeerCapability::SessionsRead],
                crate::protocol::PostureCeiling::Ask,
            )
            .into(),
            discovery_secret: Some(secret),
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        };
        assert!(matches!(
            redeemer.apply_staged_pairing_update(
                &mut stored,
                &mut fence,
                &changed_update,
                PairingProtocol::CURRENT.version
            ),
            PairingUpdateApplyOutcome::Applied {
                direct_retry_triggered: true,
                ..
            }
        ));

        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(3);
        loop {
            if let Some((key, _)) = client.standing_lan_direct() {
                assert_eq!(key.tcp_socket_addr(), lan_addr);
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "changed-offer retry must preserve and race fresh LAN candidate ahead of unproven stalled IP"
            );
            tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
        }

        stall_task.abort();
        redeemer.shutdown().await;
    }

    #[tokio::test]
    async fn shared_per_remote_direct_attempt_budget_caps_concurrent_dials_at_four() {
        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();

        // Bind 8 stalling TCP listeners that accept connections and hold them
        // open without replying. With a 5 s per-attempt timeout, no attempt
        // times out before we sample steady-state saturation, eliminating any
        // server-side TCP EOF propagation race.
        let total_accepted = Arc::new(AtomicUsize::new(0));
        let mut addrs = Vec::new();
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            addrs.push(listener.local_addr().unwrap());
            let total_accepted = Arc::clone(&total_accepted);
            tasks.push(tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    total_accepted.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 64];
                        while let Ok(n) = tokio::io::AsyncReadExt::read(&mut stream, &mut buf).await
                        {
                            if n == 0 {
                                break;
                            }
                        }
                    });
                }
            }));
        }

        let redeemer = holding(redeemer(&data), &serving, Way::Direct(addrs[0]));
        let stored = redeemer.stored_remote("workstation").ok().unwrap();
        let client = redeemer.pairing_client(&stored).await.ok().unwrap();
        let shared_permits = client.direct_attempt_permits(crate::MAX_CONCURRENT_DIRECT_ATTEMPTS);
        assert!(
            Arc::ptr_eq(
                &shared_permits,
                &client.direct_attempt_permits(crate::MAX_CONCURRENT_DIRECT_ATTEMPTS)
            ),
            "per-remote callers must share the exact same semaphore instance"
        );

        let limits = DirectDialLimits {
            lookup_timeout: tokio::time::Duration::from_millis(100),
            max_addresses_per_name: 16,
            max_concurrent_direct_attempts: crate::MAX_CONCURRENT_DIRECT_ATTEMPTS,
            address_attempt_stagger: tokio::time::Duration::from_millis(2),
            direct_attempt_timeout: tokio::time::Duration::from_secs(5),
            ..DirectDialLimits::default()
        };
        let mut dialer = client.dialer.clone();
        dialer.handshake_timeout = tokio::time::Duration::from_secs(5);

        let make_input = |slice: &[SocketAddr]| crate::StagedDialInput {
            wsl_ports: vec![],
            recent_direct: vec![],
            lan_candidates: vec![],
            unproven_direct: slice
                .iter()
                .map(|&addr| {
                    StagedDirectWay::Ip(
                        crate::DirectIpEndpoint::new(
                            addr,
                            None,
                            IpProvenance::Automatic,
                            DirectAddressPolicy::ALLOWING_LOOPBACK,
                        )
                        .unwrap(),
                    )
                })
                .collect(),
            relays: vec![],
            allow_unchosen_relays: false,
        };

        let (tx1, rx1) = watch::channel(());
        let (tx2, rx2) = watch::channel(());
        let dial1 = tokio::spawn(crate::dial_staged_input_with_permits(
            make_input(&addrs[..4]),
            client.tls.clone(),
            dialer.clone(),
            Arc::new(OsHostResolver::default()),
            limits,
            crate::Wanted(rx1),
            Some(Arc::clone(&shared_permits)),
        ));
        let dial2 = tokio::spawn(crate::dial_staged_input_with_permits(
            make_input(&addrs[4..]),
            client.tls.clone(),
            dialer,
            Arc::new(OsHostResolver::default()),
            limits,
            crate::Wanted(rx2),
            Some(Arc::clone(&shared_permits)),
        ));

        // Wait until all 4 client-side permits are actively held and all 4
        // permitted sockets have connected.
        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(2);
        while shared_permits.available_permits() > 0
            || total_accepted.load(Ordering::SeqCst) < crate::MAX_CONCURRENT_DIRECT_ATTEMPTS
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "expected 4 concurrent direct attempts to saturate shared budget"
            );
            tokio::time::sleep(tokio::time::Duration::from_millis(2)).await;
        }

        // Wait well past the 2 ms stagger for the remaining 4 queued targets
        // (still far below the 5 s timeout so no permit is freed yet).
        tokio::time::sleep(tokio::time::Duration::from_millis(40)).await;
        let client_in_use =
            crate::MAX_CONCURRENT_DIRECT_ATTEMPTS - shared_permits.available_permits();
        assert_eq!(
            client_in_use,
            crate::MAX_CONCURRENT_DIRECT_ATTEMPTS,
            "all 4 client-side direct permits must be in use"
        );
        assert_eq!(
            total_accepted.load(Ordering::SeqCst),
            crate::MAX_CONCURRENT_DIRECT_ATTEMPTS,
            "shared per-remote budget must block the other 4 queued dials at 4 total connections"
        );

        // Cancel both simultaneous dials and assert all 4 permits are released.
        drop(tx1);
        drop(tx2);
        let (r1, r2) = tokio::join!(dial1, dial2);
        assert!(r1.unwrap().is_err() && r2.unwrap().is_err());
        assert_eq!(
            shared_permits.available_permits(),
            crate::MAX_CONCURRENT_DIRECT_ATTEMPTS,
            "cancelling both dials must release every direct attempt permit"
        );

        for task in tasks {
            task.abort();
        }
        redeemer.shutdown().await;
    }

    /// A Server's first word after a pairing confirms the ways the invite
    /// gave. What a check of them found still stands, and is expired only by
    /// ways that are not the ones it asked.
    #[tokio::test]
    async fn a_check_outlives_an_update_confirming_its_ways_and_not_one_changing_them() {
        let data = tempfile::tempdir().unwrap();
        let address: std::net::SocketAddr = "192.168.1.20:7791".parse().unwrap();
        let offer = |address| {
            DirectIpOffer::from_socket_addr(address, DirectAddressPolicy::default()).unwrap()
        };
        let redeemer = holding(
            redeemer(&data),
            &IdentityMaterial::fresh(),
            Way::Direct(address),
        );
        redeemer.remotes.write().unwrap()[0].direct_ways = StoredDirectWays {
            tracked: true,
            listener_state: crate::StoredListenerState::Unknown,
            automatic_ips: vec![],
            configured_hostnames: vec![],
            manual_ips: vec![offer(address)],
            invite_only_hostnames: vec![],
            answered_direct: vec![],
        };
        let mut stored = redeemer.stored_remote("workstation").ok().unwrap();
        let client = redeemer.pairing_client(&stored).await.ok().unwrap();
        let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();
        let mut tell = |direct| {
            let update = PairingUpdate {
                direct,
                relays: vec![],
                offer: None,
                grant: PeerGrant::new(
                    [PeerCapability::SessionsRead],
                    crate::protocol::PostureCeiling::Ask,
                )
                .into(),
                discovery_secret: None,
                transport_support: TransportSupport::empty(),
                network_sharing: None,
            };
            assert!(matches!(
                redeemer.apply_staged_pairing_update(
                    &mut stored,
                    &mut fence,
                    &update,
                    PairingProtocol::CURRENT.version
                ),
                PairingUpdateApplyOutcome::Applied { .. }
            ));
        };
        let checked = || {
            redeemer
                .connectivity_snapshot("workstation")
                .last_check_age_ms
                .is_some()
        };

        redeemer.note_explicit_check_completed("workstation");
        tell(crate::DirectListenerOffer::Open {
            addresses: vec![],
            hostnames: vec![],
        });
        assert!(checked(), "the same ways, now known to be open");

        tell(crate::DirectListenerOffer::Open {
            addresses: vec![offer("192.168.1.21:7791".parse().unwrap())],
            hostnames: vec![],
        });
        assert!(!checked(), "a way the check never asked");

        redeemer.note_explicit_check_completed("workstation");
        tell(crate::DirectListenerOffer::Closed);
        assert!(!checked(), "the ways the check asked are gone");
    }

    #[tokio::test]
    async fn suspended_lan_probe_coalesces_followup_pass_when_working_candidate_arrives_mid_probe()
    {
        use crate::discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret};

        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let lo = loopback_discovery_interface();

        // Candidate 1 stalls until the pass timeout expires.
        let stall_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stalled_addr = stall_listener.local_addr().unwrap();
        let stall_accepted = Arc::new(AtomicUsize::new(0));
        let stall_accepted_task = Arc::clone(&stall_accepted);
        let stall_task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = stall_listener.accept().await {
                stall_accepted_task.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    while let Ok(n) = tokio::io::AsyncReadExt::read(&mut stream, &mut buf).await {
                        if n == 0 {
                            break;
                        }
                    }
                });
            }
        });

        // Candidate 2 is the real pinned server answering /health.
        let working_way = answering_at(&serving, |request| async move {
            let base = http::Response::builder().header(
                PAIRING_PROTOCOL_HEADER,
                PairingProtocol::CURRENT.header_value(),
            );
            if request.uri().path() == "/health" {
                return base
                    .status(StatusCode::OK)
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .body(Full::new(health_ok_json()))
                    .unwrap();
            }
            base.status(StatusCode::NOT_FOUND)
                .body(Full::new(Bytes::new()))
                .unwrap()
        })
        .await;
        let Way::Direct(working_addr) = working_way else {
            panic!("expected direct LAN server");
        };

        let timings = RedeemerTimings {
            handshake_timeout: tokio::time::Duration::from_millis(160),
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            ..RedeemerTimings::default()
        };
        let dial_limits = DirectDialLimits {
            address_attempt_stagger: tokio::time::Duration::from_millis(5),
            direct_attempt_timeout: tokio::time::Duration::from_millis(120),
            ..DirectDialLimits::default()
        };

        let redeemer = holding(
            Redeemer::new(
                data.path(),
                PairingProtocol::CURRENT,
                Arc::new(GivenIdentity(IdentityMaterial::fresh())),
                timings,
            )
            .unwrap()
            .with_direct_proxies(crate::DirectProxies::given("", "*"))
            .with_direct_dial_limits(dial_limits),
            &serving,
            Way::Direct(stalled_addr),
        );

        let mut stored = redeemer.stored_remote("workstation").ok().unwrap();
        let client = redeemer.pairing_client(&stored).await.ok().unwrap();
        let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();
        let secret = DiscoverySecret::from_bytes([0x6E; 32]);
        let closed_update = PairingUpdate {
            direct: crate::DirectListenerOffer::Closed,
            relays: vec![],
            offer: None,
            grant: PeerGrant::new(
                [PeerCapability::SessionsRead],
                crate::protocol::PostureCeiling::Ask,
            )
            .into(),
            discovery_secret: Some(secret.clone()),
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        };
        assert!(matches!(
            redeemer.apply_staged_pairing_update(
                &mut stored,
                &mut fence,
                &closed_update,
                PairingProtocol::CURRENT.version
            ),
            PairingUpdateApplyOutcome::Applied { .. }
        ));

        // 1. Ingest ONLY candidate 1 (stalling) and start the suspended probe.
        let browse_gen = redeemer.lan_discovery_cache().browse_generation();
        let inst1 = DiscoveryInstance::for_announcement(
            &secret,
            &serving.fingerprint(),
            DiscoveryNonce::from_bytes([0xA1; 16]),
        )
        .encode();
        assert_eq!(
            redeemer
                .ingest_lan_discovery(&ObservedLanService {
                    instance_name: inst1,
                    tcp_port: stalled_addr.port(),
                    udp_port: None,
                    addresses: vec![stalled_addr.ip()],
                    interface: lo.clone(),
                    ttl: tokio::time::Duration::from_secs(30),
                    browse_generation: browse_gen,
                })
                .admitted,
            1
        );

        let probe_redeemer = redeemer.clone();
        let probe_task = tokio::spawn(async move {
            probe_redeemer
                .probe_suspended_remote_via_lan("workstation")
                .await
        });

        // Wait until Pass 1 has genuinely connected to stalled_addr.
        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(2);
        while stall_accepted.load(Ordering::SeqCst) == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "Pass 1 must dial candidate 1"
            );
            tokio::time::sleep(tokio::time::Duration::from_millis(2)).await;
        }

        // 2. While Pass 1 is in flight, ingest working candidate 2 and trigger
        //    a probe: must coalesce (AlreadyInFlight) instead of dropping the
        //    second candidate!
        let inst2 = DiscoveryInstance::for_announcement(
            &secret,
            &serving.fingerprint(),
            DiscoveryNonce::from_bytes([0xA2; 16]),
        )
        .encode();
        assert_eq!(
            redeemer
                .ingest_lan_discovery(&ObservedLanService {
                    instance_name: inst2,
                    tcp_port: working_addr.port(),
                    udp_port: None,
                    addresses: vec![working_addr.ip()],
                    interface: lo,
                    ttl: tokio::time::Duration::from_secs(30),
                    browse_generation: browse_gen,
                })
                .admitted,
            1
        );
        assert!(matches!(
            redeemer.probe_suspended_remote_via_lan("workstation").await,
            LanSuspendedProbeOutcome::AlreadyInFlight
        ));

        // 3. When Pass 1 times out, the coalesced follow-up pass must dial
        //    candidate 2, verify pinned PQ mTLS 1.3 + /health, and return Proved!
        let outcome = probe_task.await.unwrap();
        let LanSuspendedProbeOutcome::Proved {
            candidate, health, ..
        } = outcome
        else {
            panic!("expected coalesced follow-up pass to prove candidate 2");
        };
        assert_eq!(candidate.tcp_socket_addr(), working_addr);
        assert_eq!(health.protocol_version, PairingProtocol::CURRENT.version);
        assert!(
            redeemer
                .stored_remote("workstation")
                .ok()
                .unwrap()
                .direct_ways_suspended(),
            "saved ways must remain suspended until authenticated PairingUpdate confirms reopening"
        );
        assert!(
            redeemer
                .recovered_lan_clients
                .lock()
                .unwrap()
                .contains_key(&PairingKey::of(&stored))
        );

        // 4. An authenticated reopening PairingUpdate on the active stream
        //    releases the strong recovered_lan_clients entry cleanly.
        let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();
        let reopen_update = PairingUpdate {
            direct: crate::DirectListenerOffer::Open {
                addresses: vec![
                    DirectIpOffer::from_socket_addr(
                        working_addr,
                        DirectAddressPolicy::ALLOWING_LOOPBACK,
                    )
                    .unwrap(),
                ],
                hostnames: vec![],
            },
            relays: vec![],
            offer: None,
            grant: PeerGrant::new(
                [PeerCapability::SessionsRead],
                crate::protocol::PostureCeiling::Ask,
            )
            .into(),
            discovery_secret: Some(secret),
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        };
        assert!(matches!(
            redeemer.apply_staged_pairing_update(
                &mut stored,
                &mut fence,
                &reopen_update,
                PairingProtocol::CURRENT.version
            ),
            PairingUpdateApplyOutcome::Applied { .. }
        ));
        assert!(
            !redeemer
                .recovered_lan_clients
                .lock()
                .unwrap()
                .contains_key(&PairingKey::of(&stored)),
            "authenticated reopening must release recovered_lan_clients entry"
        );

        stall_task.abort();
        redeemer.shutdown().await;
    }

    /// ADR-0120 / #1175 / #1177: `recover_remote_on_lan_match` must recover a
    /// non-suspended relay-less `Unavailable` Remote via a fresh LAN match
    /// (marking it `Available`, installing the LAN carrier in memory only, and
    /// never persisting the LAN IP to `remotes.json`), while remaining `Idle`
    /// for an `Available` Remote.
    #[tokio::test]
    async fn recover_remote_on_lan_match_recovers_unreachable_relayless_remote_without_probing_idle_available_remote()
     {
        use std::net::Ipv4Addr;
        use std::sync::atomic::AtomicUsize;

        use crate::{
            DirectAddressPolicy, ObservedLanService,
            discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret},
            lan_discovery::{DiscoveryInterface, IpPrefix},
        };

        let data = tempfile::tempdir().unwrap();
        let serving = IdentityMaterial::fresh();
        let health_hits = Arc::new(AtomicUsize::new(0));
        let hits_for_server = Arc::clone(&health_hits);
        let working_way = answering_at(&serving, move |request| {
            let hits = Arc::clone(&hits_for_server);
            async move {
                let base = http::Response::builder().header(
                    PAIRING_PROTOCOL_HEADER,
                    PairingProtocol::CURRENT.header_value(),
                );
                if request.uri().path() == "/health" {
                    hits.fetch_add(1, Ordering::SeqCst);
                    return base
                        .status(StatusCode::OK)
                        .header(http::header::CONTENT_TYPE, "application/json")
                        .body(Full::new(health_ok_json()))
                        .unwrap();
                }
                base.status(StatusCode::NOT_FOUND)
                    .body(Full::new(Bytes::new()))
                    .unwrap()
            }
        })
        .await;
        let Way::Direct(working_addr) = working_way else {
            panic!("expected direct LAN server");
        };

        let dead_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_addr = dead_listener.local_addr().unwrap();
        drop(dead_listener);

        let timings = RedeemerTimings {
            handshake_timeout: tokio::time::Duration::from_millis(200),
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            ..RedeemerTimings::default()
        };
        let redeemer = holding(
            Redeemer::new(
                data.path(),
                PairingProtocol::CURRENT,
                Arc::new(GivenIdentity(IdentityMaterial::fresh())),
                timings,
            )
            .unwrap()
            .with_direct_proxies(crate::DirectProxies::given("", "*")),
            &serving,
            Way::Direct(dead_addr),
        );

        let stored = redeemer.stored_remote("workstation").ok().unwrap();
        let secret = DiscoverySecret::from_bytes([0x4B; 32]);
        let seq = redeemer.next_discovery_update_seq();
        let commit = EnrollmentResponse::commit(
            "workstation".to_owned(),
            PairingProtocol::CURRENT.version,
            PeerGrant::new(
                [PeerCapability::SessionsRead],
                crate::protocol::PostureCeiling::Ask,
            )
            .into(),
            Some(secret.clone()),
        );
        redeemer.apply_staged_commit_discovery(&stored, redeemer.identity_epoch(), seq, &commit);

        let browse_gen = redeemer.lan_discovery_cache().browse_generation();
        let inst = DiscoveryInstance::for_announcement(
            &secret,
            &serving.fingerprint(),
            DiscoveryNonce::from_bytes([0x99; 16]),
        );
        let iface = DiscoveryInterface {
            index: 1,
            name: "lo0".to_owned(),
            on_link_prefixes: vec![IpPrefix::v4(Ipv4Addr::LOCALHOST, 8).unwrap()],
        };
        let ingest = redeemer.ingest_lan_discovery(&ObservedLanService {
            instance_name: inst.encode(),
            tcp_port: working_addr.port(),
            udp_port: None,
            addresses: vec![working_addr.ip()],
            interface: iface,
            ttl: tokio::time::Duration::from_secs(120),
            browse_generation: browse_gen,
        });
        assert_eq!(ingest.admitted, 1);

        // 1. While the Remote is Available (idle), recover_remote_on_lan_match
        //    must NOT probe it.
        assert!(matches!(
            redeemer.recover_remote_on_lan_match("workstation").await,
            LanRecoveryDispatch::Idle
        ));
        assert_eq!(health_hits.load(Ordering::SeqCst), 0);

        // 2. Mark the relay-less Remote Unavailable and verify fresh LAN recovery.
        redeemer.record_remote_state(
            &stored,
            RemoteStatus::Unavailable,
            None,
            None,
            redeemer.observations.fetch_add(1, Ordering::AcqRel) + 1,
        );
        redeemer
            .pairing_client(&stored)
            .await
            .ok()
            .unwrap()
            .clear_standing_lan();

        match redeemer.recover_remote_on_lan_match("workstation").await {
            LanRecoveryDispatch::Probed {
                mode: LanProbeMode::Unreachable,
                outcome: LanSuspendedProbeOutcome::Proved { candidate, .. },
            } => {
                assert_eq!(candidate.tcp_socket_addr(), working_addr);
            }
            other => panic!("expected Probed(Unreachable, Proved), got {other:?}"),
        }
        assert!(health_hits.load(Ordering::SeqCst) >= 1);
        assert_eq!(
            redeemer
                .stored_remote("workstation")
                .ok()
                .unwrap()
                .remote
                .status,
            RemoteStatus::Available
        );
        let persisted = std::fs::read_to_string(data.path().join(REMOTES_FILE)).unwrap();
        assert!(
            !persisted.contains(&working_addr.port().to_string()),
            "ephemeral LAN recovery endpoint must never persist to remotes.json: {persisted}"
        );

        redeemer.shutdown().await;
    }

    #[tokio::test]
    async fn connection_upgraded_hook_rejects_stale_or_disallowed_winner_before_install() {
        let data = tempfile::tempdir().unwrap();
        let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
        let timings = RedeemerTimings {
            handshake_timeout: tokio::time::Duration::from_secs(2),
            direct_address_policy: policy,
            ..RedeemerTimings::default()
        };
        let redeemer = Redeemer::new(
            data.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(IdentityMaterial::fresh())),
            timings,
        )
        .unwrap()
        .with_direct_proxies(crate::DirectProxies::given("", "*"));
        let serving = IdentityMaterial::fresh();
        let server_pin = serving.fingerprint();

        let Way::Direct(direct_addr) = answering_at(&serving, |request| async move {
            let base = http::Response::builder().header(
                PAIRING_PROTOCOL_HEADER,
                PairingProtocol::CURRENT.header_value(),
            );
            if request.uri().path() == "/health" {
                return base
                    .status(StatusCode::OK)
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .body(Full::new(health_ok_json()))
                    .unwrap();
            }
            base.status(StatusCode::NOT_FOUND)
                .body(Full::new(Bytes::new()))
                .unwrap()
        })
        .await
        else {
            panic!("expected direct server");
        };

        let relay_way = Way::Relay("https://relay.example.com".to_owned());
        let direct_ep =
            crate::DirectIpEndpoint::new(direct_addr, None, IpProvenance::Automatic, policy)
                .unwrap();
        let direct_offer = DirectIpOffer::from_socket_addr(direct_addr, policy).unwrap();
        let stored = StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "workstation".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Direct(direct_addr), relay_way.clone()],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: Some(vec![PeerCapability::SessionsRead]),
                posture_ceiling: Some(crate::protocol::PostureCeiling::Ask),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays {
                tracked: true,
                listener_state: crate::StoredListenerState::Open,
                automatic_ips: vec![direct_offer],
                ..StoredDirectWays::default()
            },
        };
        redeemer.remotes.write().unwrap().push(stored.clone());

        let client = redeemer.pairing_client(&stored).await.ok().unwrap();
        // Register a live managed pairing feed slot so we can verify rejected
        // winners never fence the active feed.
        let (feed_gen, feed_cancel) = client.try_claim_pairing_feed().expect("claim managed feed");
        let conn_epochs = redeemer
            .subscribe_connection_changes("workstation")
            .expect("epoch channel");
        assert_eq!(*conn_epochs.borrow(), 0);

        let dial_proven_winner = |client: &Arc<PairingHttpClient>| {
            let input = crate::StagedDialInput::from_staged_ways_and_lan(
                &[StagedWay::Direct(StagedDirectWay::Ip(direct_ep))],
                Vec::new(),
            );
            let tls = client.tls.clone();
            let dialer = client.dialer.clone();
            let resolver = Arc::clone(&redeemer.host_resolver);
            let limits = redeemer.direct_dial_limits;
            let wanted = crate::Wanted(client.interest.subscribe());
            let protocol = Some(redeemer.protocol);
            let observations = Arc::clone(&client.observations);
            async move {
                crate::client::dial_and_verify_staged(
                    input,
                    tls,
                    dialer,
                    resolver,
                    limits,
                    wanted,
                    None,
                    protocol,
                    &observations,
                )
                .await
                .winner
                .expect("proven direct winner")
            }
        };

        // 1. Stale `network_generation`: winner dropped via `give_up()`, not installed, feed un-fenced.
        let hook_net = redeemer.connection_upgraded_hook(&stored);
        let winner_net = dial_proven_winner(&client).await;
        redeemer.note_network_change();
        assert!(
            hook_net(&client, winner_net).is_none(),
            "stale network_generation must reject winner before install"
        );
        assert!(client.over(&Way::Direct(direct_addr)).standing().is_none());
        assert_eq!(*conn_epochs.borrow(), 0);
        assert!(client.is_pairing_feed_current(feed_gen));
        assert!(feed_cancel.has_changed().is_ok());

        // 2. Stale `identity_epoch`: winner dropped via `give_up()`, not installed, feed un-fenced.
        let hook_id = redeemer.connection_upgraded_hook(&stored);
        let winner_id = dial_proven_winner(&client).await;
        redeemer.identity_epoch.fetch_add(1, Ordering::AcqRel);
        assert!(
            hook_id(&client, winner_id).is_none(),
            "stale identity_epoch must reject winner before install"
        );
        assert!(client.over(&Way::Direct(direct_addr)).standing().is_none());
        assert_eq!(*conn_epochs.borrow(), 0);
        assert!(client.is_pairing_feed_current(feed_gen));

        // 3. Way withdrawal (`stored_allows_way` fails): winner dropped via `give_up()`, not installed.
        let hook_withdrawn = redeemer.connection_upgraded_hook(&stored);
        let winner_withdrawn = dial_proven_winner(&client).await;
        {
            let mut remotes = redeemer.remotes.write().unwrap();
            remotes[0].remote.ways = vec![relay_way.clone()];
            remotes[0].direct_ways.automatic_ips.clear();
        }
        assert!(
            hook_withdrawn(&client, winner_withdrawn).is_none(),
            "withdrawn direct way must reject winner before install"
        );
        assert!(client.over(&Way::Direct(direct_addr)).standing().is_none());
        assert_eq!(*conn_epochs.borrow(), 0);
        assert!(client.is_pairing_feed_current(feed_gen));

        // 4. `Closed` listener (`direct_ways_suspended`): winner dropped via `give_up()`, not installed.
        {
            let mut remotes = redeemer.remotes.write().unwrap();
            remotes[0].remote.ways = vec![Way::Direct(direct_addr), relay_way];
            remotes[0].direct_ways.automatic_ips = vec![direct_offer];
            remotes[0].direct_ways.listener_state = crate::StoredListenerState::Open;
        }
        let hook_closed = redeemer.connection_upgraded_hook(&stored);
        let winner_closed = dial_proven_winner(&client).await;
        {
            let mut remotes = redeemer.remotes.write().unwrap();
            remotes[0].direct_ways.listener_state = crate::StoredListenerState::Closed;
        }
        assert!(
            hook_closed(&client, winner_closed).is_none(),
            "Closed listener must reject winner before install"
        );
        assert!(client.over(&Way::Direct(direct_addr)).standing().is_none());
        assert_eq!(*conn_epochs.borrow(), 0);
        assert!(client.is_pairing_feed_current(feed_gen));

        redeemer.shutdown().await;
    }

    #[tokio::test]
    async fn wake_and_roam_invalidate_checks_keep_pairings_and_passive_observation_releases_standby()
     {
        let data = tempfile::tempdir().unwrap();
        let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
        let timings = RedeemerTimings {
            handshake_timeout: tokio::time::Duration::from_secs(2),
            direct_address_policy: policy,
            ..RedeemerTimings::default()
        };
        let redeemer = Redeemer::new(
            data.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(IdentityMaterial::fresh())),
            timings,
        )
        .unwrap();
        struct StandbyRelayWays;
        impl RelayWays for StandbyRelayWays {
            fn served_through(&self, _relay: &str) -> Option<String> {
                None
            }

            fn chosen(&self, _relay: &str) -> bool {
                true
            }

            fn join(
                &self,
                _relay: String,
                _server: Fingerprint,
                _wanted: crate::Wanted,
            ) -> crate::RelayJoin {
                Box::pin(async { Err(std::io::Error::other("unused in passive test")) })
            }
        }
        redeemer.reach_relays_through(Arc::new(StandbyRelayWays));
        let serving = IdentityMaterial::fresh();
        let server_pin = serving.fingerprint();
        let stored = StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            generation: 1,
            direct_ways: Default::default(),
            answered: Vec::new(),
            offer: None,
            uncommitted: false,
        };
        redeemer.remotes.write().unwrap().push(stored);

        // Record check evidence and subscribe to passive connectivity changes.
        let mut changes = redeemer.connectivity_changes();
        let _ = *changes.borrow_and_update();
        redeemer.note_explicit_check_completed("studio");
        assert!(
            redeemer
                .connectivity_snapshot("studio")
                .last_check_age_ms
                .is_some(),
            "check evidence must be recorded"
        );

        // 1. System wake invalidates check results and fires connectivity_changes while keeping saved pairing.
        let _ = redeemer.note_system_wake();
        assert!(changes.has_changed().unwrap_or(false));
        let _ = *changes.borrow_and_update();
        assert_eq!(redeemer.list_remotes().len(), 1);
        assert_eq!(
            redeemer.connectivity_snapshot("studio").last_check_age_ms,
            None,
            "wake must invalidate check evidence"
        );

        // 2. Partial interface change (e.g. Wi-Fi dropped while Ethernet stays up)
        //    also invalidates check results and active client backup readiness while
        //    keeping saved pairings.
        redeemer.note_explicit_check_completed("studio");
        let _ = *changes.borrow_and_update();
        let _ = redeemer.note_partial_interface_change();
        assert!(changes.has_changed().unwrap_or(false));
        assert_eq!(redeemer.list_remotes().len(), 1);
        assert_eq!(
            redeemer.connectivity_snapshot("studio").last_check_age_ms,
            None,
            "partial interface change must invalidate check evidence"
        );

        // 3. Full network roam also invalidates check results and fires connectivity_changes while keeping saved pairing.
        redeemer.note_explicit_check_completed("studio");
        assert!(
            redeemer
                .connectivity_snapshot("studio")
                .last_check_age_ms
                .is_some()
        );
        let _ = *changes.borrow_and_update();
        let _ = redeemer.note_network_change();
        assert!(changes.has_changed().unwrap_or(false));
        assert_eq!(redeemer.list_remotes().len(), 1);
        assert_eq!(
            redeemer.connectivity_snapshot("studio").last_check_age_ms,
            None,
            "roam must invalidate check evidence"
        );

        // 4. Closing the last active session viewer releases viewing-dependent standby
        //    demand on the live carrier EVEN WHILE passive connectivity observation
        //    (`connectivity_changes()` + `live_outgoing_connections()`) stays open.
        struct RecordingDemandCarrier {
            demands: std::sync::Mutex<Vec<crate::PacketDemand>>,
        }
        impl crate::CustomCarrier for RecordingDemandCarrier {
            fn send(
                &self,
                _request: http::Request<crate::RequestBody>,
            ) -> futures_util::future::BoxFuture<
                'static,
                std::result::Result<http::Response<crate::BoxAnswerBody>, crate::CustomUnanswered>,
            > {
                Box::pin(async {
                    Err(crate::CustomUnanswered {
                        delivered: false,
                        stale: false,
                    })
                })
            }
            fn is_closed(&self) -> bool {
                false
            }
            fn give_up(&self) {}
            fn set_packet_demand(&self, demand: crate::PacketDemand) {
                self.demands.lock().unwrap().push(demand);
            }
            fn kind(&self) -> crate::CarrierKind {
                crate::CarrierKind::Http3DirectQuic
            }
        }
        let stored_clone = redeemer
            .stored_remote("studio")
            .ok()
            .expect("stored remote studio");
        let client = redeemer
            .staged_pairing_client(&stored_clone)
            .await
            .ok()
            .expect("staged pairing client");
        let recorder = Arc::new(RecordingDemandCarrier {
            demands: std::sync::Mutex::new(Vec::new()),
        });
        let relay_way = Way::Relay("https://relay.example.com".to_owned());
        client
            .over(&relay_way)
            .install_standing(crate::Carrier::from_custom(
                recorder.clone(),
                AuthenticatedServerConnection::for_test(serving.identity().clone()),
            ));
        let origin = server_pin.to_hex();

        // Active session viewing requests Proactive standby.
        redeemer.update_phone_demand("studio", &origin, crate::PhonePacketDemand::Viewing);
        assert_eq!(
            recorder.demands.lock().unwrap().last().map(|d| d.standby),
            Some(crate::RelayStandby::Proactive),
            "active session viewing must request Proactive standby"
        );

        // Read passive observations while `changes` (SSE map viewer) remains subscribed.
        assert_eq!(redeemer.live_outgoing_connections().len(), 1);
        let _ = redeemer.all_connectivity_snapshots();

        // Closing the last active session (Viewing -> Listing) must immediately release
        // viewing-dependent standby to Disabled even while the map viewer stays open.
        redeemer.update_phone_demand("studio", &origin, crate::PhonePacketDemand::Listing);
        assert_eq!(
            recorder.demands.lock().unwrap().last().map(|d| d.standby),
            Some(crate::RelayStandby::Disabled),
            "closing the last active session must release viewing-dependent standby even while map observations stay open"
        );

        // Likewise, dropping the local app stream guard releases upgrade demand to false
        // and standby to Disabled while the map viewer stays subscribed.
        let (_logins_tx, logins_rx) = tokio::sync::watch::channel(shaman_protocol::RelayListing {
            instance: uuid::Uuid::new_v4(),
            revision: 0,
            relays: Vec::new(),
        });
        let app_guard = redeemer.open_app(logins_rx);
        assert_eq!(
            recorder.demands.lock().unwrap().last().map(|d| d.upgrades),
            Some(true)
        );
        drop(app_guard);
        let after_drop = recorder.demands.lock().unwrap().last().cloned().unwrap();
        assert!(!after_drop.upgrades);
        assert_eq!(after_drop.standby, crate::RelayStandby::Disabled);
        assert_eq!(redeemer.live_outgoing_connections().len(), 1);

        redeemer.shutdown().await;
    }
}
