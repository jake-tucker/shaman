//! Live Phase 1 authenticated `PairingUpdate` stream contract, validation,
//! 64 KiB NDJSON framing, and persistent `remotes.json` direct-way provenance
//! model (Spec #1168, ADR-0119, ADR-0120, #507, #1177).

use std::{
    collections::{BTreeSet, HashSet},
    fmt,
    net::{IpAddr, SocketAddr},
    num::NonZeroU16,
};

use bytes::Bytes;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use shaman_protocol::{MAX_TOLD_RELAY_LEN, MAX_TOLD_RELAYS, StatedGrant, Way};

use crate::{
    DirectAddressPolicy, DirectEndpointKey, DirectHostname, DirectHostnameEndpoint,
    DirectIpEndpoint, DirectPorts, HostnameKey, HostnameProvenance, IpEndpointKey, IpProvenance,
    MAX_DIRECT_ADDRESSES, MAX_DIRECT_HOSTNAMES, StagedDirectWay, StagedWay, ToldOffer,
    canonical_relay,
    discovery::{DiscoverySecret, opt_secret_base64url},
};

/// Authenticated NDJSON route delivering complete [`PairingUpdate`] snapshots
/// to every enrolled peer, including paused and relay-only peers (ADR-0119,
/// ADR-0120, #1177).
pub const PAIRING_UPDATES_PATH: &str = "/v1/pairing/updates";

/// Authenticated pairing control route where an enrolled Peer (including a
/// paused Peer or thin client) communicates its per-directed-pairing network
/// sharing choice and acknowledges the Serving Server's latest sharing choice
/// (Spec #1276 Phase 3, #1291).
pub const PAIRING_NETWORK_SHARING_PATH: &str = "/v1/pairing/network-sharing";

/// Hard upper bound on a single serialized `PairingUpdate` NDJSON line,
/// including its terminating `\n` (Spec #1168, ADR-0119: 64 KiB).
pub const MAX_PAIRING_UPDATE_LINE_BYTES: usize = 64 * 1024;

/// A transport feature independently advertised on `PairingUpdate` and
/// `PairingHealth` (separate from grants; Spec #1168, ADR-0121).
///
/// Phase 2 advertises only [`Self::DirectH3`] when direct HTTP/3 over UDP is
/// open and enabled; unavailable relay packet/UDP features are never
/// advertised. Unknown entries from newer builds are skipped on
/// deserialization rather than failing the update.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportFeature {
    /// Direct HTTP/3 over QUIC v1 on the Serving Server's opened direct UDP
    /// listener (Spec #1168 Phase 2, ADR-0121, #1190).
    DirectH3,
    /// Simultaneous direct UDP probes over an enrolled pairing (ADR-0122).
    DirectProbes,
    /// Synthetic transport feature available only in tests / test-support so
    /// tests can exercise non-empty transport support propagation, independent
    /// diff emission, and separation from grants.
    #[cfg(any(test, feature = "test-support"))]
    SyntheticTestTransport,
    /// Feature advertised by a newer Shaman build, skipped when building
    /// [`TransportSupport`].
    #[serde(other)]
    Unknown,
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for TransportFeature {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "TransportFeature".into()
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        // Deterministic wire schema independent of test-only synthetic variants:
        // Phase 2 advertises `direct_h3` when direct QUIC is available, and
        // unknown future feature names are tolerated and skipped by readers.
        serde_json::json!({
            "type": "string",
            "enum": ["direct_h3", "direct_probes", "unknown"],
            "x-unknown-kinds": "tolerated"
        })
        .try_into()
        .expect("TransportFeature schema is a valid JSON Schema object")
    }
}

/// Default-empty set of supported transport features, independent of grants
/// (Spec #1168).
///
/// Unknown entries in JSON arrays are silently skipped on deserialization so
/// Phase 1 readers tolerate Phase 2+ servers without breaking ordinary ways or
/// inferring permissions.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TransportSupport {
    features: BTreeSet<TransportFeature>,
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for TransportSupport {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "TransportSupport".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        <Vec<TransportFeature> as schemars::JsonSchema>::json_schema(generator)
    }
}

impl TransportSupport {
    /// An empty transport feature set (always emitted in Phase 1 production).
    pub const fn empty() -> Self {
        Self {
            features: BTreeSet::new(),
        }
    }

    /// Constructs a transport feature set from an iterator, discarding
    /// [`TransportFeature::Unknown`].
    pub fn from_features(features: impl IntoIterator<Item = TransportFeature>) -> Self {
        let features = features
            .into_iter()
            .filter(|feature| !matches!(feature, TransportFeature::Unknown))
            .collect();
        Self { features }
    }

    /// Whether no known optional transport features are advertised.
    pub fn is_empty(&self) -> bool {
        self.features.is_empty()
    }

    /// Number of known advertised transport features.
    pub fn len(&self) -> usize {
        self.features.len()
    }

    /// Whether `feature` is advertised (never true for `Unknown`).
    pub fn contains(&self, feature: TransportFeature) -> bool {
        !matches!(feature, TransportFeature::Unknown) && self.features.contains(&feature)
    }

    /// Iterates known advertised transport features in canonical sorted order.
    pub fn iter(&self) -> impl Iterator<Item = TransportFeature> + '_ {
        self.features.iter().copied()
    }
}

impl Serialize for TransportSupport {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let ordered: Vec<TransportFeature> = self.features.iter().copied().collect();
        ordered.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for TransportSupport {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Vec::<TransportFeature>::deserialize(deserializer)?;
        Ok(Self::from_features(raw))
    }
}

/// One automatic or manual direct IP endpoint carried in a `PairingUpdate` or
/// persisted in `remotes.json`.
///
/// Carries an IP address (normalized to canonical IPv4 when mapped) and
/// [`DirectPorts`] (`tcp` required nonzero, `udp` optional and omitted in
/// Phase 1).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DirectIpOffer {
    pub ip: IpAddr,
    #[serde(flatten)]
    pub ports: DirectPorts,
}

impl DirectIpOffer {
    /// Constructs a TCP-only IP offer from a socket address under `policy`.
    pub fn from_socket_addr(
        address: SocketAddr,
        policy: DirectAddressPolicy,
    ) -> Result<Self, crate::DirectAddressRejection> {
        let normalized = policy.normalize_socket_addr(address)?;
        let tcp =
            NonZeroU16::new(normalized.port()).ok_or(crate::DirectAddressRejection::ZeroPort)?;
        Ok(Self {
            ip: normalized.ip(),
            ports: DirectPorts::tcp_only(tcp),
        })
    }

    /// Constructs an IP offer from explicit IP and ports under `policy`.
    pub fn with_ports(
        ip: IpAddr,
        ports: DirectPorts,
        policy: DirectAddressPolicy,
    ) -> Result<Self, crate::DirectAddressRejection> {
        let raw = IpEndpointKey::new(ip, ports).tcp_socket_addr();
        let normalized = policy.normalize_socket_addr(raw)?;
        Ok(Self {
            ip: normalized.ip(),
            ports,
        })
    }

    /// Canonical deduplication key (`canonical_ip`, `ports`).
    pub fn key(&self) -> IpEndpointKey {
        IpEndpointKey::new(self.ip, self.ports)
    }

    /// Unified canonical direct-endpoint key.
    pub fn direct_key(&self) -> DirectEndpointKey {
        DirectEndpointKey::Ip(self.key())
    }

    /// TCP socket address for dialing.
    pub fn tcp_socket_addr(&self) -> SocketAddr {
        self.key().tcp_socket_addr()
    }

    /// Projects this offer into a [`DirectIpEndpoint`] with `provenance`.
    pub fn into_endpoint(self, provenance: IpProvenance) -> DirectIpEndpoint {
        DirectIpEndpoint {
            ip: self.ip.to_canonical(),
            ports: self.ports,
            provenance,
        }
    }

    /// Normalizes mapped IPv4 and checks eligibility under `policy`.
    pub fn normalize(
        self,
        policy: DirectAddressPolicy,
    ) -> Result<Self, crate::DirectAddressRejection> {
        Self::with_ports(self.ip, self.ports, policy)
    }
}

/// One configured or invite-only direct hostname endpoint carried in a
/// `PairingUpdate` or persisted in `remotes.json`.
///
/// Preserves the original user display spelling on `host` while comparing by
/// canonical UTS #46 ASCII form (preserving trailing `.`) plus effective ports.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DirectHostnameOffer {
    pub host: DirectHostname,
    #[serde(flatten)]
    pub ports: DirectPorts,
}

impl DirectHostnameOffer {
    pub fn new(host: DirectHostname, ports: DirectPorts) -> Self {
        Self { host, ports }
    }

    /// Canonical deduplication key (`canonical_ascii`, `ports`).
    pub fn key(&self) -> HostnameKey {
        HostnameKey::new(&self.host, self.ports)
    }

    /// Unified canonical direct-endpoint key.
    pub fn direct_key(&self) -> DirectEndpointKey {
        DirectEndpointKey::Hostname(self.key())
    }

    /// Projects this offer into a [`DirectHostnameEndpoint`] with `provenance`.
    pub fn into_endpoint(
        self,
        provenance: HostnameProvenance,
        follows_listener: bool,
    ) -> DirectHostnameEndpoint {
        DirectHostnameEndpoint {
            host: self.host,
            ports: self.ports,
            provenance,
            follows_listener,
        }
    }
}

/// Direct network listener state and offers carried in every `PairingUpdate`
/// (Spec #1168, ADR-0119).
///
/// Explicitly distinguishes:
/// - [`Self::Closed`]: listener off/failed — suspends all network direct ways
///   on the peer, including manual/invite-only direct ways.
/// - [`Self::OpenUnavailable`]: listener open, but no authoritative automatic
///   IP scan is available (initial scan error/overflow or line-size overflow) —
///   peers MUST NOT withdraw earlier automatic IPs, while configured hostnames
///   (when `Some`) are still updated independently and manual direct ways are
///   active.
/// - [`Self::Open`]: listener open with an authoritative automatic IP list
///   (possibly empty, which explicitly withdraws automatic IPs) and
///   authoritative configured hostnames.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DirectListenerOffer {
    #[default]
    Closed,
    OpenUnavailable {
        /// Configured persistent hostnames materialized against the open
        /// listener, independent of the automatic IP scan.
        ///
        /// Required on `OpenUnavailable` (omission is rejected): `Some(list)`
        /// is authoritative (even when empty), while explicit `null` (`None`)
        /// is emitted only when even configured hostnames could not fit within
        /// the 64 KiB line limit without truncation, signalling peers to keep
        /// previously learned configured hostnames rather than falsely
        /// withdrawing them.
        #[serde(deserialize_with = "deserialize_required_optional_hostnames")]
        hostnames: Option<Vec<DirectHostnameOffer>>,
    },
    Open {
        /// Authoritative sorted, deduplicated automatic IP endpoints (0..=64).
        /// Required on `Open` (omission is rejected so a malformed payload
        /// cannot silently withdraw automatic IPs); an explicit empty list
        /// withdraws previously learned automatic IPs.
        addresses: Vec<DirectIpOffer>,
        /// Authoritative configured persistent hostnames (0..=16).
        /// Required on `Open` (omission is rejected so a malformed payload
        /// cannot silently withdraw configured hostnames); an explicit empty
        /// list withdraws previously learned configured hostnames.
        hostnames: Vec<DirectHostnameOffer>,
    },
    /// A listener state kind this build does not know, from a side newer than
    /// it. Preserves previously learned direct ways without suspending or
    /// withdrawing them.
    #[serde(other)]
    Unknown,
}

/// Deserializes an `Option<Vec<DirectHostnameOffer>>` while requiring the field
/// key to be explicitly present in JSON (`[...]` or `null`) rather than
/// accepting a missing field.
fn deserialize_required_optional_hostnames<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<DirectHostnameOffer>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<Vec<DirectHostnameOffer>>::deserialize(deserializer)
}

impl DirectListenerOffer {
    /// Whether the network listener is reported closed.
    pub const fn is_closed(&self) -> bool {
        matches!(self, Self::Closed)
    }

    /// Configured hostnames carried by this offer, when authoritatively present.
    pub fn configured_hostnames(&self) -> Option<&[DirectHostnameOffer]> {
        match self {
            Self::Closed => Some(&[]),
            Self::OpenUnavailable { hostnames } => hostnames.as_deref(),
            Self::Open { hostnames, .. } => Some(hostnames.as_slice()),
            Self::Unknown => None,
        }
    }

    /// Authoritative automatic IP endpoints, or `None` when closed,
    /// unavailable, or of an unknown newer state.
    pub fn authoritative_addresses(&self) -> Option<&[DirectIpOffer]> {
        match self {
            Self::Open { addresses, .. } => Some(addresses.as_slice()),
            Self::Closed | Self::OpenUnavailable { .. } | Self::Unknown => None,
        }
    }
}

/// Per-directed-pairing network sharing state advertised by the Serving Server
/// on `GET /v1/pairing/updates` (Spec #1276 Phase 3, #1291).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PairingNetworkSharing {
    /// Serving Server's current local choice for disclosing this directed
    /// pairing.
    pub serving_share: bool,
    /// Serving Server's monotonic sequence number for [`Self::serving_share`].
    pub serving_seq: u64,
    /// Highest `peer_seq` from the calling Peer that the Serving Server has
    /// durably persisted.
    pub ack_peer_seq: u64,
    /// Whether the Serving Server has received at least one explicit sharing
    /// choice report from this Peer for the current pairing lifetime.
    #[serde(default)]
    pub peer_choice_known: bool,
}

impl PairingNetworkSharing {
    /// Projects a Serving Server's persisted [`shaman_protocol::NetworkSharingState`]
    /// into the wire snapshot carried on `GET /v1/pairing/updates`.
    pub fn from_serving_state(state: &shaman_protocol::NetworkSharingState) -> Self {
        Self {
            serving_share: state.local_share,
            serving_seq: state.local_seq,
            ack_peer_seq: state.remote_seq,
            peer_choice_known: state.remote_share.is_some(),
        }
    }
}

/// Request body for `POST /v1/pairing/network-sharing` (Spec #1276 Phase 3,
/// #1291).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NetworkSharingSyncRequest {
    /// Peer's current local choice for disclosing this directed pairing.
    pub peer_share: bool,
    /// Peer's monotonic sequence number for [`Self::peer_share`].
    pub peer_seq: u64,
    /// Highest `serving_seq` from the Serving Server that this Peer has
    /// durably persisted (`0` if none yet).
    #[serde(default)]
    pub ack_serving_seq: u64,
}

/// Answer body for `POST /v1/pairing/network-sharing` (Spec #1276 Phase 3,
/// #1291).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NetworkSharingSyncResponse {
    /// Serving Server's current local choice for disclosing this directed
    /// pairing.
    pub serving_share: bool,
    /// Serving Server's monotonic sequence number for [`Self::serving_share`].
    pub serving_seq: u64,
    /// Highest `peer_seq` from the calling Peer that the Serving Server has
    /// durably persisted.
    pub ack_peer_seq: u64,
}

impl NetworkSharingSyncResponse {
    /// Projects a Serving Server's persisted [`shaman_protocol::NetworkSharingState`]
    /// into the answer body of `POST /v1/pairing/network-sharing`.
    pub fn from_serving_state(state: &shaman_protocol::NetworkSharingState) -> Self {
        Self {
            serving_share: state.local_share,
            serving_seq: state.local_seq,
            ack_peer_seq: state.remote_seq,
        }
    }
}

/// Authenticated `PairingUpdate` snapshot streamed as NDJSON on
/// `GET /v1/pairing/updates` (Spec #1168, ADR-0119, ADR-0120, #1177).
///
/// Sent immediately upon subscription and again whenever any component changes
/// (or when the peer's grant is edited, even with an equal final grant).
/// Every enrolled peer — including paused and relay-only peers — may subscribe.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PairingUpdate {
    /// Current direct listener state, automatic IP endpoints, and configured
    /// hostnames. Required on every `PairingUpdate` (omission is rejected so a
    /// malformed payload cannot silently default to `Closed` and suspend manual
    /// direct ways).
    pub direct: DirectListenerOffer,
    /// Relays this Serving Server currently Serves through.
    pub relays: Vec<String>,
    /// How the offer to pair back THIS peer made stands, where it made one.
    /// Never another peer's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<ToldOffer>,
    /// Current flattened grant for this peer (ADR-0106).
    #[serde(flatten)]
    pub grant: StatedGrant,
    /// Current serving LAN discovery secret for this enrolled peer (including
    /// when paused), or `None` when serving discovery is suppressed /
    /// unavailable. Redacted in [`fmt::Debug`], zeroized on drop, never logged.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "opt_secret_base64url"
    )]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub discovery_secret: Option<DiscoverySecret>,
    /// Independent default-empty set of supported transport features, separate
    /// from grants (unknown entries skipped on deserialization).
    #[serde(default)]
    pub transport_support: TransportSupport,
    /// Serving Server's per-directed-pairing network sharing consent state and
    /// acknowledgement of this Peer's sharing choice (Spec #1276 Phase 3,
    /// #1291). Omitted by Serving Servers older than `NETWORK_SHARING_SINCE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_sharing: Option<PairingNetworkSharing>,
}

impl fmt::Debug for PairingUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingUpdate")
            .field("direct", &self.direct)
            .field("relays", &self.relays)
            .field("offer", &self.offer)
            .field("grant", &self.grant)
            .field(
                "discovery_secret",
                &self.discovery_secret.as_ref().map(|_| "[redacted]"),
            )
            .field("transport_support", &self.transport_support)
            .field("network_sharing", &self.network_sharing)
            .finish()
    }
}

/// Why an incoming `PairingUpdate` NDJSON line was rejected during
/// validation before application.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PairingUpdateValidationError {
    LineTooLarge { actual: usize, limit: usize },
    MalformedJson,
    TooManyRelays { count: usize, limit: usize },
    DuplicateRelay,
    InvalidRelay,
    TooManyDirectAddresses { count: usize, limit: usize },
    DuplicateDirectAddress,
    TooManyHostnames { count: usize, limit: usize },
    DuplicateHostname,
}

impl fmt::Display for PairingUpdateValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LineTooLarge { actual, limit } => {
                write!(
                    f,
                    "pairing update line ({actual} bytes) exceeds {limit}-byte limit"
                )
            }
            Self::MalformedJson => f.write_str("malformed pairing update JSON"),
            Self::TooManyRelays { count, limit } => {
                write!(
                    f,
                    "pairing update carries {count} relays, exceeding limit {limit}"
                )
            }
            Self::DuplicateRelay => f.write_str("pairing update carries duplicate relay"),
            Self::InvalidRelay => f.write_str("pairing update carries invalid relay address"),
            Self::TooManyDirectAddresses { count, limit } => write!(
                f,
                "pairing update carries {count} direct addresses, exceeding limit {limit}"
            ),
            Self::DuplicateDirectAddress => {
                f.write_str("pairing update carries duplicate direct IP endpoint")
            }
            Self::TooManyHostnames { count, limit } => {
                write!(
                    f,
                    "pairing update carries {count} hostnames, exceeding limit {limit}"
                )
            }
            Self::DuplicateHostname => {
                f.write_str("pairing update carries duplicate configured hostname")
            }
        }
    }
}

impl std::error::Error for PairingUpdateValidationError {}

/// Why encoding a `PairingUpdate` NDJSON line failed on the producer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PairingUpdateEncodeError {
    /// Even after non-truncating degradation of direct ways to
    /// `OpenUnavailable { hostnames: None }`, the update line still exceeded
    /// `limit` bytes.
    LineTooLarge { actual: usize, limit: usize },
}

impl fmt::Display for PairingUpdateEncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LineTooLarge { actual, limit } => {
                write!(
                    f,
                    "encoded pairing update ({actual} bytes) exceeds {limit}-byte line limit"
                )
            }
        }
    }
}

impl std::error::Error for PairingUpdateEncodeError {}

/// Outcome of encoding a [`PairingUpdate`] into a single `\n`-terminated
/// NDJSON line within `limit` bytes without ever truncating any list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodedPairingUpdateLine {
    /// The complete UTF-8 JSON line terminated by a single `\n`, guaranteed
    /// `bytes.len() <= limit`.
    pub bytes: Bytes,
    /// Whether `direct` had to degrade to `OpenUnavailable` so direct-way size
    /// overflow did not starve grant, relay, pair-back, or discovery updates.
    pub direct_degraded_for_size: bool,
}

/// Validates a parsed [`PairingUpdate`] before applying it.
///
/// Enforces:
/// - Relay count `<= MAX_TOLD_RELAYS` (16), unique, each `<= MAX_TOLD_RELAY_LEN`
///   and canonical.
/// - Direct automatic IP count `<= MAX_DIRECT_ADDRESSES` (64), unique by
///   canonical `(ip, ports)`. (Ineligible IPs such as link-local are skipped
///   during application under `DirectAddressPolicy` without losing other ways
///   or the pairing, per Spec #1168 / #1068.)
/// - Configured hostname count `<= MAX_DIRECT_HOSTNAMES` (16), unique by
///   canonical `(canonical_ascii, ports)`.
pub fn validate_pairing_update(update: &PairingUpdate) -> Result<(), PairingUpdateValidationError> {
    if update.relays.len() > MAX_TOLD_RELAYS {
        return Err(PairingUpdateValidationError::TooManyRelays {
            count: update.relays.len(),
            limit: MAX_TOLD_RELAYS,
        });
    }
    let mut seen_relays = HashSet::with_capacity(update.relays.len());
    for relay in &update.relays {
        if relay.len() > MAX_TOLD_RELAY_LEN || !canonical_relay(relay) {
            return Err(PairingUpdateValidationError::InvalidRelay);
        }
        if !seen_relays.insert(relay.as_str()) {
            return Err(PairingUpdateValidationError::DuplicateRelay);
        }
    }

    match &update.direct {
        DirectListenerOffer::Closed | DirectListenerOffer::Unknown => {}
        DirectListenerOffer::OpenUnavailable { hostnames } => {
            if let Some(hostnames) = hostnames {
                validate_hostnames(hostnames)?;
            }
        }
        DirectListenerOffer::Open {
            addresses,
            hostnames,
        } => {
            if addresses.len() > MAX_DIRECT_ADDRESSES {
                return Err(PairingUpdateValidationError::TooManyDirectAddresses {
                    count: addresses.len(),
                    limit: MAX_DIRECT_ADDRESSES,
                });
            }
            let mut seen_ips = HashSet::with_capacity(addresses.len());
            for addr in addresses {
                if !seen_ips.insert(addr.key()) {
                    return Err(PairingUpdateValidationError::DuplicateDirectAddress);
                }
            }
            validate_hostnames(hostnames)?;
        }
    }

    Ok(())
}

fn validate_hostnames(
    hostnames: &[DirectHostnameOffer],
) -> Result<(), PairingUpdateValidationError> {
    if hostnames.len() > MAX_DIRECT_HOSTNAMES {
        return Err(PairingUpdateValidationError::TooManyHostnames {
            count: hostnames.len(),
            limit: MAX_DIRECT_HOSTNAMES,
        });
    }
    let mut seen_hosts = HashSet::with_capacity(hostnames.len());
    for host in hostnames {
        if !seen_hosts.insert(host.key()) {
            return Err(PairingUpdateValidationError::DuplicateHostname);
        }
    }
    Ok(())
}

/// Parses and validates a single NDJSON line (with or without trailing `\n`)
/// within [`MAX_PAIRING_UPDATE_LINE_BYTES`] (64 KiB).
pub fn parse_pairing_update_line(
    line: &[u8],
) -> Result<PairingUpdate, PairingUpdateValidationError> {
    parse_pairing_update_line_with_limit(line, MAX_PAIRING_UPDATE_LINE_BYTES)
}

/// Like [`parse_pairing_update_line`], with an injectable byte limit for tests.
pub fn parse_pairing_update_line_with_limit(
    line: &[u8],
    limit: usize,
) -> Result<PairingUpdate, PairingUpdateValidationError> {
    let total_with_newline = if line.ends_with(b"\n") {
        line.len()
    } else {
        line.len().saturating_add(1)
    };
    if total_with_newline > limit {
        return Err(PairingUpdateValidationError::LineTooLarge {
            actual: total_with_newline,
            limit,
        });
    }
    let payload = line.strip_suffix(b"\n").unwrap_or(line);
    let parsed: PairingUpdate =
        serde_json::from_slice(payload).map_err(|_| PairingUpdateValidationError::MalformedJson)?;
    validate_pairing_update(&parsed)?;
    Ok(parsed)
}

/// Encodes `update` as a single `\n`-terminated NDJSON line within
/// [`MAX_PAIRING_UPDATE_LINE_BYTES`] (64 KiB), NEVER silently truncating any
/// list and preventing direct-way size overflow from starving grant, relay,
/// pair-back, or discovery updates.
pub fn encode_pairing_update_line(
    update: &PairingUpdate,
) -> Result<EncodedPairingUpdateLine, PairingUpdateEncodeError> {
    encode_pairing_update_line_with_limit(update, MAX_PAIRING_UPDATE_LINE_BYTES)
}

/// Like [`encode_pairing_update_line`], with an injectable line byte limit for
/// deterministic 64 KiB / overflow tests.
pub fn encode_pairing_update_line_with_limit(
    update: &PairingUpdate,
    limit: usize,
) -> Result<EncodedPairingUpdateLine, PairingUpdateEncodeError> {
    let try_encode = |candidate: &PairingUpdate| -> Vec<u8> {
        let mut encoded =
            serde_json::to_vec(candidate).expect("PairingUpdate always encodes to JSON");
        encoded.push(b'\n');
        encoded
    };

    let full = try_encode(update);
    if full.len() <= limit {
        return Ok(EncodedPairingUpdateLine {
            bytes: Bytes::from(full),
            direct_degraded_for_size: false,
        });
    }

    // Never silently truncate addresses or hostnames. If `direct` is Open, first
    // try signalling automatic IPs unavailable while preserving configured
    // hostnames so grant, hostname, relay, pair-back, and discovery updates
    // still deliver immediately.
    if let DirectListenerOffer::Open { hostnames, .. } = &update.direct {
        let mut without_ips = update.clone();
        without_ips.direct = DirectListenerOffer::OpenUnavailable {
            hostnames: Some(hostnames.clone()),
        };
        let encoded = try_encode(&without_ips);
        if encoded.len() <= limit {
            return Ok(EncodedPairingUpdateLine {
                bytes: Bytes::from(encoded),
                direct_degraded_for_size: true,
            });
        }
    }

    // If configured hostnames also caused the line to overflow, degrade direct
    // to `OpenUnavailable { hostnames: None }` (so peers neither receive a
    // truncated list nor falsely withdraw previously learned hostnames) while
    // still delivering grant, relay, pair-back, and discovery updates.
    if matches!(
        update.direct,
        DirectListenerOffer::Open { .. }
            | DirectListenerOffer::OpenUnavailable { hostnames: Some(_) }
    ) {
        let mut direct_unavailable = update.clone();
        direct_unavailable.direct = DirectListenerOffer::OpenUnavailable { hostnames: None };
        let encoded = try_encode(&direct_unavailable);
        if encoded.len() <= limit {
            return Ok(EncodedPairingUpdateLine {
                bytes: Bytes::from(encoded),
                direct_degraded_for_size: true,
            });
        }
        return Err(PairingUpdateEncodeError::LineTooLarge {
            actual: encoded.len(),
            limit,
        });
    }

    Err(PairingUpdateEncodeError::LineTooLarge {
        actual: full.len(),
        limit,
    })
}

/// Framing reader for a `GET /v1/pairing/updates` NDJSON HTTP body enforcing
/// [`MAX_PAIRING_UPDATE_LINE_BYTES`] (64 KiB) without unbounded buffering.
pub struct PairingUpdateStream<B> {
    body: B,
    coming: Vec<u8>,
    line_limit: usize,
}

/// Terminal error reading the next line from [`PairingUpdateStream`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PairingUpdateStreamError {
    /// Transport/HTTP stream ended or errored (recoverable on next answer).
    Lost,
    /// Server sent an oversized, malformed, or invalid update line (refused).
    Invalid(PairingUpdateValidationError),
}

impl<B: http_body::Body<Data = Bytes> + Unpin> PairingUpdateStream<B> {
    /// Wraps `body` with the standard 64 KiB line limit.
    pub fn new(body: B) -> Self {
        Self::with_limit(body, MAX_PAIRING_UPDATE_LINE_BYTES)
    }

    /// Wraps `body` with an injectable line byte limit for tests.
    pub fn with_limit(body: B, line_limit: usize) -> Self {
        Self {
            body,
            coming: Vec::new(),
            line_limit,
        }
    }

    /// Reads, parses, and validates the next complete NDJSON snapshot.
    pub async fn next(&mut self) -> Result<PairingUpdate, PairingUpdateStreamError> {
        use http_body_util::BodyExt as _;

        loop {
            let within = self.coming.len().min(self.line_limit);
            if let Some(end) = self.coming[..within].iter().position(|byte| *byte == b'\n') {
                let line = self.coming.drain(..=end).collect::<Vec<_>>();
                return parse_pairing_update_line_with_limit(&line, self.line_limit)
                    .map_err(PairingUpdateStreamError::Invalid);
            }
            if self.coming.len() >= self.line_limit {
                return Err(PairingUpdateStreamError::Invalid(
                    PairingUpdateValidationError::LineTooLarge {
                        actual: self.coming.len(),
                        limit: self.line_limit,
                    },
                ));
            }
            match self.body.frame().await {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        self.coming.extend_from_slice(&data);
                    }
                }
                Some(Err(_)) | None => return Err(PairingUpdateStreamError::Lost),
            }
        }
    }
}

/// Last known Serving network listener state persisted in `remotes.json`
/// (ADR-0119, ADR-0120, #507).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredListenerState {
    /// No authenticated `PairingUpdate` has reported listener state yet (e.g.
    /// legacy `remotes.json` or newly redeemed invite before first update).
    #[default]
    Unknown,
    /// Serving network listener is open with an authoritative IP set.
    Open,
    /// Serving network listener is open, but the automatic IP scan was
    /// unavailable (manual ways and configured hostnames are active; earlier
    /// automatic IPs are retained).
    OpenUnavailable,
    /// Serving network listener is closed: ALL network direct ways — including
    /// separately persisted manual IPs and invite-only hostnames — are
    /// suspended until an authenticated `PairingUpdate` confirms reopening.
    /// Only a fresh LAN discovery match may trigger a bounded recovery probe
    /// meanwhile (ADR-0120).
    Closed,
}

impl StoredListenerState {
    pub const fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown)
    }

    pub const fn is_closed(&self) -> bool {
        matches!(self, Self::Closed)
    }
}

/// Persistent direct-way provenance, configured/manual hostnames and IPs,
/// listener suspension state, and surviving direct success order stored on each
/// [`crate::StoredRemote`] in `remotes.json` (ADR-0119, #507).
///
/// Legacy `remotes.json` entries written before #507 deserialize with
/// `tracked = false` and `listener_state = Unknown`; their unmarked
/// `Way::Direct` entries in `remote.ways` are treated as automatic until the
/// first authoritative `PairingUpdate` replaces them.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StoredDirectWays {
    /// Whether explicit provenance tracking has been initialized (from a staged
    /// v2 invite or an authenticated `PairingUpdate`). False for legacy
    /// unmarked `remotes.json` entries.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tracked: bool,
    /// Last authenticated listener state (controls suspension of all network
    /// direct ways, including manual ways, when `Closed`).
    #[serde(default, skip_serializing_if = "StoredListenerState::is_unknown")]
    pub listener_state: StoredListenerState,
    /// Automatic IP endpoints refreshed by authoritative `Open` updates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub automatic_ips: Vec<DirectIpOffer>,
    /// Persistent configured hostnames refreshed by authoritative updates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub configured_hostnames: Vec<DirectHostnameOffer>,
    /// Explicit manual IP endpoints from this pairing's invite. Never removed
    /// by automatic updates or listener closure (merely suspended when closed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manual_ips: Vec<DirectIpOffer>,
    /// Explicit invite-only hostnames from this pairing's invite. Never removed
    /// by automatic updates or listener closure (merely suspended when closed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invite_only_hostnames: Vec<DirectHostnameOffer>,
    /// Surviving recent-success order for direct endpoints (IPs and hostnames),
    /// newest first. Withdrawn endpoints are pruned on update; surviving
    /// endpoints (and suspended manual endpoints) retain their relative order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answered_direct: Vec<DirectEndpointKey>,
}

impl StoredDirectWays {
    /// True when this record is still an untouched legacy unmarked record so
    /// pre-cutover serialization omits the field cleanly.
    pub fn is_legacy_unmarked(&self) -> bool {
        !self.tracked
            && self.listener_state.is_unknown()
            && self.automatic_ips.is_empty()
            && self.configured_hostnames.is_empty()
            && self.manual_ips.is_empty()
            && self.invite_only_hostnames.is_empty()
            && self.answered_direct.is_empty()
    }

    /// Initializes tracked provenance directly from a staged v2 invite's ways
    /// (preserving automatic vs manual IPs and configured vs invite-only
    /// hostnames independently, even on canonical overlap).
    pub fn from_staged_ways(ways: &[StagedWay], policy: DirectAddressPolicy) -> Self {
        let mut stored = Self {
            tracked: true,
            listener_state: StoredListenerState::Unknown,
            ..Self::default()
        };
        let mut seen_auto_ip = HashSet::new();
        let mut seen_manual_ip = HashSet::new();
        let mut seen_cfg_host = HashSet::new();
        let mut seen_manual_host = HashSet::new();

        for way in ways {
            if let StagedWay::Direct(direct) = way {
                match direct {
                    StagedDirectWay::Ip(ep) => {
                        let Ok(offer) = DirectIpOffer::with_ports(ep.ip, ep.ports, policy) else {
                            continue;
                        };
                        match ep.provenance {
                            IpProvenance::Automatic => {
                                if seen_auto_ip.insert(offer.key()) {
                                    stored.automatic_ips.push(offer);
                                }
                            }
                            IpProvenance::Manual => {
                                if seen_manual_ip.insert(offer.key()) {
                                    stored.manual_ips.push(offer);
                                }
                            }
                        }
                    }
                    StagedDirectWay::Hostname(ep) => {
                        let offer = DirectHostnameOffer::new(ep.host.clone(), ep.ports);
                        match ep.provenance {
                            HostnameProvenance::Persistent => {
                                if seen_cfg_host.insert(offer.key()) {
                                    stored.configured_hostnames.push(offer);
                                }
                            }
                            HostnameProvenance::InviteOnly => {
                                if seen_manual_host.insert(offer.key()) {
                                    stored.invite_only_hostnames.push(offer);
                                }
                            }
                        }
                    }
                }
            }
        }
        stored
    }

    /// Migrates unmarked legacy `Way::Direct` entries from `legacy_ways` and
    /// `legacy_answered` into `automatic_ips` and `answered_direct` if this
    /// record has not yet been tracked.
    pub fn migrate_legacy_if_unmarked(
        &mut self,
        legacy_ways: &[Way],
        legacy_answered: &[Way],
        policy: DirectAddressPolicy,
    ) {
        if self.tracked {
            return;
        }
        let mut seen = HashSet::new();
        for way in legacy_ways {
            if let Way::Direct(addr) = way
                && let Ok(offer) = DirectIpOffer::from_socket_addr(*addr, policy)
                && seen.insert(offer.key())
            {
                self.automatic_ips.push(offer);
            }
        }
        let mut seen_answered = HashSet::new();
        for way in legacy_answered {
            if let Way::Direct(addr) = way
                && let Ok(offer) = DirectIpOffer::from_socket_addr(*addr, policy)
                && seen.contains(&offer.key())
            {
                let key = offer.direct_key();
                if seen_answered.insert(key.clone()) {
                    self.answered_direct.push(key);
                }
            }
        }
        self.tracked = true;
    }

    /// Sanitizes stored IP endpoints under `policy` (normalizing mapped IPv4
    /// and dropping ineligible entries such as link-local without losing other
    /// ways or trust) and prunes `answered_direct` to surviving held keys.
    pub fn sanitize(&mut self, policy: DirectAddressPolicy) {
        self.automatic_ips = sanitize_ip_offers(&self.automatic_ips, policy);
        self.manual_ips = sanitize_ip_offers(&self.manual_ips, policy);
        let held = self.all_held_keys();
        let mut seen = HashSet::new();
        self.answered_direct
            .retain(|key| held.contains(key) && seen.insert(key.clone()));
    }

    /// Reconciles stored direct ways against an authenticated
    /// [`DirectListenerOffer`] under `policy`, preserving surviving order and
    /// recent successes, pruning withdrawn successes, keeping manual ways
    /// independently, suspending all network direct ways when `Closed`, and
    /// appending newly learned ways deterministically.
    pub fn apply_offer(
        &mut self,
        offer: &DirectListenerOffer,
        legacy_ways: &[Way],
        legacy_answered: &[Way],
        policy: DirectAddressPolicy,
    ) {
        self.migrate_legacy_if_unmarked(legacy_ways, legacy_answered, policy);
        self.sanitize(policy);

        match offer {
            DirectListenerOffer::Closed => {
                self.listener_state = StoredListenerState::Closed;
                self.automatic_ips.clear();
                self.configured_hostnames.clear();
                // Manual IPs and invite-only hostnames are PRESERVED (merely
                // suspended while Closed).
            }
            DirectListenerOffer::OpenUnavailable { hostnames } => {
                self.listener_state = StoredListenerState::OpenUnavailable;
                // Do NOT withdraw previously learned `automatic_ips`: the scan
                // was unavailable, not an authoritative empty set.
                if let Some(hostnames) = hostnames {
                    self.configured_hostnames =
                        reconcile_hostnames(&self.configured_hostnames, hostnames);
                }
            }
            DirectListenerOffer::Open {
                addresses,
                hostnames,
            } => {
                self.listener_state = StoredListenerState::Open;
                let eligible_ips = sanitize_ip_offers(addresses, policy);
                self.automatic_ips = reconcile_ips(&self.automatic_ips, &eligible_ips);
                self.configured_hostnames =
                    reconcile_hostnames(&self.configured_hostnames, hostnames);
            }
            DirectListenerOffer::Unknown => {
                // Unknown future listener state from a newer server: preserve
                // existing listener state and direct ways without falsely
                // suspending or withdrawing them.
            }
        }

        // Prune withdrawn entries from `answered_direct`, retaining surviving
        // automatic/configured ways and preserved (even if suspended) manual ways.
        let held = self.all_held_keys();
        let mut seen = HashSet::new();
        self.answered_direct
            .retain(|key| held.contains(key) && seen.insert(key.clone()));
    }

    /// Records a recent direct-endpoint success (newest first) if `key` is a
    /// currently held direct endpoint.
    pub fn note_direct_success(&mut self, key: DirectEndpointKey) {
        if self.all_held_keys().contains(&key) {
            self.answered_direct.retain(|existing| *existing != key);
            self.answered_direct.insert(0, key);
        }
    }

    /// Whether network direct ways (including manual ways) are suspended due to
    /// an authenticated `Closed` listener update.
    pub const fn is_suspended(&self) -> bool {
        self.listener_state.is_closed()
    }

    /// All currently active (non-suspended) direct ways deduplicated by
    /// canonical key and ordered with surviving recent successes first,
    /// followed by remaining direct ways deterministically.
    ///
    /// Returns an empty list while [`Self::is_suspended`] is `true`.
    pub fn active_staged_direct_ways(&self, policy: DirectAddressPolicy) -> Vec<StagedDirectWay> {
        if self.is_suspended() {
            return Vec::new();
        }
        // Build deduplicated pool preserving manual provenance on overlap so
        // manual provenance is never obscured.
        let mut ordered: Vec<StagedDirectWay> = Vec::new();
        let mut seen = HashSet::new();

        for ip in sanitize_ip_offers(&self.manual_ips, policy) {
            if seen.insert(ip.direct_key()) {
                ordered.push(StagedDirectWay::Ip(ip.into_endpoint(IpProvenance::Manual)));
            }
        }
        for ip in sanitize_ip_offers(&self.automatic_ips, policy) {
            if seen.insert(ip.direct_key()) {
                ordered.push(StagedDirectWay::Ip(
                    ip.into_endpoint(IpProvenance::Automatic),
                ));
            }
        }
        for host in &self.invite_only_hostnames {
            if seen.insert(host.direct_key()) {
                ordered.push(StagedDirectWay::Hostname(
                    host.clone()
                        .into_endpoint(HostnameProvenance::InviteOnly, false),
                ));
            }
        }
        for host in &self.configured_hostnames {
            if seen.insert(host.direct_key()) {
                ordered.push(StagedDirectWay::Hostname(
                    host.clone()
                        .into_endpoint(HostnameProvenance::Persistent, false),
                ));
            }
        }

        // Order recent successes first (preserving exact success order), then
        // remaining unproven active direct ways in deterministic order.
        let mut result = Vec::with_capacity(ordered.len());
        for key in &self.answered_direct {
            if let Some(way) = ordered.iter().find(|way| way.key() == *key) {
                result.push(way.clone());
            }
        }
        for way in ordered {
            if !self.answered_direct.contains(&way.key()) {
                result.push(way);
            }
        }
        result
    }

    /// Active (non-suspended) direct IP socket addresses deduplicated by
    /// canonical key, ordered with surviving `previous_direct` order first,
    /// then any newly active automatic and manual IPs deterministically.
    pub fn active_direct_socket_addrs(
        &self,
        previous_ways: &[Way],
        policy: DirectAddressPolicy,
    ) -> Vec<SocketAddr> {
        if self.is_suspended() {
            return Vec::new();
        }
        let mut active_addrs: Vec<SocketAddr> = Vec::new();
        let mut seen = HashSet::new();
        for ip in sanitize_ip_offers(&self.automatic_ips, policy)
            .into_iter()
            .chain(sanitize_ip_offers(&self.manual_ips, policy))
        {
            let addr = ip.tcp_socket_addr();
            if seen.insert(addr) {
                active_addrs.push(addr);
            }
        }
        let active_set: HashSet<SocketAddr> = active_addrs.iter().copied().collect();

        // Keep surviving direct IPs in their existing relative order first.
        let mut projected = Vec::with_capacity(active_addrs.len());
        let mut emitted = HashSet::new();
        for way in policy.sanitize_ways(previous_ways) {
            if let Way::Direct(addr) = way
                && active_set.contains(&addr)
                && emitted.insert(addr)
            {
                projected.push(addr);
            }
        }
        // Append newly active direct IPs deterministically.
        for addr in active_addrs {
            if emitted.insert(addr) {
                projected.push(addr);
            }
        }
        projected
    }

    /// Active (non-suspended) direct hostnames deduplicated by canonical key,
    /// ordered with surviving `previous_ways` order first, then any newly
    /// active configured and invite-only hostnames deterministically.
    pub fn active_direct_hostnames(&self, previous_ways: &[Way]) -> Vec<Way> {
        if self.is_suspended() {
            return Vec::new();
        }
        let mut active: Vec<DirectHostnameOffer> = Vec::new();
        let mut seen = HashSet::new();
        for host in self
            .configured_hostnames
            .iter()
            .chain(self.invite_only_hostnames.iter())
        {
            if seen.insert(host.key()) {
                active.push(host.clone());
            }
        }
        let by_key: std::collections::HashMap<(String, u16), DirectHostnameOffer> = active
            .iter()
            .map(|offer| {
                (
                    (
                        offer.host.canonical_ascii().to_owned(),
                        offer.ports.tcp.get(),
                    ),
                    offer.clone(),
                )
            })
            .collect();

        let mut projected = Vec::with_capacity(active.len());
        let mut emitted = HashSet::new();
        for way in previous_ways {
            if let Way::Hostname { host, port } = way
                && let Ok(parsed) = DirectHostname::parse_exact(host)
            {
                let key = (parsed.canonical_ascii().to_owned(), *port);
                if let Some(offer) = by_key.get(&key)
                    && emitted.insert(key)
                {
                    projected.push(Way::Hostname {
                        host: offer.host.display().to_owned(),
                        port: offer.ports.tcp.get(),
                    });
                }
            }
        }
        for offer in active {
            let key = (
                offer.host.canonical_ascii().to_owned(),
                offer.ports.tcp.get(),
            );
            if emitted.insert(key) {
                projected.push(Way::Hostname {
                    host: offer.host.display().to_owned(),
                    port: offer.ports.tcp.get(),
                });
            }
        }
        projected
    }

    fn all_held_keys(&self) -> HashSet<DirectEndpointKey> {
        self.automatic_ips
            .iter()
            .map(DirectIpOffer::direct_key)
            .chain(self.manual_ips.iter().map(DirectIpOffer::direct_key))
            .chain(
                self.configured_hostnames
                    .iter()
                    .map(DirectHostnameOffer::direct_key),
            )
            .chain(
                self.invite_only_hostnames
                    .iter()
                    .map(DirectHostnameOffer::direct_key),
            )
            .collect()
    }
}

fn sanitize_ip_offers(offers: &[DirectIpOffer], policy: DirectAddressPolicy) -> Vec<DirectIpOffer> {
    let mut out = Vec::with_capacity(offers.len());
    let mut seen = HashSet::with_capacity(offers.len());
    for &offer in offers {
        let Ok(normalized) = offer.normalize(policy) else {
            continue;
        };
        if seen.insert(normalized.key()) {
            out.push(normalized);
        }
    }
    out
}

/// Preserves surviving IPs in their existing relative order, prunes withdrawn
/// IPs, and appends newly offered IPs in deterministic sorted key order.
fn reconcile_ips(existing: &[DirectIpOffer], incoming: &[DirectIpOffer]) -> Vec<DirectIpOffer> {
    let incoming_keys: HashSet<IpEndpointKey> = incoming.iter().map(DirectIpOffer::key).collect();
    let mut kept = Vec::with_capacity(incoming.len());
    let mut seen = HashSet::with_capacity(incoming.len());

    for &offer in existing {
        if incoming_keys.contains(&offer.key()) && seen.insert(offer.key()) {
            kept.push(offer);
        }
    }

    let mut added: Vec<DirectIpOffer> = incoming
        .iter()
        .copied()
        .filter(|offer| seen.insert(offer.key()))
        .collect();
    added.sort_by_key(DirectIpOffer::key);
    kept.extend(added);
    kept
}

/// Preserves surviving configured hostnames in their existing relative order
/// (taking the latest display spelling from `incoming`), prunes withdrawn
/// hostnames, and appends newly offered hostnames in deterministic sorted key
/// order.
fn reconcile_hostnames(
    existing: &[DirectHostnameOffer],
    incoming: &[DirectHostnameOffer],
) -> Vec<DirectHostnameOffer> {
    let mut by_key: std::collections::HashMap<HostnameKey, &DirectHostnameOffer> =
        std::collections::HashMap::with_capacity(incoming.len());
    for offer in incoming {
        by_key.entry(offer.key()).or_insert(offer);
    }

    let mut kept = Vec::with_capacity(incoming.len());
    let mut seen = HashSet::with_capacity(incoming.len());

    for offer in existing {
        let key = offer.key();
        if let Some(current) = by_key.get(&key)
            && seen.insert(key)
        {
            kept.push((*current).clone());
        }
    }

    let mut added: Vec<DirectHostnameOffer> = incoming
        .iter()
        .filter(|offer| seen.insert(offer.key()))
        .cloned()
        .collect();
    added.sort_by_key(DirectHostnameOffer::key);
    kept.extend(added);
    kept
}

#[cfg(test)]
mod tests {
    use http_body_util::Full;
    use shaman_protocol::{PeerCapability, PeerGrant, PostureCeiling};

    use super::*;

    fn sample_grant() -> StatedGrant {
        PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask).into()
    }

    fn ip_offer(addr: &str) -> DirectIpOffer {
        DirectIpOffer::from_socket_addr(addr.parse().unwrap(), DirectAddressPolicy::STANDARD)
            .unwrap()
    }

    fn host_offer(host: &str, port: u16) -> DirectHostnameOffer {
        DirectHostnameOffer::new(
            DirectHostname::parse_exact(host).unwrap(),
            DirectPorts::from_tcp(port).unwrap(),
        )
    }

    #[test]
    fn transport_support_is_default_empty_skips_unknown_entries_and_is_independent_of_grant() {
        let traversal: TransportSupport =
            serde_json::from_str(r#"["direct_probes","future"]"#).unwrap();
        assert_eq!(
            serde_json::to_string(&traversal).unwrap(),
            r#"["direct_probes"]"#
        );
        let empty: TransportSupport = serde_json::from_str("[]").unwrap();
        assert!(empty.is_empty());

        // Unknown entries from future Shaman releases are skipped cleanly.
        let with_unknown: TransportSupport =
            serde_json::from_str(r#"["direct_http3","nat_traversal","synthetic_test_transport"]"#)
                .unwrap();
        assert_eq!(with_unknown.len(), 1);
        assert!(with_unknown.contains(TransportFeature::SyntheticTestTransport));

        let unknown_only: TransportSupport =
            serde_json::from_str(r#"["direct_http3","future_carrier"]"#).unwrap();
        assert!(unknown_only.is_empty());

        // Update with paused (empty) grant still carries independent transport support.
        let paused_grant = PeerGrant::new(Vec::<PeerCapability>::new(), PostureCeiling::Ask);
        let update = PairingUpdate {
            direct: DirectListenerOffer::Closed,
            relays: vec!["https://relay.example.com".to_owned()],
            offer: None,
            grant: paused_grant.clone().into(),
            discovery_secret: None,
            transport_support: TransportSupport::from_features([
                TransportFeature::SyntheticTestTransport,
                TransportFeature::DirectProbes,
            ]),
            network_sharing: None,
        };
        let encoded = encode_pairing_update_line(&update).unwrap();
        let decoded = parse_pairing_update_line(&encoded.bytes).unwrap();
        assert_eq!(decoded.grant.grant(), Some(paused_grant));
        assert!(
            decoded
                .transport_support
                .contains(TransportFeature::SyntheticTestTransport)
        );

        assert!(crate::probes::supported(
            crate::probes::VERSION,
            &decoded.transport_support
        ));
        assert!(!crate::probes::supported(
            shaman_protocol::PROTOCOL_FLOOR,
            &decoded.transport_support
        ));

        // crate::PairingHealth carries independent transport_support with no
        // port, discovery secret, or traversal candidates.
        let health = crate::PairingHealth {
            protocol_version: 147,
            host: None,
            grant: sample_grant(),
            transport_support: TransportSupport::empty(),
        };
        let health_val = serde_json::to_value(&health).unwrap();
        let health_obj = health_val.as_object().unwrap();
        assert!(!health_obj.contains_key("discovery_secret"));
        assert!(!health_obj.contains_key("port"));
        assert!(!health_obj.contains_key("tcp_port"));
        assert!(!health_obj.contains_key("udp_port"));
        assert!(!health_obj.contains_key("candidates"));
        assert!(health_obj.contains_key("transport_support"));
        let mut older = health_val;
        older.as_object_mut().unwrap().remove("transport_support");
        assert!(
            serde_json::from_value::<crate::PairingHealth>(older)
                .unwrap()
                .transport_support
                .is_empty()
        );
    }

    #[test]
    fn update_line_enforces_64_kib_limit_and_degrades_direct_without_truncating_or_starving() {
        let secret = DiscoverySecret::from_bytes([0x42; 32]);
        let secret_b64 = secret.to_base64url();
        let addresses: Vec<DirectIpOffer> = (1..=64u8)
            .map(|octet| ip_offer(&format!("198.51.100.{octet}:7443")))
            .collect();
        let hostnames: Vec<DirectHostnameOffer> = (1..=4u8)
            .map(|i| host_offer(&format!("node-{i}.example.com"), 7443))
            .collect();
        let update = PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: addresses.clone(),
                hostnames: hostnames.clone(),
            },
            relays: vec!["https://relay.example.com".to_owned()],
            offer: None,
            grant: sample_grant(),
            discovery_secret: Some(secret.clone()),
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        };

        // Full 64-IP + 4-hostname update fits comfortably under 64 KiB.
        let full = encode_pairing_update_line(&update).unwrap();
        assert!(!full.direct_degraded_for_size);
        assert!(full.bytes.len() <= MAX_PAIRING_UPDATE_LINE_BYTES);
        assert!(full.bytes.ends_with(b"\n"));
        assert_eq!(parse_pairing_update_line(&full.bytes).unwrap(), update);

        // Redacted Debug never leaks discovery_secret.
        let dbg = format!("{update:?}");
        assert!(!dbg.contains(&secret_b64));
        assert!(dbg.contains("[redacted]"));

        // Tight limit below full size but above OpenUnavailable(Some(hostnames)):
        // producer must NOT truncate addresses; instead degrades automatic IPs
        // to OpenUnavailable while preserving configured hostnames, relays,
        // grant, and discovery secret.
        let without_ips_len = encode_pairing_update_line(&PairingUpdate {
            direct: DirectListenerOffer::OpenUnavailable {
                hostnames: Some(hostnames.clone()),
            },
            ..update.clone()
        })
        .unwrap()
        .bytes
        .len();
        assert!(without_ips_len < full.bytes.len());

        let degraded = encode_pairing_update_line_with_limit(&update, without_ips_len + 8).unwrap();
        assert!(degraded.direct_degraded_for_size);
        assert!(degraded.bytes.len() <= without_ips_len + 8);
        let decoded = parse_pairing_update_line_with_limit(&degraded.bytes, without_ips_len + 8)
            .expect("degraded update validates");
        assert_eq!(
            decoded.direct,
            DirectListenerOffer::OpenUnavailable {
                hostnames: Some(hostnames),
            }
        );
        assert_eq!(decoded.grant, update.grant);
        assert_eq!(decoded.relays, update.relays);
        assert_eq!(decoded.discovery_secret, Some(secret.clone()));

        // Even tighter limit below OpenUnavailable(Some(hostnames)) but above
        // OpenUnavailable(None): degrades to OpenUnavailable { hostnames: None }
        // (never falsely withdrawing hostnames) while still delivering grant,
        // relays, and discovery secret!
        let bare_len = encode_pairing_update_line(&PairingUpdate {
            direct: DirectListenerOffer::OpenUnavailable { hostnames: None },
            ..update.clone()
        })
        .unwrap()
        .bytes
        .len();
        assert!(bare_len < without_ips_len);

        let bare_degraded = encode_pairing_update_line_with_limit(&update, bare_len).unwrap();
        assert!(bare_degraded.direct_degraded_for_size);
        let decoded_bare =
            parse_pairing_update_line_with_limit(&bare_degraded.bytes, bare_len).unwrap();
        assert_eq!(
            decoded_bare.direct,
            DirectListenerOffer::OpenUnavailable { hostnames: None }
        );
        assert_eq!(decoded_bare.grant, update.grant);
        assert_eq!(decoded_bare.relays, update.relays);
        assert_eq!(decoded_bare.discovery_secret, Some(secret));

        // Exact 64 KiB boundary test on parser: 65,536 bytes passes, 65,537 fails.
        let minimal = serde_json::to_vec(&PairingUpdate {
            direct: DirectListenerOffer::Closed,
            relays: vec![],
            offer: None,
            grant: sample_grant(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        })
        .unwrap();
        let mut exact_64k = minimal.clone();
        exact_64k.resize(MAX_PAIRING_UPDATE_LINE_BYTES - 1, b' ');
        exact_64k.push(b'\n');
        assert_eq!(exact_64k.len(), MAX_PAIRING_UPDATE_LINE_BYTES);
        assert!(parse_pairing_update_line(&exact_64k).is_ok());

        let mut over_64k = minimal;
        over_64k.resize(MAX_PAIRING_UPDATE_LINE_BYTES, b' ');
        over_64k.push(b'\n');
        assert_eq!(over_64k.len(), MAX_PAIRING_UPDATE_LINE_BYTES + 1);
        assert_eq!(
            parse_pairing_update_line(&over_64k),
            Err(PairingUpdateValidationError::LineTooLarge {
                actual: MAX_PAIRING_UPDATE_LINE_BYTES + 1,
                limit: MAX_PAIRING_UPDATE_LINE_BYTES,
            })
        );
    }

    #[tokio::test]
    async fn pairing_update_stream_rejects_line_exceeding_64_kib_limit() {
        let mut oversized = vec![b' '; MAX_PAIRING_UPDATE_LINE_BYTES + 4];
        oversized.push(b'\n');
        let mut stream = PairingUpdateStream::new(Full::new(Bytes::from(oversized)));
        assert!(matches!(
            stream.next().await,
            Err(PairingUpdateStreamError::Invalid(
                PairingUpdateValidationError::LineTooLarge { .. }
            ))
        ));
    }

    #[test]
    fn validation_rejects_overflow_duplicates_and_invalid_relays() {
        let base = PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![ip_offer("198.51.100.1:7443")],
                hostnames: vec![host_offer("laptop.example", 7443)],
            },
            relays: vec!["https://relay.example.com".to_owned()],
            offer: None,
            grant: sample_grant(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        };
        assert!(validate_pairing_update(&base).is_ok());

        // > 64 IPs rejected.
        let mut too_many_ips = base.clone();
        too_many_ips.direct = DirectListenerOffer::Open {
            addresses: (1..=65u8)
                .map(|i| ip_offer(&format!("198.51.100.{i}:7443")))
                .collect(),
            hostnames: vec![],
        };
        assert_eq!(
            validate_pairing_update(&too_many_ips),
            Err(PairingUpdateValidationError::TooManyDirectAddresses {
                count: 65,
                limit: 64
            })
        );

        // Duplicate IP (including mapped IPv4 colliding with plain IPv4) rejected.
        let mut dup_ip = base.clone();
        dup_ip.direct = DirectListenerOffer::Open {
            addresses: vec![
                ip_offer("198.51.100.1:7443"),
                DirectIpOffer {
                    ip: "::ffff:198.51.100.1".parse().unwrap(),
                    ports: DirectPorts::from_tcp(7443).unwrap(),
                },
            ],
            hostnames: vec![],
        };
        assert_eq!(
            validate_pairing_update(&dup_ip),
            Err(PairingUpdateValidationError::DuplicateDirectAddress)
        );

        // > 16 hostnames rejected.
        let mut too_many_hosts = base.clone();
        too_many_hosts.direct = DirectListenerOffer::Open {
            addresses: vec![],
            hostnames: (1..=17u8)
                .map(|i| host_offer(&format!("h{i}.example"), 7443))
                .collect(),
        };
        assert_eq!(
            validate_pairing_update(&too_many_hosts),
            Err(PairingUpdateValidationError::TooManyHostnames {
                count: 17,
                limit: 16
            })
        );

        // Case-insensitive duplicate hostname rejected.
        let mut dup_host = base.clone();
        dup_host.direct = DirectListenerOffer::Open {
            addresses: vec![],
            hostnames: vec![
                host_offer("Laptop.Example", 7443),
                host_offer("laptop.example", 7443),
            ],
        };
        assert_eq!(
            validate_pairing_update(&dup_host),
            Err(PairingUpdateValidationError::DuplicateHostname)
        );

        // Duplicate / non-canonical relay rejected.
        let mut dup_relay = base.clone();
        dup_relay.relays = vec![
            "https://relay.example.com".to_owned(),
            "https://relay.example.com".to_owned(),
        ];
        assert_eq!(
            validate_pairing_update(&dup_relay),
            Err(PairingUpdateValidationError::DuplicateRelay)
        );

        let mut bad_relay = base;
        bad_relay.relays = vec!["https://relay.example.com/".to_owned()];
        assert_eq!(
            validate_pairing_update(&bad_relay),
            Err(PairingUpdateValidationError::InvalidRelay)
        );
    }

    #[test]
    fn missing_direct_or_missing_open_addresses_are_rejected_instead_of_defaulting() {
        // Missing `direct` must NOT default to Closed (which would suspend manual ways).
        let missing_direct =
            br#"{"relays":[],"capabilities":["sessions:read"],"posture_ceiling":"ask"}"#;
        assert_eq!(
            parse_pairing_update_line(missing_direct),
            Err(PairingUpdateValidationError::MalformedJson)
        );

        // `direct.state = "open"` without `addresses` must NOT default to empty
        // (which would withdraw automatic IPs).
        let missing_open_addresses = br#"{"direct":{"state":"open","hostnames":[]},"relays":[],"capabilities":["sessions:read"],"posture_ceiling":"ask"}"#;
        assert_eq!(
            parse_pairing_update_line(missing_open_addresses),
            Err(PairingUpdateValidationError::MalformedJson)
        );

        // `direct.state = "open"` without `hostnames` must NOT default to empty
        // (which would withdraw configured hostnames).
        let missing_open_hostnames = br#"{"direct":{"state":"open","addresses":[]},"relays":[],"capabilities":["sessions:read"],"posture_ceiling":"ask"}"#;
        assert_eq!(
            parse_pairing_update_line(missing_open_hostnames),
            Err(PairingUpdateValidationError::MalformedJson)
        );

        // `direct.state = "open_unavailable"` without `hostnames` is also rejected.
        let missing_unavailable_hostnames = br#"{"direct":{"state":"open_unavailable"},"relays":[],"capabilities":["sessions:read"],"posture_ceiling":"ask"}"#;
        assert_eq!(
            parse_pairing_update_line(missing_unavailable_hostnames),
            Err(PairingUpdateValidationError::MalformedJson)
        );

        // Explicit `hostnames: null` on `open_unavailable` (size-overflow fallback)
        // and explicit `addresses: [], hostnames: []` on `open` ARE valid.
        let explicit_null_unavailable = br#"{"direct":{"state":"open_unavailable","hostnames":null},"relays":[],"capabilities":["sessions:read"],"posture_ceiling":"ask"}"#;
        assert_eq!(
            parse_pairing_update_line(explicit_null_unavailable)
                .unwrap()
                .direct,
            DirectListenerOffer::OpenUnavailable { hostnames: None }
        );

        let explicit_empty_open = br#"{"direct":{"state":"open","addresses":[],"hostnames":[]},"relays":[],"capabilities":["sessions:read"],"posture_ceiling":"ask"}"#;
        let parsed = parse_pairing_update_line(explicit_empty_open).unwrap();
        assert_eq!(
            parsed.direct,
            DirectListenerOffer::Open {
                addresses: vec![],
                hostnames: vec![],
            }
        );
    }
}
