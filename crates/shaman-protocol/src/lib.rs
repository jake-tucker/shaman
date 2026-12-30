//! The wire: what a Server's Clients and its Peers say to it, and what it
//! answers. Beside it stands the Settings schema both sides are built with
//! ([`settings`]), which crosses no wire.
//!
//! Everything a Peer may ask crosses a Pairing to a Server that may be older
//! or newer than this build, so it is read tolerantly (ADR-0078). No wire type
//! rejects a field it does not know, a reader requires only the fields that
//! existed at its floor, and a field added since is optional or defaulted
//! until the floor passes the version that added it. A Session error under a
//! code this build does not know reads as [`SessionErrorCode::Other`], its
//! message standing for it. An Activity of a kind it does not know reads as
//! [`Activity::Unknown`], holding its place, and a change of a kind it does
//! not know, on the Session's stream or another, reads as an `Unknown` change
//! a reader passes over. Administration, which only a machine's own
//! Clients ask, shares these tolerant types too. Only these stay strict:
//! Config Documents, which a user writes by hand, what a Server stores for
//! itself, and `runtime.json`.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    net::{IpAddr, Ipv6Addr},
    ops::Range,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use uuid::Uuid;

/// Reads `$type`, an externally tagged enum whose variants carry data, taking any variant whose name it does not know for its
/// `Unknown`, whatever that variant holds: each variant is the one key of an
/// object, or a name alone.
/// The enum derives its serde impls with `remote = "Self"`, and `Unknown` is
/// its `#[serde(other)]` variant, which a name alone is read as where no other
/// variant goes by it.
macro_rules! reads_unknown_kinds {
    ($type:ident) => {
        impl Serialize for $type {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                $type::serialize(self, serializer)
            }
        }

        impl<'de> Deserialize<'de> for $type {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = serde_json::Value::deserialize(deserializer)?;
                // A name alone reads as `Unknown` only where no variant goes by it.
                let named = value
                    .as_object()
                    .filter(|wrapped| wrapped.len() == 1)
                    .and_then(|wrapped| wrapped.keys().next())
                    .map(|name| serde_json::Value::String(name.clone()));
                if let Some(name) = named
                    && matches!($type::deserialize(name), Ok($type::Unknown))
                {
                    return Ok($type::Unknown);
                }
                $type::deserialize(value).map_err(serde::de::Error::custom)
            }
        }
    };
}

/// Describes `$type`, whose serde impls are written by hand, to the schema of
/// the Pairing wire as `$as`, the shape it travels in.
macro_rules! travels_as {
    ($type:ty, $as:ty) => {
        #[cfg(feature = "schema")]
        impl schemars::JsonSchema for $type {
            fn schema_name() -> std::borrow::Cow<'static, str> {
                stringify!($type).into()
            }

            fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
                <$as as schemars::JsonSchema>::json_schema(generator)
            }
        }
    };
}

pub mod approval;
pub mod connectivity;
pub mod direct_address;
pub mod direct_hostname;
mod file_change_diffs;
mod identity;
pub mod interactive_pairing;
mod network_sharing;
pub mod network_topology;
pub mod questionnaire;
pub mod session_projection;
pub mod settings;
pub mod update;
pub mod wsl;

mod workspace_paths;
pub use connectivity::{
    ActiveConnectionDetail, BackupEvidence, BackupPathObservation, BackupPathState,
    BoundSubscription, CONNECTIVITY_HISTORY_TTL, ConnectionDirection, ConnectionWorkState,
    ConnectivityHistory, ConnectivityHistoryEvent, ConnectivityTransitionKind,
    DEFAULT_LATENCY_HISTORICAL_AFTER, DEFAULT_LOCAL_DISPLAY_TARGET,
    DEFAULT_LOCAL_PERFORMANCE_SAMPLE_INTERVAL, DEFAULT_LOCAL_STREAM_HEARTBEAT_INTERVAL,
    DEFAULT_LOCAL_STREAM_STALE_AFTER, DEFAULT_RECONNECTING_AFTER, DEFAULT_SESSION_REFRESH_AFTER,
    DEFAULT_TAILSCALE_REFRESH_INTERVAL, DEFAULT_TAILSCALE_SAMPLE_TTL, DEFAULT_UNREACHABLE_AFTER,
    EMPTY_CONNECTIVITY_HISTORY_MESSAGE, IncomingPeerHistorySnapshot, InterruptionPhase,
    LISTENER_CLOSED_REMEDY, LOCAL_CONNECTIVITY_CHANGED_EVENT, LOCAL_CONNECTIVITY_HEARTBEAT_EVENT,
    LOCAL_CONNECTIVITY_SNAPSHOT_EVENT, LiveConnectionRecord, LiveConnectionWithSocket,
    LocalConnectivityHeartbeat, LocalConnectivitySnapshot, LocalDiscoveryAssociation,
    LocalDiscoveryCorroborationKind, LocalDiscoveryInferredGroup, LocalDiscoveryInterfaceGroup,
    LocalDiscoveryInterfaceKind, LocalDiscoveryPlatformSupport, LocalDiscoverySnapshot,
    LocalDiscoveryStanding, MAX_HISTORY_EVENTS_PER_REMOTE, MAX_HISTORY_EVENTS_TOTAL,
    MIN_ELIGIBLE_LOSS_PACKETS, MissingConnectionEvidence, PathInstance, PathLatencyReading,
    PathLossReading, PeerActivePath, RedactedHistoryEntry, RelayLegCarrier, RemoteAttemptDetail,
    RemoteConnectivitySnapshot, RemoteDiagnosticReason, ServingForwardingWarning, ServingPathKind,
    SubscriptionKind, TailscaleAddressMatch, TailscaleAttribution, TailscalePeerCarrier,
    TailscaleRouteKind, TailscaleStatusStanding, TrafficRateReading, TrafficRateSampler,
    TransportByteCounters, UDP_DID_NOT_ANSWER, UdpBindStatus, WayCheck, classify_subscription_path,
    format_bytes_per_sec, format_check_age, format_elapsed_age,
};
pub use direct_address::{
    DirectAddressPolicy, DirectAddressRejection, MAX_DIRECT_ADDRESSES, is_local_network_direct_ip,
};
pub use direct_hostname::{
    DirectEndpointKey, DirectHostname, DirectHostnameEndpoint, DirectIpEndpoint, DirectPorts,
    EndpointParseError, HostnameKey, HostnamePortMode, HostnameProvenance, HostnameSpec,
    IpEndpointKey, IpProvenance, MAX_DIRECT_HOSTNAMES, MAX_DNS_LABEL_BYTES,
    MAX_DNS_NAME_ASCII_BYTES, MAX_HOSTNAME_INPUT_BYTES, MAX_RELAYS, MAX_WSL_WAYS, ManualEndpoint,
    ManualIpEndpoint, StagedDirectWay, StagedOffer, StagedOfferError, StagedOfferInput, StagedWay,
    StagedWayDisplay, deduplicate_for_dialling, holdable_serving_hostname,
    holdable_serving_hostnames, parse_serving_hostname,
};
pub use network_sharing::{
    NETWORK_SHARING_SINCE, NetworkSharingState, PAIRING_SHARING_REVIEW_SINCE,
    SetNetworkSharingRequest,
};
pub use network_topology::{
    CONNECTION_CORRELATION_EXPORTER_LABEL, DEFAULT_REMOTE_DISPLAY_TARGET,
    DEFAULT_REMOTE_LATENCY_REFRESH_INTERVAL, DEFAULT_REMOTE_TOPOLOGY_DETAIL_REF_TTL,
    DEFAULT_REMOTE_TOPOLOGY_EXPIRE_AFTER, DEFAULT_REMOTE_TOPOLOGY_HEARTBEAT_INTERVAL,
    DEFAULT_REMOTE_TOPOLOGY_MAX_STAGGER_DELAY, DEFAULT_REMOTE_TOPOLOGY_STAGGER_STEP,
    DEFAULT_REMOTE_TOPOLOGY_STALE_AFTER, DEFAULT_REPORTER_BUDGET_BYTES_PER_SEC,
    DEFAULT_REPORTER_BURST_BYTES, DEFAULT_VIEWER_BUDGET_BYTES_PER_SEC, DEFAULT_VIEWER_BURST_BYTES,
    DisclosedAddress, DisclosedAddressKind, DisclosedAddressSource, DisclosedBackupEvidence,
    DisclosedBackupPath, DisclosedBackupPathDetail, DisclosedBackupState, DisclosedConnection,
    DisclosedConnectionDetail, DisclosedConnectionDetailRequest, DisclosedConnectionRef,
    DisclosedConnectionState, DisclosedConnectivity, DisclosedDiagnosticReason, DisclosedDirection,
    DisclosedHistoryEvent, DisclosedInterface, DisclosedInterfaceKind, DisclosedLatencyReading,
    DisclosedLatencyState, DisclosedObservationKind, DisclosedOptionalObservation, DisclosedPath,
    DisclosedPathDetail, DisclosedPathKind, DisclosedRelationship, DisclosedRelayLegCarrier,
    DisclosedTransitionKind, NETWORK_TOPOLOGY_CHANGED_EVENT,
    NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH, NETWORK_TOPOLOGY_CORRELATION_SINCE,
    NETWORK_TOPOLOGY_DETAILS_SINCE, NETWORK_TOPOLOGY_EVENTS_PATH, NETWORK_TOPOLOGY_HEARTBEAT_EVENT,
    NETWORK_TOPOLOGY_LATENCY_AND_HISTORY_SINCE, NETWORK_TOPOLOGY_LIVE_CONNECTIONS_SINCE,
    NETWORK_TOPOLOGY_PATH, NETWORK_TOPOLOGY_SINCE, NETWORK_TOPOLOGY_SNAPSHOT_EVENT,
    NETWORK_TOPOLOGY_WITHDRAWN_EVENT, NetworkTopologyEvent, NetworkTopologyHeartbeat,
    NetworkTopologySnapshot, NetworkTopologyWithdrawalReason, NetworkTopologyWithdrawn,
    REMOTE_NETWORK_TOPOLOGY_CHANGED_EVENT, REMOTE_NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH,
    REMOTE_NETWORK_TOPOLOGY_EVENTS_PATH, REMOTE_NETWORK_TOPOLOGY_PATH,
    REMOTE_NETWORK_TOPOLOGY_SNAPSHOT_EVENT, RemoteConnectionDetailRequest,
    RemoteConnectionDetailResponse, RemoteConnectionDetailStatus, RemoteNetworkTopologySnapshot,
    RemoteTopologyReport, ReporterCoverage, ReporterCoverageState, TopologyUpdatePriority,
    classify_topology_change, format_correlation_id, has_latency_refresh_delta,
    snapshots_structurally_equal,
};
pub use workspace_paths::{MANAGED_WORKTREE_DIRECTORY, PathStyle, WorkspacePaths};

/// The protocol version this build speaks: stated on every request a Peer
/// makes of a Serving Server and on every answer that Server gives, and
/// moved with every change to the wire (ADR-0078).
pub const PROTOCOL_VERSION: u32 = 188;

/// The first protocol version whose issue listings take
/// [`IssueFilter::mentions`] and [`IssueFilter::sort`]: a Server speaking an
/// older one passes both over in silence, so a Client reading one leaves out
/// what it would list in their place.
pub const ISSUE_MENTIONS_AND_SORT_SINCE: u32 = 145;

/// The first protocol version whose Grants hold `forge:read` and
/// `forge:write`: a Server speaking an older one serves nothing of GitHub, and
/// what it grants is read by [`StatedGrant::grant_spoken_at`].
pub const FORGE_CAPABILITIES_SINCE: u32 = 145;

/// The oldest protocol version this build still speaks with across a
/// Pairing: a Peer or a Serving Server stating one at or above it is
/// accepted, and one stating less is refused as behind (ADR-0078). Raising
/// it is a deliberate, recorded act, made only where a change to the wire
/// cannot be made by addition: it last rose at the Phase 1 dynamic direct
/// addressing and LAN discovery cutover (Spec #1168, ADRs 0119–0120, #1177).
/// The loopback wire is not held to it: a machine's own Client and Server
/// match [`PROTOCOL_VERSION`] exactly.
pub const PROTOCOL_FLOOR: u32 = 151;

/// Whether a count is none, which a field holding one leaves unsaid.
#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_zero(count: &usize) -> bool {
    *count == 0
}

mod acp_providers;
mod acp_registry;
mod attachment;
mod brokered;
mod divided_usage;
mod forge;
mod forge_withheld;
mod git_actions;
mod grant;
mod issues;
mod landing_memory;
mod pair_back;
mod pictures;
mod posture_level;
mod provider_inventory;
mod pull_requests;
mod reading;
mod references;
mod relay;
mod remote_url;
mod source_control;
mod standing;
mod usage_metrics;
mod visual_preview;
mod workflows;
pub use crate::approval::{Approval, ApprovalOutcome, ApprovalSubject, CommandAction, Decision};
pub use crate::questionnaire::{
    Answer, Question, QuestionAnswer, QuestionChoice, Questionnaire, QuestionnaireOutcome,
    QuestionnaireSubmission,
};
pub use acp_providers::*;
pub use acp_registry::*;
pub use attachment::*;
pub use brokered::*;
pub use divided_usage::DividedUsage;
pub use file_change_diffs::*;
pub use forge::*;
pub use git_actions::*;
pub use grant::{
    AwaitAllowedQuery, PeerCapability, PeerGrant, PeerGrantPreset, PeerRefusal, PostureCeiling,
    StatedGrant, UpdatePeerRequest,
};
pub use identity::*;
pub use issues::*;
pub use landing_memory::*;
pub use pair_back::*;
pub use pictures::*;
pub use posture_level::{PostureColumn, PostureLevel};
pub use provider_inventory::*;
pub use pull_requests::*;
pub use reading::*;
pub use references::*;
pub use relay::*;
pub use remote_url::RemoteUrl;
pub use source_control::*;
pub use standing::{
    SessionStanding, StandingReading, Waiting, counted_subagents, waiting_for_subagents,
};
pub use usage_metrics::*;
pub use visual_preview::*;
pub use workflows::*;

/// Set to "1" on an authenticated local event stream held by an open app.
pub const APP_EVENTS_HEADER: &str = "x-shaman-app";

/// The response header naming a [`SessionError`]'s code beside its body, so
/// an answer that carries no body, such as one to a `HEAD`, still says why it
/// was refused.
pub const SESSION_ERROR_CODE_HEADER: &str = "x-shaman-error-code";

/// What a reader is told of a Server older than what was asked of it: one
/// that knows no such route, or no such kind of value as a request named
/// (ADR-0078). It says which side to update.
pub const TOO_OLD_FOR_THIS: &str = "That server is too old for this; update Shaman there";

/// What a client is told when it sends back an Approval Posture it could not
/// read — the fallback it reads a newer side's posture as — rather than one
/// it chose (ADR-0093). It says which side to update.
pub const CLIENT_TOO_OLD_FOR_THIS_POSTURE: &str =
    "Update Shaman on this client to change this provider's approval posture.";
pub const SERVER_SHUTDOWN_EVENT: &str = "server_shutdown";
pub const SETTINGS_SNAPSHOT_EVENT: &str = "settings_snapshot";
pub const MODEL_CATALOG_EVENT: &str = "model_catalog";
/// How the Serving listener stands, pushed to the Server's own Clients.
pub const SERVING_LISTENER_EVENT: &str = "serving_listener";
/// Live direct TCP addresses observed by the Serving listener's read-only
/// monitor, pushed to the Server's own Clients as a JSON array of socket
/// addresses on every connect and whenever they change so open invites detect
/// staleness passively.
pub const SERVING_DIRECT_ADDRESSES_EVENT: &str = "serving_direct_addresses";
/// Whether the Server has been onboarded, pushed to the Server's own Clients
/// after how its Serving listener stands on every connect, and again the
/// moment a Client marks it so, so each closes the Onboarding it offered.
pub const ONBOARDED_EVENT: &str = "onboarded";
/// The Remotes the Server is paired with, as its `GET /v1/pairing/remotes`
/// answers them but for a Pairing still being made: pushed to the Server's
/// own Clients on every connect, and again whenever one is gained, renamed,
/// removed or otherwise changes, so every Client hears of a change whichever
/// Client or command made it.
pub const REMOTES_EVENT: &str = "remotes";
/// The Peers the Server has enrolled, as its `GET /v1/pairing/peers` answers
/// them: pushed to the Server's own Clients on every connect, and again
/// whenever one is enrolled, removed or withdraws, is given another Grant, is
/// found behind or no longer so, or comes or goes. One merely heard from again
/// is no news, so what is pushed says when each was last seen as of then.
pub const PEERS_EVENT: &str = "peers";
/// The fingerprint of the Server's own identity key, as a JSON string: pushed
/// to the Server's own Clients once a connection, ahead of its Remotes where
/// the Server has made its key as the Client connects, and otherwise as soon
/// as it makes one. Another Server names this one by it, so a
/// Client reading that Server's tree knows a Session there is on its own
/// Server. The stream it rides is refused to Peers.
pub const OWN_KEY_EVENT: &str = "own_key";
pub const SKILL_CATALOG_UPDATED_EVENT: &str = "skill_catalog_updated";
pub const SESSION_CATALOG_SNAPSHOT_EVENT: &str = "session_catalog_snapshot";
pub const SESSION_CATALOG_UPDATED_EVENT: &str = "session_catalog_updated";
/// The Server's Workspace listing, as its `GET /v1/workspaces` answers it:
/// pushed on the Session catalog stream after the Model Catalog on every
/// connect, and again whenever what it lists moves, so a Client holds each
/// Server's listing before it asks for one (ADR 0052).
pub const WORKSPACE_LISTING_EVENT: &str = "workspace_listing";
pub const SESSION_SNAPSHOT_EVENT: &str = "session_snapshot";
pub const SESSION_UPDATED_EVENT: &str = "session_updated";
pub const SUBAGENT_TREE_SNAPSHOT_EVENT: &str = "subagent_tree_snapshot";
pub const SUBAGENT_TREE_UPDATED_EVENT: &str = "subagent_tree_updated";

macro_rules! session_identity {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
        #[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }

            pub const fn from_uuid(value: Uuid) -> Self {
                Self(value)
            }

            pub const fn as_uuid(self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
            }
        }
    };
}

session_identity!(SessionId);
session_identity!(PromptId);
session_identity!(TurnId);
session_identity!(MessageId);
session_identity!(ActivityId);
session_identity!(AgentSelectionOperationId);
session_identity!(ViewSessionOperationId);

session_identity!(QuestionnaireId);
session_identity!(ApprovalId);
session_identity!(ActId);

macro_rules! named_identity {
    ($name:ident) => {
        #[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
        #[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
            }
        }
    };
}

named_identity!(AgentId);
named_identity!(ProviderId);

/// The IDs of the Providers Shaman builds in, each reserved to it: no ACP
/// Provider may take one (ADR-0091).
pub const NATIVE_PROVIDER_IDS: [&str; 3] = ["codex", "copilot", "claude"];

/// Provider IDs order by their spelling, which is the order ACP Providers are
/// listed in after the Native ones (ADR-0091).
impl Ord for ProviderId {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}

impl PartialOrd for ProviderId {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl ProviderId {
    /// Whether this is the ID of one of the Providers Shaman builds in,
    /// which no ACP Provider may take.
    pub fn is_native(&self) -> bool {
        NATIVE_PROVIDER_IDS.contains(&self.as_str())
    }
}
named_identity!(ModelId);
named_identity!(ModelOptionId);

impl ModelId {
    /// The Model a Provider's `name` for one names, trimmed, or none where
    /// the name is blank: the one test of whether a Provider named a Model.
    pub fn named(name: &str) -> Option<Self> {
        let name = name.trim();
        (!name.is_empty()).then(|| Self::new(name))
    }
}
named_identity!(ModelOptionChoiceId);
named_identity!(SkillId);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum ModelAvailability {
    Available,
    Unavailable,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum ModelOptionRole {
    ReasoningEffort,
    Speed,
    Context,
    Verbosity,
    /// A Routing Tier. It always goes by [`ROUTING_TIER_OPTION_ID`], so what
    /// reads a Selection can tell one with no catalog at hand.
    RoutingTier,
    Other,
    /// An ACP Provider's `mode`, whatever its values mean to that Provider:
    /// a persona to one, how far it asks before acting to another. Since
    /// some of its values relax what a Provider asks permission for, only
    /// the user chooses one (ADR-0093).
    Mode,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl ModelOptionRole {
    /// Whether only the user may choose this option: an Agent is neither
    /// offered it nor able to name it, whatever else it may choose, and an
    /// Errand never runs under it.
    pub fn is_the_users_alone(self) -> bool {
        matches!(self, Self::RoutingTier | Self::Mode)
    }
}

/// The identity of the Model Option every Provider's Routing Tier goes by.
pub const ROUTING_TIER_OPTION_ID: &str = "routing_tier";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModelOptionChoice {
    pub id: ModelOptionChoiceId,
    pub label: String,
    pub description: Option<String>,
    pub availability: ModelAvailability,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelOptionKind {
    Select {
        choices: Vec<ModelOptionChoice>,
        default: ModelOptionChoiceId,
    },
    Toggle {
        default: bool,
    },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModelOptionDescriptor {
    pub id: ModelOptionId,
    pub label: String,
    pub description: Option<String>,
    pub role: ModelOptionRole,
    pub kind: ModelOptionKind,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModelDescriptor {
    pub provider: ProviderId,
    pub id: ModelId,
    pub display_name: String,
    pub description: String,
    pub is_default: bool,
    pub availability: ModelAvailability,
    pub options: Vec<ModelOptionDescriptor>,
    /// What else the Provider publishes about the Model, for a reader choosing
    /// between Models. Every part is optional: a Provider fills what it knows.
    pub details: ModelDetails,
}

/// What a Provider publishes about a Model beyond its name and Model Options:
/// its prices, how much it holds, and the Model Advisories the Provider asks a
/// reader be shown.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModelDetails {
    /// Where the Model's price stands relative to the Provider's other Models.
    pub price_category: Option<ModelPriceCategory>,
    /// The largest context window the Model offers, in tokens.
    pub context_window_tokens: Option<u64>,
    /// The most tokens the Model writes in one response.
    pub output_limit_tokens: Option<u64>,
    /// Whether the Model accepts images in a prompt.
    pub accepts_images: Option<bool>,
    pub prices: Option<ModelPrices>,
    /// What the Provider asks be shown beside the Model, warnings first.
    pub advisories: Vec<ModelAdvisory>,
    /// The concrete Model the Provider runs this one as today, where its id
    /// names some other Model, so work reported under the concrete Model's id
    /// can be named as the catalog names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_model: Option<ModelId>,
}

impl ModelDetails {
    /// Whether any Model Advisory is one a reader should see before choosing
    /// the Model.
    pub fn has_warning(&self) -> bool {
        self.advisories
            .iter()
            .any(|advisory| advisory.severity == ModelAdvisorySeverity::Warning)
    }
}

/// A Model's price relative to the Provider's other Models.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum ModelPriceCategory {
    Low,
    Medium,
    High,
    VeryHigh,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// A Model's token prices in the Provider's own unit, one tier per context
/// tier the Model offers.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModelPrices {
    /// What a price counts, as the Provider names it, e.g. `AI Credits`.
    pub unit: String,
    /// How many tokens one price buys.
    pub per_tokens: u64,
    pub tiers: Vec<ModelPriceTier>,
}

/// The prices of one context tier, named as the Model's Context option names
/// it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModelPriceTier {
    pub label: String,
    /// The most prompt tokens the tier admits.
    pub max_prompt_tokens: Option<u64>,
    pub input: Option<ModelPrice>,
    pub output: Option<ModelPrice>,
    pub cache_read: Option<ModelPrice>,
    pub cache_write: Option<ModelPrice>,
    /// The price of writing a cache that lives an hour rather than the
    /// Provider's default lifetime.
    pub cache_write_1h: Option<ModelPrice>,
}

/// One price in millionths of its unit, so the catalog keeps exact equality
/// while carrying the fractional prices Providers publish.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct ModelPrice(u64);

impl ModelPrice {
    const MICROS_PER_UNIT: f64 = 1_000_000.0;

    /// Admits a Provider's price, rejecting non-finite, negative, and
    /// unrepresentable values.
    pub fn from_units(units: f64) -> Option<Self> {
        if !units.is_finite() || units < 0.0 || units > u64::MAX as f64 / Self::MICROS_PER_UNIT {
            return None;
        }
        Some(Self((units * Self::MICROS_PER_UNIT).round() as u64))
    }

    pub fn as_units(self) -> f64 {
        self.0 as f64 / Self::MICROS_PER_UNIT
    }
}

/// Something a Provider asks be shown beside a Model: a data-retention
/// warning, an advisory of its own, a promotion, or why the Model cannot be
/// chosen.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModelAdvisory {
    pub severity: ModelAdvisorySeverity,
    pub title: Option<String>,
    /// The Model Advisory itself, as Markdown.
    pub text: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum ModelAdvisorySeverity {
    /// Shown before the reader chooses the Model, and marked in the list.
    Warning,
    Info,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AgentSelectionMaterializationError {
    MissingOption { option: ModelOptionId },
    DuplicateOption { option: ModelOptionId },
    UnknownOption { option: ModelOptionId },
    InvalidOptionValue { option: ModelOptionId },
}

impl fmt::Display for AgentSelectionMaterializationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingOption { option } => {
                write!(formatter, "Model Option `{option}` is missing")
            }
            Self::DuplicateOption { option } => {
                write!(
                    formatter,
                    "Model Option `{option}` is selected more than once"
                )
            }
            Self::UnknownOption { option } => {
                write!(formatter, "Model Option `{option}` is unknown")
            }
            Self::InvalidOptionValue { option } => {
                write!(
                    formatter,
                    "Model Option `{option}` has no such available value"
                )
            }
        }
    }
}

impl std::error::Error for AgentSelectionMaterializationError {}

impl ModelDescriptor {
    /// The Selection this Model starts from. It names no option only the user
    /// may choose, since naming none leaves that to the Provider's own default.
    pub fn default_agent_selection(&self) -> AgentSelection {
        AgentSelection {
            provider: self.provider.clone(),
            model: self.id.clone(),
            options: self
                .options_for_an_agent()
                .map(ModelOptionDescriptor::default_selection)
                .collect(),
        }
    }

    /// The options anyone but the user may choose.
    pub fn options_for_an_agent(&self) -> impl Iterator<Item = &ModelOptionDescriptor> {
        self.options
            .iter()
            .filter(|option| !option.role.is_the_users_alone())
    }

    /// Whether the option `option` names is one only the user may choose on
    /// this Model: a Routing Tier, which its ID alone says, whether this
    /// Model offers one or not, or an option this Model lists under a role
    /// only the user chooses, whatever ID its Provider gives it.
    pub fn leaves_to_the_user(&self, option: &str) -> bool {
        option == ROUTING_TIER_OPTION_ID
            || self
                .options
                .iter()
                .any(|offered| offered.id.as_str() == option && offered.role.is_the_users_alone())
    }

    /// This Model as it is offered wherever only an Agent or an Errand will run
    /// what is chosen: with no option only the user may choose for a Turn of
    /// their own.
    pub fn without_the_users_own_options(mut self) -> Self {
        self.options
            .retain(|option| !option.role.is_the_users_alone());
        self
    }

    pub fn materialize_agent_selection(
        &self,
        current: Option<&AgentSelection>,
    ) -> Result<AgentSelection, AgentSelectionMaterializationError> {
        let Some(current) = current
            .filter(|selection| selection.provider == self.provider && selection.model == self.id)
        else {
            return Ok(self.default_agent_selection());
        };
        let options = self
            .options
            .iter()
            // An option only the user chooses may go unchosen: an Agent's Selection and one
            // from before the option was on offer name none.
            .filter(|descriptor| {
                !descriptor.role.is_the_users_alone()
                    || current
                        .options
                        .iter()
                        .any(|selection| selection.id == descriptor.id)
            })
            .map(|descriptor| {
                let mut matching = current
                    .options
                    .iter()
                    .filter(|selection| selection.id == descriptor.id);
                let selection = matching.next().ok_or_else(|| {
                    AgentSelectionMaterializationError::MissingOption {
                        option: descriptor.id.clone(),
                    }
                })?;
                if matching.next().is_some() {
                    return Err(AgentSelectionMaterializationError::DuplicateOption {
                        option: descriptor.id.clone(),
                    });
                }
                if !descriptor.value_is_available(&selection.value) {
                    return Err(AgentSelectionMaterializationError::InvalidOptionValue {
                        option: descriptor.id.clone(),
                    });
                }
                Ok(selection.clone())
            })
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(selection) = current.options.iter().find(|selection| {
            !self
                .options
                .iter()
                .any(|descriptor| descriptor.id == selection.id)
        }) {
            return Err(AgentSelectionMaterializationError::UnknownOption {
                option: selection.id.clone(),
            });
        }
        Ok(AgentSelection {
            provider: self.provider.clone(),
            model: self.id.clone(),
            options,
        })
    }
}

impl ModelOptionDescriptor {
    /// This option at its default.
    pub fn default_selection(&self) -> ModelOptionSelection {
        ModelOptionSelection {
            id: self.id.clone(),
            value: match &self.kind {
                ModelOptionKind::Select { default, .. } => ModelOptionValue::Select {
                    choice: default.clone(),
                },
                ModelOptionKind::Toggle { default } => {
                    ModelOptionValue::Toggle { enabled: *default }
                }
                ModelOptionKind::Unknown => ModelOptionValue::Unknown,
            },
        }
    }

    fn value_is_available(&self, value: &ModelOptionValue) -> bool {
        match (&self.kind, value) {
            (ModelOptionKind::Toggle { .. }, ModelOptionValue::Toggle { .. }) => true,
            (ModelOptionKind::Select { choices, .. }, ModelOptionValue::Select { choice }) => {
                choices.iter().any(|candidate| {
                    candidate.id == *choice
                        && candidate.availability == ModelAvailability::Available
                })
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelOptionValue {
    Select {
        choice: ModelOptionChoiceId,
    },
    Toggle {
        enabled: bool,
    },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// Why a Provider cannot be used right now. Each reason names a condition the
/// user fixes outside Shaman — installing the Provider's CLI, signing in to it,
/// or moving to a version Shaman speaks — which the next catalog refresh
/// re-evaluates. What the user does about it is the Provider's to say, so it
/// travels beside the reason rather than being derived from it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum ProviderUnavailability {
    NotInstalled,
    NotSignedIn,
    IncompatibleVersion,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl ProviderUnavailability {
    /// The reason as a client states it to the user.
    pub fn label(self) -> &'static str {
        match self {
            Self::NotInstalled => "not installed",
            Self::NotSignedIn => "not signed in",
            Self::IncompatibleVersion => "incompatible version",
            Self::Unknown => "unavailable",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProviderCatalogStatus {
    Fresh,
    /// The Provider remains usable, but its environment has a compatibility
    /// condition worth fixing. Models stay selectable; this is guidance, not
    /// Provider Unavailability.
    Warning {
        message: String,
    },
    Refreshing,
    Stale {
        message: String,
    },
    Failed {
        message: String,
    },
    /// The Provider cannot be used at all until the user fixes `reason`
    /// outside Shaman. Whatever Models the catalog still holds stay listed so
    /// the Provider keeps its place, but none of them may be selected.
    Unavailable {
        reason: ProviderUnavailability,
        message: String,
        /// What the user does outside Shaman to clear `reason`, as the
        /// Provider's own Availability check names it — the page to install
        /// its CLI from, the command that signs in to it — since only that
        /// check knows what it looked for. An imperative the user can follow
        /// as written, such as "run `copilot login`".
        fix: String,
    },
    /// The user turned this Provider off, so Shaman never consulted it: it lists
    /// no Models because none were asked for, and it reports no condition
    /// because none was looked for.
    ///
    /// Deliberately a sibling of `Unavailable` rather than a fourth
    /// [`ProviderUnavailability`] reason. That enum's contract is a condition
    /// the user fixes *outside* Shaman and which the next catalog refresh
    /// re-evaluates; Enablement is neither — it is a Setting the user changes
    /// inside Shaman and it takes effect on the next settings snapshot. Folding
    /// it in would make that enum's own documentation false and would wire
    /// recovery through a refresh Enablement does not need.
    ///
    /// Like `Unavailable`, it outranks every other status — a refresh
    /// notionally in flight included — because nothing about a Provider Shaman
    /// never consulted may be offered.
    Disabled,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProviderModelCatalog {
    pub provider: ProviderId,
    /// The Provider's name as the user reads it, declared by its runtime —
    /// "Codex" rather than `codex`. Rides the catalog so a client showing what
    /// the catalog holds prints the runtime's own name for a Provider without
    /// having to ask what the runtimes are.
    pub display_name: String,
    pub models: Vec<ModelDescriptor>,
    pub status: ProviderCatalogStatus,
    /// The Approval Posture this Server's Settings currently give for this
    /// Provider, where the Provider has one. Carried on the catalog so a
    /// Client looking at a Remote can show what its Setting would give
    /// without reading any other of its Settings. Absent from a Server older
    /// than this field, or for a Provider with no Approval Posture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_posture: Option<ApprovalPosture>,
    /// Which kind of Provider this is. Every Server at or above the floor
    /// says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ProviderKind>,
    /// What this Provider can do, as its runtime declares it, so a Client
    /// offers only what the Server would honor. Every Server at or above the
    /// floor says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<ProviderCapabilities>,
}

/// Which kind of Provider one is: one of the three Shaman builds in, or one
/// it speaks the Agent Client Protocol with (ADR-0091).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// Codex, Copilot, or Claude, each with a runtime of its own.
    Native,
    /// An ACP Provider, spoken with over the Agent Client Protocol.
    Acp,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// What a Provider can do beyond running Turns, as its runtime declares it.
/// Each field a side names none of reads as its [`Default`], so a newer side
/// adding one leaves an older reader's answer standing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct ProviderCapabilities {
    /// Whether one of its working Subagents can be stopped on its own,
    /// leaving the rest of the Session running.
    pub supports_subagent_stop: bool,
    /// How far it compacts a Session's context on request.
    pub manual_compaction: ManualCompaction,
    /// Whether it says, when asked, what occupies a Session's context.
    pub offers_context_breakdown: bool,
    /// Whether a Prompt may steer one of its Turns already running.
    pub supports_steer: bool,
    /// Whether one of its Sessions may Move to another Execution Directory.
    pub supports_move: bool,
    /// Whether a Prompt to it may carry image Attachments.
    pub supports_image_attachments: bool,
}

/// The one place each capability's default is said: what a side naming
/// none of it is taken to mean, which is what every Native Provider has.
impl Default for ProviderCapabilities {
    fn default() -> Self {
        Self {
            supports_subagent_stop: false,
            manual_compaction: ManualCompaction::Unsupported,
            offers_context_breakdown: false,
            supports_steer: true,
            supports_move: true,
            supports_image_attachments: true,
        }
    }
}

/// How far a Provider compacts a Session's context when the user asks, which
/// `/compact` needs of it. Every Provider compacts when it chooses to; this
/// says whether it also does so on request, and whether it then takes the
/// user's instructions on what the summary should keep.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum ManualCompaction {
    /// It compacts only when it chooses, so a request is refused rather than
    /// left waiting on nothing.
    #[default]
    Unsupported,
    /// It compacts when asked, though it takes no instructions on what the
    /// summary should keep, so a request carrying any is refused rather than
    /// having them dropped.
    Supported,
    /// It compacts when asked, and keeps what the user's instructions say
    /// the summary should.
    WithInstructions,
    /// A level this build does not know, from a side newer than it. A reader
    /// refuses nothing for it, leaving the Server that declared it to say.
    #[serde(other)]
    Unknown,
}

impl ManualCompaction {
    /// Whether it compacts when asked, where this build can say: a level it
    /// does not know is taken to, so the Server that declared it answers.
    pub const fn is_supported(self) -> bool {
        !matches!(self, Self::Unsupported)
    }

    /// Whether a request may carry instructions for the summary, where this
    /// build can say: a level it does not know is taken to, so the Server
    /// that declared it answers.
    pub const fn takes_instructions(self) -> bool {
        matches!(self, Self::WithInstructions | Self::Unknown)
    }

    /// What this capability alone refuses a Compaction request for, carrying
    /// instructions or not: the one question the server answers before it
    /// begins a Turn and a client before it sends anything, so the two never
    /// disagree.
    pub const fn refusal(self, with_instructions: bool) -> Option<ManualCompactionRefusal> {
        if !self.is_supported() {
            Some(ManualCompactionRefusal::Unsupported)
        } else if with_instructions && !self.takes_instructions() {
            Some(ManualCompactionRefusal::InstructionsUnsupported)
        } else {
            None
        }
    }
}

/// Why a Provider's declared [`ManualCompaction`] refuses a request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManualCompactionRefusal {
    /// The Provider compacts only when it chooses to.
    Unsupported,
    /// The request carries instructions for the summary, and the Provider
    /// takes none.
    InstructionsUnsupported,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModelCatalog {
    pub providers: Vec<ProviderModelCatalog>,
}

impl ModelCatalog {
    /// The Model `model` as the catalog lists it under `provider`, where it
    /// does.
    pub fn model(&self, provider: &ProviderId, model: &ModelId) -> Option<&ModelDescriptor> {
        self.providers
            .iter()
            .filter(|catalog| catalog.provider == *provider)
            .flat_map(|catalog| &catalog.models)
            .find(|descriptor| descriptor.id == *model)
    }

    /// The catalog row naming the Actual Model `model` under `provider`, by
    /// [`actual_model_row`].
    pub fn actual_model(&self, provider: &ProviderId, model: &ModelId) -> Option<&ModelDescriptor> {
        actual_model_row(
            self.providers
                .iter()
                .filter(|catalog| catalog.provider == *provider)
                .flat_map(|catalog| &catalog.models),
            model,
        )
    }
}

/// The row among `rows` naming the Actual Model `model`: the row listed as
/// it, or else, among the rows other than the default that resolve to it,
/// the one with the shortest id — the base row, ahead of those naming a
/// variant of it — and the first listed of those. The default's name says
/// how a Model was chosen rather than what ran. Every surface naming a
/// Model that ran names it by this rule, so a Transcript and Usage Metrics
/// agree.
pub fn actual_model_row<'a>(
    rows: impl Iterator<Item = &'a ModelDescriptor> + Clone,
    model: &ModelId,
) -> Option<&'a ModelDescriptor> {
    rows.clone()
        .find(|descriptor| descriptor.id == *model)
        .or_else(|| {
            rows.filter(|descriptor| {
                !descriptor.is_default && descriptor.details.resolved_model.as_ref() == Some(model)
            })
            .min_by_key(|descriptor| descriptor.id.as_str().len())
        })
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct SessionRevision(pub u64);

impl SessionRevision {
    pub const INITIAL: Self = Self(1);

    pub fn immediately_follows(self, previous: Self) -> bool {
        previous.0.checked_add(1) == Some(self.0)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct SessionCatalogRevision(pub u64);

impl SessionCatalogRevision {
    pub const INITIAL: Self = Self(1);

    pub fn immediately_follows(self, previous: Self) -> bool {
        previous.0.checked_add(1) == Some(self.0)
    }
}

/// Where one per-tree subscription stands in the changes it has carried. It
/// counts within one subscription's life only: every connection begins with a
/// snapshot, which is authoritative whatever revision it names.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct SubagentTreeRevision(pub u64);

impl SubagentTreeRevision {
    pub const INITIAL: Self = Self(1);

    pub fn immediately_follows(self, previous: Self) -> bool {
        previous.0.checked_add(1) == Some(self.0)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct PromptOrder(pub u64);

impl PromptOrder {
    pub const INITIAL: Self = Self(1);
}

/// Milliseconds since the Unix epoch.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct SessionTimestamp(pub u64);

impl SessionTimestamp {
    /// The moment now, read the way a Session's own timestamps are stamped, so
    /// anything measuring how long ago one of them was is measuring against the
    /// same clock they were written from.
    pub fn now() -> Self {
        Self(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                .try_into()
                .unwrap_or(u64::MAX),
        )
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Workspace {
    pub id: WorkspaceId,
    /// Presentation only: identity is unchanged when a main root becomes known.
    pub path: PathBuf,
    /// Boxed because a Repository's capabilities and location outweigh the
    /// rest of the Workspace several times over, and a Workspace rides along
    /// in many enums that would otherwise all be sized to it.
    pub repository: Option<Box<Repository>>,
    pub source_control: SourceControlAvailability,
    /// The Workspace's Icon, as its Workspace Registry entry holds it: absent
    /// until a derivation lands one for good. It rides every copy of a
    /// Workspace — discovery, a listed Session, an open Session's own —
    /// because the Registry is its one source of truth (see the **Icon** and
    /// **Workspace Registry** glossary entries).
    pub icon: Option<String>,
    /// The Workspace's Description, as the same Registry entry holds it:
    /// absent until a derivation lands one or someone sets one, and carried
    /// on every copy of a Workspace for the same reason its Icon is.
    pub description: Option<WorkspaceDescription>,
    /// Why the Workspace cannot be opened now, where the Workspace listing
    /// that carried this copy could not read its directory (see the
    /// **Workspace Registry** glossary entry). A listing reads it afresh each
    /// time; no other copy of a Workspace carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<WorkspaceUnavailability>,
}

/// Why a Workspace its Server lists cannot be opened now: its directory, as
/// the listing read it, could not be read.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceUnavailability {
    /// Its directory is gone, though a Session belongs to it, which keeps
    /// it listed.
    Gone,
    /// Its directory stands but cannot be read.
    Unreadable,
    /// The directory holding its own cannot be read — moved away, not
    /// mounted, or sealed — so its own cannot be found.
    HolderUnreadable,
    /// Reading its directory did not answer in time.
    Unanswered,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl WorkspaceUnavailability {
    /// Why, in plain words, as a reader or an Agent is told it: short
    /// enough to stand whole after `Error: ` on one line of the narrowest
    /// Workspace Picker.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Gone => "its directory is gone",
            Self::Unreadable => "its directory cannot be read",
            Self::HolderUnreadable => "its parent cannot be read",
            Self::Unanswered => "its directory did not answer",
            Self::Unknown => "it cannot be used here",
        }
    }
}

impl Workspace {
    pub fn directory(path: PathBuf) -> Self {
        Self {
            id: WorkspaceId::directory(&path),
            path,
            repository: None,
            source_control: SourceControlAvailability::NotDetected,
            icon: None,
            description: None,
            unavailable: None,
        }
    }
    pub fn main_unknown(&self) -> bool {
        self.repository
            .as_ref()
            .is_some_and(|repo| matches!(repo.location, RepositoryLocation::UnknownMain))
    }
    /// Whether `named` names this Workspace, as a caller naming one by text
    /// names it: by its identity, or by the path it is presented by, each
    /// exactly as given — `atlas ` and `atlas` may be two directories.
    pub fn is_named_by(&self, named: &str) -> bool {
        self.id.0 == named || self.path == Path::new(named)
    }

    /// Whether `named` names this Workspace of another Server: by its
    /// identity, or by the very text its path is spelled in. That Server's
    /// path syntax is its own, so this machine's has no say in what names it
    /// — `/repo/a\b` and `/repo/a/b` are two directories on a Unix Remote,
    /// whatever a Windows reader's paths make of them.
    pub fn is_spelled_by(&self, named: &str) -> bool {
        self.id.0 == named || self.path.as_os_str() == std::ffi::OsStr::new(named)
    }
}

/// The Workspaces `workspaces` name, each once, in the order each is first
/// named — which is how a listing of Sessions, newest work first, offers the
/// Workspaces its Sessions work in.
pub fn distinct_workspaces<'a>(
    workspaces: impl IntoIterator<Item = &'a Workspace>,
) -> Vec<Workspace> {
    let mut distinct: Vec<Workspace> = Vec::new();
    for workspace in workspaces {
        if !distinct.iter().any(|known| known.id == workspace.id) {
            distinct.push(workspace.clone());
        }
    }
    distinct
}
impl From<PathBuf> for Workspace {
    fn from(path: PathBuf) -> Self {
        Self::directory(path)
    }
}

/// The most characters a Workspace's Description runs to, counted on it as
/// it is kept (see [`one_line_description`]): a set one running longer is
/// refused, saying so in [`description_too_long`]'s words, and a derived one
/// is cut to it. A Description is listed to Agents and drawn in a couple of
/// lines, so it stays a sentence or two.
pub const MAX_WORKSPACE_DESCRIPTION_CHARS: usize = 300;

/// A Workspace's Description as it is kept and counted: on one line, every
/// run of whitespace — line breaks included — collapsed to a single space,
/// and none at either end. The Server keeps what it is given this way and
/// measures [`MAX_WORKSPACE_DESCRIPTION_CHARS`] against the result, and a
/// Client counts what a reader writes the same way, so the two never
/// disagree about what fits. Text with nothing left once collapsed is no
/// Description at all.
pub fn one_line_description(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The sentence a Description `chars` long — counted as
/// [`one_line_description`] keeps it — is refused with, whoever refuses it.
pub fn description_too_long(chars: usize) -> String {
    format!(
        "A Description runs to at most {MAX_WORKSPACE_DESCRIPTION_CHARS} characters, and this \
         one runs to {chars}; say it in a sentence or two"
    )
}

/// The most characters a Session's Title runs to, ellipsis included, counted
/// on it as it is kept (see [`one_line_title`]). A Title the user writes
/// running longer is refused in [`title_too_long`]'s words; a derived one is
/// cut to it. Derivation asks for well under 50, so a Title reaching the cap
/// reads as a bug rather than as normal.
///
/// The ellipsis counts toward the cap here, unlike
/// `concise_remote_message`, which appends it beyond one.
/// The difference is what the cap is for: a Title is the cell a Session
/// picker draws and lays out against, so what it costs a row is the whole of
/// it, while a Provider-authored failure is only bounded against a Provider
/// that will not stop talking.
pub const MAX_TITLE_CHARS: usize = 80;

/// A Title the user wrote as it is kept and counted: on one line, every run
/// of whitespace collapsed to a single space, and none at either end — the
/// same rule, and for the same reason, as [`one_line_description`]. Text with
/// nothing left once collapsed is no Title at all.
pub fn one_line_title(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The sentence a Title `chars` long — counted as [`one_line_title`] keeps it
/// — is refused with, whoever refuses it.
pub fn title_too_long(chars: usize) -> String {
    format!("A Title runs to at most {MAX_TITLE_CHARS} characters, and this one runs to {chars}")
}

/// A sentence or two saying what a Workspace is for (see the **Description**
/// glossary entry), and whether the user or a Sidekick set it rather than an
/// Errand deriving it. A set Description stands against every later
/// derivation; a derived one only ever filled an absence.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkspaceDescription {
    pub text: String,
    pub set: bool,
}

/// The exact directory an Agent executes in, interpreted only by its owning Server.
/// It is independent of Workspace grouping, set as the Session begins, and
/// changed only by a Move.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ExecutionDirectory {
    pub path: PathBuf,
}

/// A path a Client asks its Server to interpret as a Workspace. A relative path
/// is read from `base`, or from the Server process's current directory when no
/// base is supplied.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ResolveWorkspaceRequest {
    #[serde(default)]
    pub checkout_id: Option<CheckoutId>,
    #[serde(default)]
    pub remembered_execution_directory: Option<ExecutionDirectory>,
    #[serde(default)]
    pub workspace_id: Option<WorkspaceId>,
    pub base: Option<PathBuf>,
    pub path: PathBuf,
}

/// What a Client with no directory of its own to begin in asks its own
/// Server as it opens: the Workspace most recently worked in there, resolved
/// as choosing it in the Workspace Picker would resolve it. The Server
/// answers `fallback`, a directory resolved as a path a Client names is,
/// where no Workspace a Session works in can be opened. Only a Client's own
/// Server is asked, so this crosses no Pairing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RecentWorkspaceRequest {
    pub fallback: PathBuf,
}

/// A directory a Client asks its Server to list for the Directory Browser. A
/// relative path is read from `base`, or from the Server process's current
/// directory when no base is supplied, and one beginning with `~` from the
/// Server's home; on Windows the empty path is the [`DRIVE_LIST`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ListDirectoryRequest {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<PathBuf>,
}

/// What `GET /v1/sessions` narrows its listing to, read from its query: the
/// Sessions of one Workspace, by its identity or by a directory of the
/// Server's that resolves to it, or every Session where neither is given.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ListSessionsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<PathBuf>,
}

/// What `GET /v1/session-events` reads from its query: whether to warm the
/// Model Catalog once the stream has told what it remembers of it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionCatalogQuery {
    #[serde(default)]
    pub warm_models: bool,
}

/// The path a Windows Server's drive list goes by: the empty path, which no
/// directory is ever spelled as, so a path field naming it names nothing.
/// A drive root's [`DirectoryListing`] names it as the root's parent, and a
/// [`ListDirectoryRequest`] for it is answered with the drive list itself —
/// parentless, its children the drives the Server can see — rather than with
/// the base an empty relative path would otherwise name. Only a Windows
/// Server has drives, so no other names it, and asking another for it lists
/// the base.
pub const DRIVE_LIST: &str = "";

/// One directory of a Server as the Directory Browser reads it: the root the
/// asked-for path resolved to, the root's parent, and the directories directly
/// within the root in the order the browser lists them. Only what can be
/// chosen is listed: never a file, and never a directory whose name is not
/// Unicode, since every path here crosses the wire as Unicode text and such a
/// directory could be neither named nor chosen. A root whose own path is not
/// Unicode is refused rather than listed.
///
/// On Windows a [`DRIVE_LIST`] stands above every drive root: a drive root's
/// parent is that path, and its listing has the path as its root, no parent,
/// and a child for each drive, named and spelled as its root, such as `C:\`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DirectoryListing {
    pub root: PathBuf,
    /// Absent where the root is the filesystem's own or a Windows Server's
    /// drive list; a drive root's on Windows is the [`DRIVE_LIST`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<PathBuf>,
    /// What the root itself is to source control, read as each child's is.
    pub source_control: DirectorySourceControl,
    /// Case set aside and a run of digits read as the number it spells, so
    /// `a2` comes before `a10`.
    pub children: Vec<ChildDirectory>,
}

/// A directory directly within a [`DirectoryListing`]'s root, whose name is
/// Unicode.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ChildDirectory {
    pub name: String,
    /// The root joined with `name` in the Server's own syntax, so a Client
    /// lists or chooses the directory without joining paths in a syntax it
    /// may not share.
    pub path: PathBuf,
    pub source_control: DirectorySourceControl,
    /// Whether the directory is one a file manager leaves out until asked:
    /// dot-named, or on Windows carrying the platform's hidden attribute. It
    /// is listed either way, so a Client shows or hides it without asking
    /// again.
    pub hidden: bool,
}

/// What a listed directory is to source control, read by its Server from
/// Git's metadata on disk rather than by running Git, so a listing costs one
/// directory read and one HEAD read per Repository it names.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DirectorySourceControl {
    /// Neither a Worktree's root nor a bare Repository.
    Plain,
    /// The root of a Repository's main Worktree, with the Checkout State its
    /// HEAD stands on: `None` where that could not be read from disk, which
    /// a Client marks unavailable. Only HEAD is read, so a branch is named
    /// without its commit; a detached HEAD carries its own.
    RepositoryRoot { revision: Option<CheckoutRevision> },
    /// The root of a linked Worktree, with its Checkout State as for a
    /// [`Self::RepositoryRoot`].
    LinkedWorktreeRoot { revision: Option<CheckoutRevision> },
    /// A bare Repository, which has no Worktree of its own: choosing it
    /// leaves a Worktree still to choose. It carries no Checkout State,
    /// having no Worktree to stand on one; its HEAD, which names only the
    /// branch a clone of it would start on, is read only to recognize it.
    BareRepository,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// Safe presentation metadata for one user-invocable Skill. The Provider keeps
/// every native path, command name, and configuration detail behind its own
/// runtime boundary; clients receive only this opaque identity and the words
/// they need to choose and distinguish the Skill.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkillDescriptor {
    pub id: SkillId,
    pub name: String,
    pub description: String,
    pub scope: Option<String>,
}

impl SkillDescriptor {
    /// Whether this is the very Skill `invocation` is bound to, by identity
    /// and safe metadata alike.
    pub fn identifies(&self, invocation: &SkillInvocation) -> bool {
        self.id == invocation.skill_id
            && self.name == invocation.name
            && self.scope == invocation.scope
    }
}

/// A delivery context in which a Provider can honor Skill Invocations. Initial
/// is distinct from Steer even though an initial Prompt currently enters the
/// Session store with steer delivery: Providers such as Claude support one and
/// not the other.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum SkillPromptDelivery {
    Initial,
    Queue,
    Steer,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkillCatalogCapabilities {
    /// The maximum number of distinct Skills one Prompt may invoke. None means
    /// the Provider declares no Shaman-enforced limit.
    pub max_distinct_invocations: Option<u32>,
    pub supported_deliveries: Vec<SkillPromptDelivery>,
}

/// Whether the entries in a Skill Catalog are current invocation authority.
/// Skill discovery is deliberately independent of Provider Availability: a
/// failed or stale Skill Catalog never prevents an ordinary Prompt.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SkillCatalogStatus {
    Loading,
    Fresh {
        warning: Option<String>,
    },
    Refreshing,
    Stale {
        message: String,
    },
    Unavailable {
        message: String,
    },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// The effective user-invocable Skills offered by one Provider in exactly one
/// Execution Directory. Including both identities makes crossing Provider
/// or execution contexts visible at every caller boundary.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkillCatalog {
    pub provider: ProviderId,
    pub execution_directory: ExecutionDirectory,
    pub skills: Vec<SkillDescriptor>,
    pub capabilities: SkillCatalogCapabilities,
    pub status: SkillCatalogStatus,
}

/// The client context whose current Skill Catalog it wants. The server
/// canonicalizes the Execution Directory before consulting the Provider, so spelling
/// variants of one directory cannot create separate authority domains.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkillCatalogRequest {
    pub provider: ProviderId,
    pub execution_directory: ExecutionDirectory,
}

/// The byte range of a Prompt's original UTF-8 text that stands for something
/// bound beside that text, such as the `$skill-name` a Skill Invocation was
/// written as. The end is exclusive, matching Rust string ranges.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TextSpan {
    pub start: u32,
    pub end: u32,
}

impl TextSpan {
    /// The span as byte offsets into the Prompt text.
    pub fn range(self) -> Range<usize> {
        self.start as usize..self.end as usize
    }
}

impl From<Range<usize>> for TextSpan {
    fn from(range: Range<usize>) -> Self {
        Self {
            start: range.start as u32,
            end: range.end as u32,
        }
    }
}

pub fn skill_names_equal(left: &str, right: &str) -> bool {
    left.chars()
        .flat_map(char::to_lowercase)
        .eq(right.chars().flat_map(char::to_lowercase))
}

pub fn skill_marker_matches(marker: &str, name: &str) -> bool {
    marker
        .strip_prefix('$')
        .is_some_and(|visible| skill_names_equal(visible, name))
}

/// Adds `name` to `names` unless a Skill of that name is there already.
pub fn push_skill_name_once(names: &mut Vec<String>, name: &str) {
    if !names
        .iter()
        .any(|existing| skill_names_equal(existing, name))
    {
        names.push(name.to_owned());
    }
}

/// Why a Skill Invocation has no one Skill of its name in another directory's
/// Catalog.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SkillNameMismatch {
    Missing,
    Ambiguous,
}

/// The names that kept Skill Invocations from being matched by name in another
/// directory's Catalog, each once.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UnmatchedSkills {
    missing: Vec<String>,
    ambiguous: Vec<String>,
}

impl UnmatchedSkills {
    pub fn record(&mut self, mismatch: SkillNameMismatch, name: &str) {
        let names = match mismatch {
            SkillNameMismatch::Missing => &mut self.missing,
            SkillNameMismatch::Ambiguous => &mut self.ambiguous,
        };
        push_skill_name_once(names, name);
    }

    pub fn is_empty(&self) -> bool {
        self.missing.is_empty() && self.ambiguous.is_empty()
    }

    /// These names as a composer presents a Skill: `` `$name` ``.
    pub fn as_markers(&self) -> String {
        self.reasons(|name| format!("`${name}`"))
    }

    fn reasons(&self, present: impl Fn(&str) -> String) -> String {
        let listed = |names: &[String]| names.iter().map(|name| present(name)).collect::<Vec<_>>();
        let mut reasons = Vec::new();
        if !self.missing.is_empty() {
            reasons.push(format!("missing: {}", listed(&self.missing).join(", ")));
        }
        if !self.ambiguous.is_empty() {
            reasons.push(format!("ambiguous: {}", listed(&self.ambiguous).join(", ")));
        }
        reasons.join("; ")
    }
}

impl std::fmt::Display for UnmatchedSkills {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.reasons(str::to_owned))
    }
}

/// Resolves a Skill bound in one directory against the fresh `skills` of the
/// directory it is going to.
pub fn match_skill_by_name<'a>(
    skills: &'a [SkillDescriptor],
    invocation: &SkillInvocation,
) -> Result<&'a SkillDescriptor, SkillNameMismatch> {
    // A correction made from the destination autocomplete already carries
    // destination authority. Preserve it so an ambiguous name can be resolved
    // explicitly and the general stale-binding rule remains unchanged outside
    // this exception.
    if let Some(destination) = skills.iter().find(|skill| skill.identifies(invocation)) {
        return Ok(destination);
    }
    let matches = skills
        .iter()
        .filter(|skill| skill_names_equal(&skill.name, &invocation.name))
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [destination] => Ok(destination),
        [] => Err(SkillNameMismatch::Missing),
        _ => Err(SkillNameMismatch::Ambiguous),
    }
}

/// Resolves a whole Prompt's Skills as [`match_skill_by_name`] does, answering
/// each invocation's Skill in order. All match or none do, so callers never
/// observe a partially retargeted set.
pub fn match_skills_by_name<'a>(
    skills: &'a [SkillDescriptor],
    invocations: &[SkillInvocation],
) -> Result<Vec<&'a SkillDescriptor>, UnmatchedSkills> {
    let mut destinations = Vec::with_capacity(invocations.len());
    let mut unmatched = UnmatchedSkills::default();
    for invocation in invocations {
        match match_skill_by_name(skills, invocation) {
            Ok(destination) => destinations.push(destination),
            Err(mismatch) => unmatched.record(mismatch, &invocation.name),
        }
    }
    if unmatched.is_empty() {
        Ok(destinations)
    } else {
        Err(unmatched)
    }
}

/// A safe binding between visible Prompt text and one Provider-owned Skill.
/// It deliberately carries no Provider-native identifier. Repeated markers
/// remain separate records so historical presentation preserves every marker;
/// Provider lowering may later deduplicate identities in first-appearance
/// order.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkillInvocation {
    pub skill_id: SkillId,
    pub name: String,
    pub scope: Option<String>,
    /// Where the `$skill-name` it was written as stands in the Prompt text.
    pub span: TextSpan,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModelOptionSelection {
    pub id: ModelOptionId,
    pub value: ModelOptionValue,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AgentSelection {
    pub provider: ProviderId,
    pub model: ModelId,
    pub options: Vec<ModelOptionSelection>,
}

impl ModelOptionSelection {
    /// Whether this is a Routing Tier, which its ID alone says.
    pub fn is_routing_tier(&self) -> bool {
        self.id.as_str() == ROUTING_TIER_OPTION_ID
    }
}

impl AgentSelection {
    /// The Routing Tier this Selection names, where it names one.
    pub fn routing_tier(&self) -> Option<&ModelOptionChoiceId> {
        self.options
            .iter()
            .find(|option| option.is_routing_tier())
            .and_then(|option| match &option.value {
                ModelOptionValue::Select { choice } => Some(choice),
                ModelOptionValue::Toggle { .. } => None,
                ModelOptionValue::Unknown => None,
            })
    }

    /// This Selection naming no Routing Tier, which is what anyone but the
    /// user asking for an Agent runs under.
    pub fn without_routing_tier(mut self) -> Self {
        self.options.retain(|option| !option.is_routing_tier());
        self
    }

    /// This Selection naming no option only the user may choose on `model`,
    /// by [`ModelDescriptor::leaves_to_the_user`]: what anyone but the user
    /// asking for an Agent runs under, where the catalog lists the Model it
    /// names.
    pub fn without_the_users_own_options(mut self, model: &ModelDescriptor) -> Self {
        self.options
            .retain(|selected| !model.leaves_to_the_user(selected.id.as_str()));
        self
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AgentIdentity {
    pub agent: AgentId,
    pub selection: AgentSelection,
}

/// Which kind of Client a Client is, which is what a Client Setting governing
/// one kind of Client alone declares.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClientKind {
    /// The TUI, drawn in a terminal.
    Tui,
    /// The desktop app, drawn in a window.
    Desktop,
}

/// Where a Setting applies: a Client Setting governs a client's presentation,
/// a Server Setting governs server or Provider behavior. A machine-local
/// overlay may one day tell the two apart, and is why the scope was declared
/// from day one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingScope {
    /// A Client Setting. It governs every Client that attaches to the Server
    /// unless `only` names one kind of them: a TUI Setting governs the TUI
    /// alone and a desktop Setting the desktop app alone. Which kind governs it
    /// is the declaration alone, never its key, so a Setting that comes to
    /// govern every Client needs no rename.
    Client {
        only: Option<ClientKind>,
    },
    Server,
}

impl SettingScope {
    /// A Client Setting governing every Client.
    pub const EVERY_CLIENT: Self = Self::Client { only: None };
    /// A TUI Setting.
    pub const TUI: Self = Self::Client {
        only: Some(ClientKind::Tui),
    };
    /// A desktop Setting.
    pub const DESKTOP: Self = Self::Client {
        only: Some(ClientKind::Desktop),
    };

    /// The scope's name where a Setting is described in words rather than
    /// drawn, which is what a Sidekick is told of it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Client { .. } => "client",
            Self::Server => "server",
        }
    }

    /// What a Setting of this scope governs, named as a Sidekick is told it:
    /// which kind of Client for a Client Setting, or the server.
    pub fn governs(self) -> &'static str {
        match self {
            Self::Client { only: None } => "every_client",
            Self::Client {
                only: Some(ClientKind::Tui),
            } => "tui",
            Self::Client {
                only: Some(ClientKind::Desktop),
            } => "desktop",
            Self::Server => "server",
        }
    }

    /// Whether a Client of kind `client` lists and offers a Setting of this
    /// scope: every Server Setting, since each Client changes the Server it
    /// attaches to, and a Client Setting that governs it. A reader never meets
    /// a Setting that does nothing where they sit.
    pub fn offered_to(self, client: ClientKind) -> bool {
        match self {
            Self::Client { only } => only.is_none_or(|only| only == client),
            Self::Server => true,
        }
    }

    /// Plain-English phrasing of where a Setting of this scope applies, shared
    /// by the TUI's details pane and the desktop app's per-row metadata
    /// disclosure.
    pub const fn applies_words(self) -> &'static str {
        match self {
            Self::Client { only: None } => "in every client",
            Self::Client {
                only: Some(ClientKind::Tui),
            } => "in the TUI alone",
            Self::Client {
                only: Some(ClientKind::Desktop),
            } => "in the desktop app alone",
            Self::Server => "on the server",
        }
    }
}

/// Which lightness variant a Theme paints with. `System` follows the attached
/// terminal when it can and otherwise takes the dark variant.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AppearanceMode {
    #[default]
    System,
    Dark,
    Light,
}

/// Whether the Landing includes the Shaman logo above its composer.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "PascalCase")]
pub enum LandingPage {
    #[default]
    Minimal,
    Fancy,
}

/// The default Fold posture a Session view opens with.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FoldPosture {
    #[default]
    Folded,
    Expanded,
}

/// How much Reasoning summary detail a Turn requests from Codex.
///
/// Codex resolves a Turn's summary detail as what the Turn asked for or,
/// failing that, the Model's own default — and every Model in the current
/// catalog ships that default as `none`. A Turn that states no preference
/// therefore gets Reasoning with no summary at all: nothing streams and the
/// completed block carries an empty summary. Shaman's default is `auto`, which
/// lets the Model choose how much to say.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ReasoningSummaryDetail {
    #[default]
    Auto,
    Concise,
    Detailed,
    None,
}

/// Whether a Transcript draws the Reasoning a Session stored.
///
/// Hidden is the built-in default: thinking is the agent's working-out, and a
/// Transcript leads with the work and the answer rather than the account of
/// how the agent got there. Showing it is a reader's deliberate choice.
///
/// Either way it is presentation and nothing more: the blocks keep arriving,
/// keep being stored, and keep being what a Provider was asked for, so a
/// reader who turns Reasoning on is shown every block that arrived while it
/// was off. Distinct from the `provider.codex.reasoningSummary` Setting, which
/// decides how much Reasoning a Turn asks for in the first place.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ReasoningVisibility {
    #[default]
    Hidden,
    Shown,
}

/// Whether a Transcript draws the Tool Calls a Session stored.
///
/// Shown is the built-in default: a Tool Call is work the agent did on the
/// reader's behalf, and a Transcript leads with the work. Hiding them is a
/// reader's deliberate choice of a quieter Transcript.
///
/// Either way it is presentation and nothing more: Tool Calls keep arriving
/// and keep being stored, so a reader who shows them again is shown every one
/// that arrived while they were hidden.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ToolCallVisibility {
    #[default]
    Shown,
    Hidden,
}

/// How a Transcript gathers runs of Commands, Tool Calls, and Reasoning into
/// Groups.
///
/// `Collapsed` and `Expanded` are the posture a Session view's Groups open at,
/// the way [`FoldPosture`] is for Folds: a default a view starts from, which
/// the reader then flips one Group at a time or all at once. `Off` forms no
/// Groups at all, so every Activity stands as its own row.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum GroupPosture {
    #[default]
    Collapsed,
    Expanded,
    Off,
}

/// Whether a running Command or Tool Call grows from its one-line row into a
/// live output tail on its own. `Off` keeps disclosure entirely in the reader's
/// hands; `AfterMillis` promotes one that has remained Active for that long.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CommandAutoExpand {
    #[default]
    Off,
    AfterMillis(u64),
}

impl CommandAutoExpand {
    /// The threshold offered when a reader opens the numeric surface from the
    /// off state, so enabling the behavior begins at a useful latency.
    pub const DEFAULT_MILLIS: u64 = 500;

    pub const fn after_millis(self) -> Option<u64> {
        match self {
            Self::Off => None,
            Self::AfterMillis(milliseconds) => Some(milliseconds),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
enum CommandAutoExpandDocument {
    Enabled(bool),
    AfterMillis(u64),
}

impl Serialize for CommandAutoExpand {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Off => CommandAutoExpandDocument::Enabled(false),
            Self::AfterMillis(milliseconds) => {
                CommandAutoExpandDocument::AfterMillis(*milliseconds)
            }
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CommandAutoExpand {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match CommandAutoExpandDocument::deserialize(deserializer)? {
            CommandAutoExpandDocument::Enabled(false) => Ok(Self::Off),
            CommandAutoExpandDocument::Enabled(true) => Err(serde::de::Error::custom(
                "true does not specify when Commands should expand",
            )),
            CommandAutoExpandDocument::AfterMillis(milliseconds) => {
                Ok(Self::AfterMillis(milliseconds))
            }
        }
    }
}

travels_as!(CommandAutoExpand, CommandAutoExpandDocument);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TranscriptSettings {
    /// Summarize the work of a running turn behind an expandable row.
    pub compact_progress: bool,
    pub default_fold_posture: FoldPosture,
    pub groups: GroupPosture,
    pub reasoning_visibility: ReasoningVisibility,
    pub tool_call_visibility: ToolCallVisibility,
    pub command_auto_expand: CommandAutoExpand,
    /// Whether an image Attachment is previewed as a picture where the
    /// terminal can draw one. On by default, because whether it can is probed
    /// rather than guessed; off, or where it cannot, the Attachment's dimmed
    /// line stands in for it.
    pub image_previews: bool,
}

impl Default for TranscriptSettings {
    fn default() -> Self {
        Self {
            compact_progress: true,
            default_fold_posture: FoldPosture::default(),
            groups: GroupPosture::default(),
            reasoning_visibility: ReasoningVisibility::default(),
            tool_call_visibility: ToolCallVisibility::default(),
            command_auto_expand: CommandAutoExpand::default(),
            image_previews: true,
        }
    }
}

/// Which Agent Selection derives a Session's Title and a Workspace's Icon,
/// which is also whether Shaman derives either at all.
///
/// One Setting rather than two, because two would admit a state that
/// contradicts itself — deriving turned off while a Model stands pinned for it
/// — and would give the settings panel two rows for one intent. Titles and
/// Icons share this one Setting rather than each having their own: both are
/// Provider-authored small talk asked of the same Errand Selection at the
/// same moment (Session creation), and a user who wants neither, or wants a
/// cheap Model to write both, is expressing one preference.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum DerivationErrand {
    /// The built-in default: each Session's Title, and its Workspace's Icon
    /// where it has none, are derived by the Provider that Session already
    /// uses, at that Provider's Errand Selection. A Session that has selected
    /// no Provider is left alone, because Shaman will not pick one the user did
    /// not choose.
    #[default]
    FollowSession,
    /// Shaman derives no Titles and no Icons, and makes no Provider call on its
    /// own behalf for either.
    Off,
    /// Every Session's Title, and every Workspace's Icon, is derived by this
    /// Provider and Model, whatever the Session itself uses — including a
    /// Session that uses nothing. The Selection is resolved against the live
    /// Model catalog like any other Errand Selection, so a Model that has gone
    /// gives way to that Provider's default rather than failing the Errand.
    Pinned(AgentSelection),
}

impl DerivationErrand {
    /// The word a Config Document spells this value with, and `None` for the
    /// one value no word can spell. This is the only place those words are
    /// written down: serializing reads them off here, deserializing matches
    /// against them, and anything drawing the Setting spells a named value the
    /// way a reader would have typed it.
    pub fn named(&self) -> Option<&'static str> {
        match self {
            Self::FollowSession => Some("session"),
            Self::Off => Some("off"),
            Self::Pinned(_) => None,
        }
    }
}

/// How a Config Document spells a [`DerivationErrand`]: one of the two words
/// for the values the schema names, or the Agent Selection itself for the one
/// it cannot. The Selection is written plainly rather than under a tag,
/// because a Config Document is written by hand and an Agent Selection is
/// already an object no word could be mistaken for.
#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
enum DerivationErrandDocument {
    Named(String),
    Pinned(AgentSelection),
}

impl Serialize for DerivationErrand {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match (self.named(), self) {
            (Some(word), _) => DerivationErrandDocument::Named(word.to_owned()),
            (None, Self::Pinned(selection)) => DerivationErrandDocument::Pinned(selection.clone()),
            (None, _) => unreachable!("every value but a pinned Selection has a word"),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for DerivationErrand {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match DerivationErrandDocument::deserialize(deserializer)? {
            DerivationErrandDocument::Named(word) => [Self::FollowSession, Self::Off]
                .into_iter()
                .find(|value| value.named() == Some(word.as_str()))
                .ok_or_else(|| {
                    serde::de::Error::custom(format!(
                        "{word:?} is not a way of deriving a Title or an Icon"
                    ))
                }),
            DerivationErrandDocument::Pinned(selection) => Ok(Self::Pinned(selection)),
        }
    }
}

travels_as!(DerivationErrand, DerivationErrandDocument);

/// The reader's chosen width for the Session Content Column. `Fill` uses all
/// normally padded terminal columns; `Maximum` centers a column capped at the
/// given width. A maximum is always at least 50 columns.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionContentWidth {
    Fill,
    Maximum(u64),
}

impl Default for SessionContentWidth {
    fn default() -> Self {
        Self::Maximum(80)
    }
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
enum SessionContentWidthDocument {
    Named(String),
    Maximum(u64),
}

impl Serialize for SessionContentWidth {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Fill => SessionContentWidthDocument::Named("fill".to_owned()),
            Self::Maximum(maximum) => SessionContentWidthDocument::Maximum(*maximum),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SessionContentWidth {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match SessionContentWidthDocument::deserialize(deserializer)? {
            SessionContentWidthDocument::Named(word) if word == "fill" => Ok(Self::Fill),
            SessionContentWidthDocument::Named(word) => Err(serde::de::Error::custom(format!(
                "{word:?} is not a Session Content Column width"
            ))),
            SessionContentWidthDocument::Maximum(maximum) if maximum >= 50 => {
                Ok(Self::Maximum(maximum))
            }
            SessionContentWidthDocument::Maximum(maximum) => Err(serde::de::Error::custom(
                format!("{maximum} is below the 50-column minimum"),
            )),
        }
    }
}

travels_as!(SessionContentWidth, SessionContentWidthDocument);

/// How Shaman derives a Session's Title and a Workspace's Icon.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DerivationSettings {
    pub errand: DerivationErrand,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionSettings {
    pub content_width: SessionContentWidth,
}

/// Whether a Client's Sidebar is on screen.
///
/// The Setting this spells governs only the first frame: a reader who toggles
/// the Sidebar afterwards is changing their view, not their configuration, so
/// nothing writes the choice back.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SidebarVisibility {
    #[default]
    Shown,
    Hidden,
}

/// Whether a TUI's Aside is on screen once a Session is open.
///
/// Like [`SidebarVisibility`], the Setting this spells governs only how the
/// client begins: a reader who shows or hides the Aside afterwards is changing
/// their view, not their configuration, so nothing writes the choice back.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AsideVisibility {
    #[default]
    Shown,
    Hidden,
}

/// Which Workspaces a Client's Sidebar lists.
///
/// The Setting this spells governs only the scope a Sidebar launches with: the
/// selector above the list is the reader's to move afterwards, and — as with
/// the Sidebar's own visibility — nothing writes that choice back.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SidebarScope {
    /// Every Workspace on every Server the client can reach.
    #[default]
    AllWorkspaces,
    /// Every Workspace on the reader's own Server alone.
    ThisMachine,
    /// Only the Workspace the Landing opens on.
    CurrentWorkspace,
}

/// When a Session settles on its own, having been left alone long enough.
/// `Off` leaves the settled shelf to the user's own say-so alone; `Idle`
/// settles a Session that has gone that many whole days untouched. An idle
/// threshold is always at least one day.
///
/// Nothing is stored for any of this and no clock fires for it: a client
/// derives settlement wherever it lists Sessions, from each Session's last
/// activity against this one value — so turning it off or moving the threshold
/// reclassifies every Session at once.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutoSettle {
    Off,
    Idle(u64),
}

/// How often the delegating agent hears about a quiet subagent (ADR-0126).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum SubagentInactivityTimeout {
    #[serde(rename = "off")]
    Off,
    #[serde(untagged)]
    Seconds(std::num::NonZeroU64),
}

impl SubagentInactivityTimeout {
    pub const DEFAULT_SECONDS: u64 = 300;
    pub fn seconds(self) -> Option<u64> {
        match self {
            Self::Off => None,
            Self::Seconds(seconds) => Some(seconds.get()),
        }
    }
}

impl Default for SubagentInactivityTimeout {
    fn default() -> Self {
        Self::Seconds(std::num::NonZeroU64::new(Self::DEFAULT_SECONDS).unwrap())
    }
}

/// Whether the Server Reclaims Managed Worktrees, and the age threshold used
/// by age-based rules. Orphaned Worktrees use the same switch but no age.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutoReclaim {
    Off,
    AfterDays(u64),
}

impl AutoReclaim {
    pub const MINIMUM_DAYS: u64 = 1;
}

impl Default for AutoReclaim {
    fn default() -> Self {
        Self::AfterDays(14)
    }
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
enum AutoReclaimDocument {
    Named(String),
    Days(u64),
}

impl Serialize for AutoReclaim {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Off => AutoReclaimDocument::Named("off".to_owned()),
            Self::AfterDays(days) => AutoReclaimDocument::Days(*days),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AutoReclaim {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match AutoReclaimDocument::deserialize(deserializer)? {
            AutoReclaimDocument::Named(word) if word == "off" => Ok(Self::Off),
            AutoReclaimDocument::Named(word) => Err(serde::de::Error::custom(format!(
                "{word:?} is not a Managed Worktree reclaim threshold"
            ))),
            AutoReclaimDocument::Days(days) if days >= Self::MINIMUM_DAYS => {
                Ok(Self::AfterDays(days))
            }
            AutoReclaimDocument::Days(days) => Err(serde::de::Error::custom(format!(
                "{days} is below the one-day minimum"
            ))),
        }
    }
}

travels_as!(AutoReclaim, AutoReclaimDocument);

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorktreeSettings {
    pub auto_reclaim: AutoReclaim,
    pub after_creation: AfterWorktreeCreation,
    pub new_for_issues: bool,
}

/// How the commit messages and pull requests written for the user read.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SourceControlSettings {
    pub writing_style: WritingStyle,
    /// What [`WritingStyle::CustomInstructions`] follows, kept whichever style
    /// is in force.
    pub writing_style_instructions: String,
}

/// What a commit message or a pull request written for the user follows.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum WritingStyle {
    /// How the Repository's recent commits read.
    #[default]
    RepositoryConventions,
    /// The Conventional Commits specification.
    ConventionalCommits,
    /// The user's own instructions.
    CustomInstructions,
}

/// The longest the user's own writing instructions may run, in characters.
pub const MAX_WRITING_STYLE_INSTRUCTIONS_CHARS: usize = 2_000;

/// Where the Landing stands once a Session has begun in a Worktree created
/// for it on submit.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AfterWorktreeCreation {
    /// Back where it stood when the new Worktree was asked for, so only the
    /// one Session begins there.
    #[default]
    Return,
    /// In the new Worktree, where the next Session begins too.
    Stay,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkspaceSettings {
    /// The Workspace Roots: the directories the user's work lives in, each
    /// spelled as they named it — an absolute path, or one beginning with `~`
    /// — whether or not anything is there.
    pub roots: Vec<String>,
}

impl AutoSettle {
    pub const MINIMUM_IDLE_DAYS: u64 = 1;

    /// How long a Session must go untouched to settle itself, in the
    /// milliseconds a Session's timestamps are measured in, and `None` where
    /// nothing settles itself. This is the whole of what a classifier needs, so
    /// no caller reads the days back out or asks whether settling is on.
    pub const fn idle_millis(self) -> Option<u64> {
        match self {
            Self::Off => None,
            Self::Idle(days) => Some(days.saturating_mul(24 * 60 * 60 * 1_000)),
        }
    }
}

impl Default for AutoSettle {
    fn default() -> Self {
        Self::Idle(3)
    }
}

/// How a Config Document spells an [`AutoSettle`]: the one word for the value
/// that is not a duration, or the days themselves. The same scalar shape
/// `session.contentWidth` takes, and for the same reason — the value's own
/// shape says which of the two it is, so nothing has to be written down twice.
#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
enum AutoSettleDocument {
    Named(String),
    Idle(u64),
}

impl Serialize for AutoSettle {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Off => AutoSettleDocument::Named("off".to_owned()),
            Self::Idle(days) => AutoSettleDocument::Idle(*days),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AutoSettle {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match AutoSettleDocument::deserialize(deserializer)? {
            AutoSettleDocument::Named(word) if word == "off" => Ok(Self::Off),
            AutoSettleDocument::Named(word) => Err(serde::de::Error::custom(format!(
                "{word:?} is not a way of settling a Session on its own"
            ))),
            AutoSettleDocument::Idle(days) if days >= Self::MINIMUM_IDLE_DAYS => {
                Ok(Self::Idle(days))
            }
            // A threshold of zero would settle a Session the moment its work
            // stopped, which is not leaving work alone, it is emptying the
            // active list.
            AutoSettleDocument::Idle(days) => Err(serde::de::Error::custom(format!(
                "{days} is below the one-day minimum"
            ))),
        }
    }
}

travels_as!(AutoSettle, AutoSettleDocument);

/// How many lines an active row of the Sidebar takes. Every one carries its
/// Session's Standing: three lines keep the Workspace and the Checkout State
/// beside it, two the Rail and the Standing's word, and one a mark for the
/// Standing alone.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SidebarRowDensity {
    /// Three lines.
    #[default]
    Detailed,
    /// Two lines.
    Balanced,
    /// One line: the desktop app shows the rest beside the row while the
    /// pointer rests on it, and the TUI the open Session's pull request at the
    /// foot of the Sidebar.
    Compact,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SidebarSettings {
    pub initial_visibility: SidebarVisibility,
    pub initial_width: u64,
    pub initial_scope: SidebarScope,
    pub auto_settle: AutoSettle,
    pub row_density: SidebarRowDensity,
}

impl Default for SidebarSettings {
    fn default() -> Self {
        Self {
            initial_visibility: SidebarVisibility::default(),
            initial_width: 40,
            initial_scope: SidebarScope::default(),
            auto_settle: AutoSettle::default(),
            row_density: SidebarRowDensity::default(),
        }
    }
}

/// Which of a Session's events raise a Notification: that its tree has come to
/// owe the reader an Intervention, that its latest Turn failed, and that it
/// finished.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NotificationEvents {
    /// All three.
    #[default]
    All,
    /// A Session needing the reader, and one whose Turn failed: what asks
    /// something of the reader, and not what has only finished.
    Attention,
    /// None of them.
    None,
}

/// What raises the Notifications a Client asks its operating system to show.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NotificationSettings {
    pub events: NotificationEvents,
}

/// How a Client's Aside begins, its width in the TUI alone. Both are launch
/// Settings: the Aside adopts them once, and the reader's own showing,
/// hiding, and dragging rule after that.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AsideSettings {
    pub initial_visibility: AsideVisibility,
    pub initial_width: u64,
}

impl Default for AsideSettings {
    fn default() -> Self {
        Self {
            initial_visibility: AsideVisibility::default(),
            initial_width: 40,
        }
    }
}

/// Client presentation selected independently of whichever Server the reader
/// is looking into. Theme names stay open strings because built-ins are only
/// the first source; later tickets add Themes discovered from disk.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AppearanceSettings {
    pub theme: String,
    pub mode: AppearanceMode,
    pub landing_page: LandingPage,
    pub show_icons: bool,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            theme: "panda".to_owned(),
            mode: AppearanceMode::System,
            landing_page: LandingPage::Minimal,
            show_icons: false,
        }
    }
}

/// Whether the user wants Shaman to offer a Provider at all. Every Provider
/// carries one, and built-in Native Providers default to disabled (`enabled: false`)
/// until the user turns them on during onboarding or in Settings.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CodexSettings {
    pub enabled: bool,
    pub reasoning_summary: ReasoningSummaryDetail,
    pub approval_policy: CodexApprovalPolicy,
    pub sandbox_mode: CodexSandboxMode,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "kebab-case")]
pub enum CodexApprovalPolicy {
    Untrusted,
    #[default]
    OnRequest,
    Never,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "kebab-case")]
pub enum CodexSandboxMode {
    ReadOnly,
    #[default]
    WorkspaceWrite,
    DangerFullAccess,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CopilotSettings {
    pub enabled: bool,
    pub permissions: CopilotPermissions,
    /// Whether Copilot's `auto` offers its Fusion routing tiers as a Routing
    /// Tier, and a Session may run on one (ADR 0070). Off unless the user turns
    /// it on.
    pub fusion_tiers: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "camelCase")]
pub enum CopilotPermissions {
    Ask,
    /// Copilot's assisted mode: its safety judge reviews each request, and
    /// Shaman approves the ones the judge recommends approving and asks for the
    /// rest.
    #[default]
    Auto,
    AllowAll,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// What an ACP Provider's permission requests are met with: Shaman's own
/// posture for every ACP Provider, since ACP defines none (ADR-0093).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "camelCase")]
pub enum AcpPermissions {
    /// Every permission request is raised as an Approval.
    #[default]
    Ask,
    /// Every permission request is declined, and none is raised.
    DontAsk,
    /// Every permission request is allowed, and none is raised.
    AllowAll,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl AcpPermissions {
    /// Every value this build knows, in the order a reader cycles them.
    pub const ALL: [Self; 3] = [Self::Ask, Self::DontAsk, Self::AllowAll];

    /// The value as a Config Document spells it.
    pub const fn as_wire_value(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::DontAsk => "dontAsk",
            Self::AllowAll => "allowAll",
            Self::Unknown => "unknown",
        }
    }

    /// The value in words of Shaman's own, and what choosing it means; none
    /// for a value this build does not know.
    pub const fn plain_words(self) -> Option<settings::PlainWords> {
        match self {
            Self::Ask => Some(settings::PlainWords {
                words: "Ask",
                meaning: "Asks you about every permission the provider requests",
            }),
            Self::DontAsk => Some(settings::PlainWords {
                words: "Don't ask",
                meaning: "Asks nothing, and declines every permission the provider requests",
            }),
            Self::AllowAll => Some(settings::PlainWords {
                words: "Allow all",
                meaning: "Asks nothing, and allows every permission the provider requests",
            }),
            Self::Unknown => None,
        }
    }

    /// The value after this one, in the order a reader cycles them:
    /// `ask`, `dontAsk`, `allowAll`, and round to `ask` again.
    pub fn cycled(self) -> Self {
        Self::ALL
            .iter()
            .position(|known| *known == self)
            .map_or(Self::ALL[0], |at| Self::ALL[(at + 1) % Self::ALL.len()])
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ClaudeSettings {
    pub enabled: bool,
    pub permission_mode: ClaudePermissionMode,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "camelCase")]
pub enum ClaudePermissionMode {
    Default,
    AcceptEdits,
    DontAsk,
    BypassPermissions,
    #[default]
    Auto,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl ClaudePermissionMode {
    pub const fn as_wire_value(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::DontAsk => "dontAsk",
            Self::BypassPermissions => "bypassPermissions",
            Self::Auto => "auto",
            // A mode only a newer Server knows is never launched here: Claude runs
            // under its own default.
            Self::Unknown => "default",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProviderSettings {
    pub codex: CodexSettings,
    pub copilot: CopilotSettings,
    pub claude: ClaudeSettings,
    /// What a Config Document pins under `provider.<id>` for each ID no
    /// Native Provider has, by ID, whether or not anything on this machine
    /// installs or detects that Provider (ADR-0091).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub acp: BTreeMap<ProviderId, AcpProviderSettings>,
}

/// How the serving UDP listener chooses its local port (ADR-0124, #1189).
///
/// By default (`Auto`), Shaman tries UDP on the bound TCP listener's actual
/// port and covered interfaces, then falls back to an OS-assigned port. A
/// fixed local port (`Fixed`) binds only that port with no alternate on
/// failure so router port-forwarding rules stay predictable.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ServingUdpPort {
    /// Try the bound TCP listener's actual port first, then an OS-selected port.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    /// Bind strictly to this fixed local UDP port, with no alternate on failure.
    #[serde(untagged)]
    Fixed(std::num::NonZeroU16),
}

impl ServingUdpPort {
    /// Returns the fixed local UDP port when explicitly configured, or `None`
    /// for automatic port selection.
    pub const fn fixed(self) -> Option<std::num::NonZeroU16> {
        match self {
            Self::Auto => None,
            Self::Fixed(port) => Some(port),
        }
    }
}

/// Whether the Server is Serving, and how its opt-in second listener is
/// exposed while it is. Keeping the bind address typed means malformed
/// addresses are rejected by Settings loading before anything reaches the
/// network boundary.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ServingSettings {
    /// Whether the Server accepts paired Servers at all, by whichever ways
    /// it is reached.
    pub enabled: bool,
    /// Whether, while Serving, the Server listens at addresses of its own:
    /// one way it is reached, as each Relay it Serves through is another.
    /// Off, it opens no port and is reached through its Relays alone.
    pub listener: bool,
    pub port: u16,
    /// Optional fixed local UDP port for direct HTTP/3 (`auto` by default:
    /// tries the bound TCP port first, then an OS-assigned port; ADR-0124).
    #[serde(default)]
    pub udp_port: ServingUdpPort,
    pub bind_address: IpAddr,
    /// The Relays a Config Document pins, each address written the one way a
    /// Relay's is and held once. The Relay entries follow this, and the
    /// listener never does.
    pub relays: Vec<String>,
    /// Persistent direct hostnames (`HOST` or `HOST:PORT`) offered to paired
    /// Peers while the Serving listener is open (ADR-0119, #506, #1176).
    /// Bare names follow the listener's bound port; explicit ports stay fixed.
    pub hostnames: Vec<String>,
    /// Whether this Server advertises itself for private LAN rediscovery
    /// (`_shaman._tcp.local.`) while the Serving listener is open and at least
    /// one Peer is enrolled (ADR-0120, #1176). Turning this off stops LAN
    /// advertising while leaving direct connections available.
    pub discovery: bool,
}

/// Settings describing this Server itself.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ServerSettings {
    /// A short one-line description of this machine, shared with Peers when
    /// this Server answers as a Serving Server. Empty when unset.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

/// How the Serving listener stands, as a Server tells its own Clients after
/// every connect and again as it changes: where it listens, if anywhere, and
/// why it does not where it was asked to. A Client offers this machine's own
/// addresses in an Invite only while it listens, and at the port it listens
/// on.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ListenerState {
    /// Listening nowhere, as asked: the Server is not Serving, or the
    /// listener Setting has the listener off.
    #[default]
    Off,
    /// Listening at `address`.
    Open { address: std::net::SocketAddr },
    /// Asked to listen, and listening nowhere, for `reason`: it could not
    /// open where the Serving Settings ask, it stopped on its own, or
    /// Serving itself could not start.
    Failed { reason: String },
}

impl ListenerState {
    /// Whether it listens anywhere another machine could reach it: wildcard
    /// binds offer the host's eligible interface addresses, while specific
    /// binds to loopback, link-local, multicast or broadcast reach no remote
    /// peer.
    pub fn reachable_by_others(&self) -> bool {
        match self {
            Self::Open { address } => {
                if matches!(address, std::net::SocketAddr::V6(v6) if v6.scope_id() != 0) {
                    return false;
                }
                match address.ip().to_canonical() {
                    std::net::IpAddr::V4(v4) => {
                        v4.is_unspecified()
                            || (!v4.is_loopback()
                                && !v4.is_link_local()
                                && !v4.is_multicast()
                                && !v4.is_broadcast())
                    }
                    std::net::IpAddr::V6(v6) => {
                        v6.is_unspecified()
                            || (!v6.is_loopback()
                                && !v6.is_unicast_link_local()
                                && !v6.is_multicast())
                    }
                }
            }
            Self::Off | Self::Failed { .. } => false,
        }
    }
}

/// How Shaman compacts a Session's context of its own accord.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CompactionSettings {
    pub scheduled: ScheduledCompactionSettings,
}

/// Whether Shaman begins a scheduled Compaction of an idle Session ahead of
/// its Prompt Cache lapsing (ADR 0073), and where. Off unless the user turns
/// it on, since it spends on the user's behalf without being asked in the
/// moment. Each value is read when a scheduled Compaction falls due, never
/// when it was armed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ScheduledCompactionSettings {
    pub enabled: bool,
    /// The least Lapse Penalty worth compacting a Session for: one forecast
    /// below it, or not forecast at all, is left to go cold as it is.
    pub minimum_penalty: PenaltyThreshold,
    /// Which Sessions it reaches: those not Settled, or every one.
    pub sessions: ScheduledCompactionSessions,
}

impl Default for ScheduledCompactionSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            minimum_penalty: PenaltyThreshold::DEFAULT,
            sessions: ScheduledCompactionSessions::default(),
        }
    }
}

/// Which Sessions a scheduled Compaction reaches.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ScheduledCompactionSessions {
    /// Only those that are not Settled, by the user's say-so or on their own.
    #[default]
    Active,
    /// Settled ones too.
    All,
}

/// How the Server keeps Shaman up to date (ADR-0099).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UpdateSettings {
    pub mode: UpdateMode,
}

/// What the Server does of its own accord about a newer release. Whatever
/// it is, a Client asking to check, and `shaman update`, still do.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum UpdateMode {
    /// Checks, downloads, verifies and stages an update in the background,
    /// applying it only once asked to.
    #[default]
    Auto,
    /// Checks in the background and tells its Clients, downloading and
    /// staging only once asked to.
    CheckOnly,
    /// Checks nothing in the background.
    Off,
}

/// How this Server prepares the managed preview browser and offers HTML visual
/// authoring tools, together with the client display mode for published HTML
/// visuals in the transcript.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VisualSettings {
    pub preview_browser: PreviewBrowserMode,
    /// Client display setting governing whether visible published HTML visuals
    /// load interactively automatically, wait for reader activation, or stay
    /// static stills. Independent of `preview_browser` and Mermaid.
    #[serde(default)]
    pub display: VisualDisplayMode,
}

/// Client display mode for published HTML visuals in the transcript.
///
/// Independent of the Server's `visuals.previewBrowser` authoring policy and
/// of Mermaid diagram rendering, which stays enabled in every mode.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum VisualDisplayMode {
    /// Loads visible published HTML visuals as live interactive pages
    /// automatically where the host supports isolated web views.
    #[default]
    Interactive,
    /// Shows the stored still preview until the reader activates an individual
    /// visual card.
    OnDemand,
    /// Keeps the stored still preview throughout and runs no page scripts.
    Static,
}

/// Server policy governing automatic preview browser installation and HTML
/// visual authoring eligibility. Mermaid diagrams and existing published
/// visuals remain usable in every mode.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PreviewBrowserMode {
    /// Downloads and verifies the managed preview browser on first preview,
    /// respecting low-data and metered network connections.
    #[default]
    Automatic,
    /// Uses an already-installed preview browser without downloading
    /// automatically; points to explicit setup when missing.
    Manual,
    /// Withholds HTML visual authoring tools at discovery and invocation.
    Disabled,
}

/// A dollar figure a Lapse Penalty is held against, to the cent. A Config
/// Document spells it as a number of USD, as `0.5`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct PenaltyThreshold {
    cents: u64,
}

impl PenaltyThreshold {
    /// Fifty cents: what a cold Prompt over a large context on a frontier
    /// Model costs beyond a warm one, and well past the warning's floor.
    pub const DEFAULT: Self = Self { cents: 50 };
    /// The most it holds: well past any penalty one Prompt could carry, and
    /// short of where a USD figure would stop being exact as a JSON number.
    pub const MAXIMUM_CENTS: u64 = 100_000_000;
    /// What a threshold accepts, both ends of its bound named, as a Config
    /// Document spells it.
    pub const ACCEPTS: &'static str = "a dollar amount from 0 to 1000000, to the cent";

    /// `cents`, where it is no more than [`Self::MAXIMUM_CENTS`].
    pub const fn from_cents(cents: u64) -> Option<Self> {
        if cents <= Self::MAXIMUM_CENTS {
            Some(Self { cents })
        } else {
            None
        }
    }

    pub const fn cents(self) -> u64 {
        self.cents
    }

    /// `usd`, where it is a finite amount of at least nothing given to the
    /// cent.
    pub fn from_usd(usd: f64) -> Option<Self> {
        if !usd.is_finite() || usd < 0.0 {
            return None;
        }
        let cents = usd * 100.0;
        let whole = cents.round();
        if (cents - whole).abs() > 1e-6 || whole > Self::MAXIMUM_CENTS as f64 {
            return None;
        }
        Self::from_cents(whole as u64)
    }

    pub fn as_usd(self) -> f64 {
        self.cents as f64 / 100.0
    }

    /// Whether `penalty` reaches this threshold.
    pub fn is_met_by(self, penalty: LapsePenalty) -> bool {
        penalty.nano_usd() >= self.cents.saturating_mul(NANO_USD_PER_CENT)
    }
}

/// Billionths of one USD in a cent, as a Cost and a Lapse Penalty hold it.
const NANO_USD_PER_CENT: u64 = 10_000_000;

impl Serialize for PenaltyThreshold {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_f64(self.as_usd())
    }
}

impl<'de> Deserialize<'de> for PenaltyThreshold {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let usd = f64::deserialize(deserializer)?;
        Self::from_usd(usd)
            .ok_or_else(|| serde::de::Error::custom(format!("{usd} is not {}", Self::ACCEPTS)))
    }
}

travels_as!(PenaltyThreshold, f64);

/// Whether Provider Sessions are offered the Broker: Shaman's own Tools, served
/// on the Server's loopback listener, through which an Agent reaches any
/// Provider Shaman hosts. Off means no Provider start is handed the endpoint and
/// the endpoint answers nothing; a Provider already running keeps what it was
/// handed until its next launch.
///
/// The caps bound what the Broker spawns, each read at the moment of a spawn:
/// a spawn past either is refused, naming the cap, and never queued.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BrokerSettings {
    pub enabled: bool,
    /// Whether an Agent other than a Sidekick may spawn brokered Subagents in
    /// other Workspaces and on paired Remotes, rather than in its own
    /// Workspace alone. A Sidekick may whatever this holds.
    pub cross_workspace_subagents: bool,
    /// How far an Agent may change pull requests, checks and issues on a
    /// Forge through the Broker. Read at every `tools/list` and every call,
    /// so a change reaches an Agent already at work (ADR-0112).
    #[serde(default)]
    pub forge_writes: BrokerForgeWrites,
    /// How many Sessions deep a tree may stand through the Broker, its
    /// top-level Session counting as the first: a spawn that would place its
    /// Subagent deeper is refused.
    pub max_depth: u32,
    /// How many brokered Subagents may work at once anywhere beneath one
    /// top-level Session: a spawn while that many work is refused. Native
    /// Subagents are not counted, because Shaman cannot refuse them.
    pub max_concurrent_subagents: u32,
    #[serde(default)]
    pub subagent_inactivity_timeout: SubagentInactivityTimeout,
}

impl Default for BrokerSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            cross_workspace_subagents: true,
            forge_writes: BrokerForgeWrites::Full,
            max_depth: 4,
            max_concurrent_subagents: 10,
            subagent_inactivity_timeout: SubagentInactivityTimeout::default(),
        }
    }
}

/// What an Agent may change on a Forge through the Broker (ADR-0112): its
/// pull requests, their checks, and issues. It bounds the Broker's Tools
/// alone, and never what an Agent does with a shell of its own.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "camelCase")]
pub enum BrokerForgeWrites {
    /// Everything the Broker offers to change.
    #[default]
    Full,
    /// Everything but merging a pull request and approving one.
    NoMergeOrApprove,
    /// Nothing: an Agent reads, links and watches alone. What a build does not
    /// know is read as this, since whoever said it meant to hold Agents to
    /// something.
    #[serde(other)]
    ReadOnly,
}

impl BrokerForgeWrites {
    /// The stricter of this and `other`.
    #[must_use]
    pub fn stricter(self, other: Self) -> Self {
        match (self, other) {
            (Self::ReadOnly, _) | (_, Self::ReadOnly) => Self::ReadOnly,
            (Self::NoMergeOrApprove, _) | (_, Self::NoMergeOrApprove) => Self::NoMergeOrApprove,
            (Self::Full, Self::Full) => Self::Full,
        }
    }
}

/// One way of reaching a Serving Server, as an Invite offers it and a Remote
/// remembers it. A list of ways is carried whole wherever it travels; only
/// what dials a way or shows one looks at which kind it is.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(remote = "Self", rename_all = "snake_case")]
pub enum Way {
    /// At an address of the Serving Server's own listener, dialled directly.
    Direct(std::net::SocketAddr),
    /// At a direct hostname and TCP port, resolved afresh via the OS on every
    /// dial (ADR-0119).
    Hostname { host: String, port: u16 },
    /// Through the Relay at this address, written the one way a Relay's
    /// address is, which the Serving Server Serves through: the Relay joins
    /// the redeeming Server there to the Serving Server whose identity the
    /// Invite carries and the Pairing pins, where both are logged in under
    /// one Account (ADR-0045, ADR-0046).
    Relay(String),
    /// Over a host-only Hyper-V / vsock socket between a Windows host and a
    /// WSL2 Linux distro on this machine, carrying ordinary pinned-key mutual
    /// TLS 1.3 with zero LAN exposure (ADR-0103).
    Wsl { port: u32 },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

reads_unknown_kinds!(Way);

impl std::fmt::Display for Way {
    /// How a way reads wherever one is shown: a direct way as its address,
    /// a hostname way as `host:port`, a WSL way as its vsock port, and a
    /// Relay way as the Relay's.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Direct(address) => address.fmt(formatter),
            Self::Hostname { host, port } => write!(formatter, "{host}:{port}"),
            Self::Relay(address) => write!(formatter, "Relay {address}"),
            Self::Wsl { port } => write!(formatter, "WSL vsock {port}"),
            Self::Unknown => formatter.write_str("a way this build does not know"),
        }
    }
}

/// How every Invite's string opens, a version following.
pub const INVITE_OPENING: &str = "shaman-v";

/// Whether `text` is, by how it opens, a whole Invite rather than a short code.
/// No code reads so unless it is typed in lower case with its separator and opens
/// `SHAMAN-V`, which one in some millions do and which is then only taken for the
/// Invite field.
pub fn opens_as_an_invite(text: &str) -> bool {
    text.trim_start().starts_with(INVITE_OPENING)
}

/// The whole string of an Invite. Its token redeems the Invite for whoever has
/// it, so it says nothing of itself in `Debug`, whatever holds it comes to be
/// printed by.
#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct InviteText(pub String);

impl fmt::Debug for InviteText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("InviteText(..)")
    }
}

impl From<String> for InviteText {
    fn from(invite: String) -> Self {
        Self(invite)
    }
}

impl From<&str> for InviteText {
    fn from(invite: &str) -> Self {
        Self(invite.to_owned())
    }
}

impl std::ops::Deref for InviteText {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl PartialEq<&str> for InviteText {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InviteUdp {
    pub address: std::net::SocketAddr,
    pub dual_stack: bool,
}

/// Passive loopback observations. A failed scan retains the last good addresses.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct InviteSources {
    pub addresses: Vec<std::net::SocketAddr>,
    pub scan_error: Option<String>,
    /// A failed scan can keep its last good set. An oversized set must be omitted as a whole.
    pub scan_overflow: bool,
    pub udp: Option<InviteUdp>,
    pub wsl_port: Option<u32>,
}

/// Listener coverage reviewed for selected direct ways only.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReviewedNetwork {
    pub listener: std::net::SocketAddr,
    pub udp: Option<InviteUdp>,
    pub automatic: bool,
}

/// The ways of reaching this Server its Serving user chose to offer in a
/// freshly issued Invite.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueInviteRequest {
    /// Interactive review. Zero requires no live invite, otherwise replace only this serial.
    #[serde(default)]
    pub reviewed_invite: Option<u64>,
    #[serde(default)]
    pub reviewed_network: Option<ReviewedNetwork>,
    pub ways: Vec<Way>,
    /// Persistent configured hostnames (`HOST` or `HOST:PORT`) included from
    /// `serving.hostnames` (type `6`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub configured_hostnames: Vec<String>,
    /// Explicit invite-only hostnames (`HOST` or `HOST:PORT`) added for this
    /// invite alone (type `9`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invite_only_hostnames: Vec<String>,
    /// Explicit manual direct IP endpoints (`IP:PORT` or `[IPV6]:PORT`) added
    /// for this invite alone (types `7`/`8`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manual_addresses: Vec<String>,
    /// What whoever redeems it may do here. Each part left out is as
    /// [`PeerGrantPreset::Operate`] gives it, and no Capability listed enrolls
    /// it paused.
    #[serde(flatten)]
    pub grant: StatedGrant,
    /// Whether this invite was created in a reviewed UI flow that showed the
    /// inline disclosure and local eligible-relationships preview (#1274,
    /// #1292). Unreviewed flows (`false`) stay private without `network:read`
    /// or sharing.
    #[serde(default)]
    pub network_sharing_reviewed: bool,
    /// The serving side's reviewed sharing choice (`Some(true)` / `Some(false)`
    /// when `network_sharing_reviewed` is `true`, `None` when unreviewed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_sharing: Option<bool>,
    /// Whether the user explicitly changed `network_sharing` during review
    /// (used for retained-identity preservation).
    #[serde(default)]
    pub network_sharing_explicit: bool,
    /// Whether the user explicitly changed `network:read` during review (used
    /// for retained-identity preservation).
    #[serde(default)]
    pub network_read_explicit: bool,
}

impl IssueInviteRequest {
    /// An Invite offering `ways`, whoever redeems it holding what a Peer
    /// does where nothing is said of it. Unreviewed by default (private).
    pub fn offering(ways: Vec<Way>) -> Self {
        Self {
            ways,
            reviewed_invite: None,
            reviewed_network: None,
            configured_hostnames: Vec::new(),
            invite_only_hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            grant: StatedGrant::default(),
            network_sharing_reviewed: false,
            network_sharing: None,
            network_sharing_explicit: false,
            network_read_explicit: false,
        }
    }

    /// This Invite, whoever redeems it holding `grant`.
    #[must_use]
    pub fn granting(mut self, grant: PeerGrant) -> Self {
        self.grant = grant.into();
        self
    }

    /// Marks this Invite as created through a reviewed UI flow with the given
    /// serving-side sharing choice and explicit-change flags (#1274, #1292).
    #[must_use]
    pub fn with_reviewed_sharing(
        mut self,
        share: bool,
        sharing_explicit: bool,
        network_read_explicit: bool,
    ) -> Self {
        self.network_sharing_reviewed = true;
        self.network_sharing = Some(share);
        self.network_sharing_explicit = sharing_explicit;
        self.network_read_explicit = network_read_explicit;
        self
    }
}

/// The pasteable Invite together with the ways it offers, returned by the
/// Server's local interface so a Client need not decode credential data.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssuedInvite {
    /// Effective direct endpoints and origins as encoded, for local handoff only.
    #[serde(default)]
    pub direct: Vec<StagedDirectWay>,
    pub expires_at: std::time::SystemTime,
    pub invite: InviteText,
    /// Which Invite of this Server it is, for [`InviteStanding`] to be told of.
    pub serial: u64,
    pub ways: Vec<Way>,
}

/// The event the Server's own event stream tells how its latest Invite stands
/// under: as a Client connects, once one has been issued, and as that changes.
pub const INVITE_STANDING_EVENT: &str = "invite_standing";

/// Non-secret local metadata for reviewing the removal of a bound invite.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BoundInvite {
    pub fingerprint: String,
    pub issuance: uuid::Uuid,
}

/// Public terms of a live ordinary invite. The encoded invite stays private.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LiveInvite {
    pub expires_at: std::time::SystemTime,
    pub grant: PeerGrant,
    pub ways: Vec<Way>,
    pub network: Option<ReviewedNetwork>,
    pub configured_hostnames: Vec<String>,
    pub automatic_addresses: Vec<std::net::SocketAddr>,
}

/// How the latest ordinary invite stands, plus the bound invites affected by
/// bulk removal (ADR-0066). Bound invites never supersede the ordinary invite.
/// No token or code is included.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InviteStanding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<Box<LiveInvite>>,
    /// Bound key and public issuance identifier, never the redemption secret.
    #[serde(default)]
    pub bound: Vec<BoundInvite>,
    /// The Invite this says of; `0` before any was issued. A later one than a
    /// Client is showing has replaced the one it shows.
    pub serial: u64,
    pub state: InviteState,
    /// The Peer that redeemed it, once it is [`InviteState::Spent`], so the
    /// surface showing it says who paired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redeemed_by: Option<Peer>,
}

impl InviteStanding {
    pub fn is_standing(&self) -> bool {
        self.serial != 0 && self.state == InviteState::Standing
    }
}

/// Where the latest Invite has got to.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InviteState {
    /// It can be redeemed.
    #[default]
    Standing,
    /// Nobody redeemed it in time.
    Expired,
    /// It was redeemed.
    Spent,
    /// Serving stopped, its listener moved, or every Peer was removed at once,
    /// each of which discards every Invite.
    Discarded,
}

/// Loopback listener updates distinguish a failed bind from serving being stopped.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ServingListener {
    pub listener: ListenerState,
    pub running: bool,
}

/// Whether a Server is Serving, and how its listener stands, as its user's own
/// surfaces read that without changing anything.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ServingStanding {
    /// Whether Serving is on, in force: what a Config Document says is not this
    /// until it is put in force (ADR-0067).
    pub enabled: bool,
    pub listener: ListenerState,
    /// Configured persistent direct hostnames (`serving.hostnames`).
    pub hostnames: Vec<String>,
    /// Whether LAN discovery advertising (`serving.discovery`) is enabled.
    pub discovery: bool,
    /// Whether enabling Serving opens a network-reachable TCP listener
    /// (`serving.listener` is true and `serving.bind_address` satisfies
    /// [`ListenerState::reachable_by_others`]).
    pub opens_network_listener: bool,
    /// Actual direct UDP listener bind status alongside TCP (local
    /// administration only; ADR-0124, #1190).
    #[serde(default)]
    pub udp_listener: UdpBindStatus,
    /// Advisory port-forwarding and UDP bind warnings (local administration
    /// only; ADR-0124, #1190).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forwarding_warnings: Vec<ServingForwardingWarning>,
    /// Passive snapshot of accepted, current per-interface local discovery
    /// groups on this observer (local administration only; `#1286`).
    #[serde(default)]
    pub local_discovery: LocalDiscoverySnapshot,
}

/// Local administration only. Tie an interactive preparation to the
/// listener and relay choices actually shown by this client.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ServingReview {
    pub fingerprint: Option<String>,
    pub settings: ServingSettings,
    pub instance: uuid::Uuid,
    pub relays: Vec<String>,
}
impl ServingReview {
    pub fn new(
        settings: &ServingSettings,
        listing: &RelayListing,
        record: Option<&LocalIdentityRecordState>,
    ) -> Self {
        let mut relays: Vec<_> = listing
            .relays
            .iter()
            .filter(|r| r.serve_through)
            .map(|r| r.address.clone())
            .collect();
        relays.sort();
        Self {
            settings: settings.clone(),
            instance: listing.instance,
            fingerprint: record
                .and_then(LocalIdentityRecordState::fingerprint)
                .map(str::to_owned),
            relays,
        }
    }
}

/// What came of making a Server ready to issue an Invite, as every surface that
/// issues one does first: Serving turned on where it was off, or asked for again
/// where it could not start.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ServingPreparation {
    /// What this did to Serving, where it did anything.
    pub change: Option<ServingChange>,
    /// The Settings in force as they then stand, where this changed them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<SettingsSnapshot>,
    /// This machine's own addresses another machine could reach its listener
    /// at, as an Invite may offer them. A listener bound to loopback has none.
    pub addresses: Vec<Way>,
    /// The host-only WSL way this Server is listening on, where WSL serving
    /// is open (opt-in when LAN or Relay ways are also offered; pre-selected
    /// when it is the only enabled way).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wsl_way: Option<Way>,
    /// Why this machine's direct addresses could not be listed even though the
    /// Serving listener is open (e.g. first interface scan failed or exceeded
    /// the direct-address limit), while preserving `wsl_way` and Relay choices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addresses_unavailable: Option<String>,
}

/// Request to enable host-only WSL serving on the local Server (loopback
/// administration only — refused to Peers and outside the held Pairing wire).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct EnableWslServingRequest {
    /// WSL distro name when enabling on Linux inside WSL2 (allocates a stable
    /// vsock port in `0x5348_0000..=0x5348_FFFF`). Omitted on Windows
    /// (allocates in `0x5349_0000..=0x5349_FFFF`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distro: Option<String>,
    /// When `true` (WSL2 distro one-click setup), ensures `serving.listener` is
    /// disabled (`false`) before turning `serving.enabled` on when Serving was
    /// off, keeping LAN and Relays untouched.
    #[serde(default)]
    pub host_only: bool,
}

/// Answer to `POST /v1/pairing/serving/wsl`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EnableWslServingResponse {
    /// The stable 32-bit vsock port allocated or reused for this Server.
    pub port: u32,
    /// The open `Way::Wsl` if the WSL listener is currently listening.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wsl_way: Option<Way>,
}

/// An Invite asked for by the kinds of way it is to offer, for the Server to say
/// which ways those are: what its user would have ticked in `/serve`, unless
/// told otherwise.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OfferInviteRequest {
    /// Whether it offers this machine's automatic direct ways (listener
    /// addresses and configured persistent hostnames).
    pub addresses: bool,
    pub relays: InviteRelays,
    /// Whether it offers the host-only WSL way: `Some(true)` explicitly asks
    /// for it (`--wsl`), `Some(false)` excludes it, and `None` leaves it to
    /// the default rule (included automatically only when WSL serving is the
    /// only enabled way).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wsl: Option<bool>,
    /// Explicit invite-only hostnames (`HOST` or `HOST:PORT`, e.g. from
    /// `shaman serve invite --hostname`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hostnames: Vec<String>,
    /// Explicit manual direct IP endpoints (`IP:PORT` or `[IPV6]:PORT`, e.g.
    /// from `shaman serve invite --address`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manual_addresses: Vec<String>,
    /// What whoever redeems it may do here, as [`IssueInviteRequest::grant`]
    /// says it.
    #[serde(flatten)]
    pub grant: StatedGrant,
}

/// Which Relays an Invite asked for by kind is to offer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InviteRelays {
    /// Every Relay it can offer.
    Every,
    /// None of them.
    None,
    /// Exactly these, however each is written, and failing where it cannot
    /// offer any one of them.
    Only(Vec<String>),
}

/// What making a Server ready to issue an Invite did to Serving.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ServingChange {
    /// It was off, and is on.
    TurnedOn,
    /// Its listener had failed, and tried again it listens.
    Recovered,
    /// It is asked for, and could not start, as an identity key that cannot be
    /// read keeps it from doing (ADR-0050).
    CouldNotStart,
}

/// Why a way an Invite might have offered is not offered, for each Client to say
/// in its own words what would put that right.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WayLeftOut {
    /// The Server holds no Relay at `address`, as it holds those at `held`.
    NoRelayAt { address: String, held: Vec<String> },
    /// The Server holds no Relay at all.
    NoRelayHeld,
    /// The Relay at `address` stands at one nothing is ever asked at, as an
    /// earlier Shaman may have stored.
    RelayAddressUnusable { address: String },
    /// It holds no Login that stands at this Relay.
    RelayLoginNeeded { relay: Box<Relay> },
    /// It does not Serve through the Relay at `address`.
    RelayNotServedThrough { address: String },
    /// The listener Setting has its listener off.
    ListenerOff,
    /// Its listener is asked to listen and does not, for `reason`.
    ListenerNotListening { reason: String },
    /// Its listener is bound to `at`, which only this machine can reach.
    ListenerLoopback { at: std::net::IpAddr },
    /// This machine has no address another machine could reach it at.
    NoAddress,
    /// This machine's addresses could not be found, for `reason`.
    AddressesUnknown { reason: String },
    /// WSL serving is off, so an Invite cannot offer a WSL way.
    WslOff,
    /// WSL serving is enabled but not listening, for `reason`.
    WslNotListening { reason: String },
}

/// An Invite issued by the Server's say of which ways to offer, and what its
/// reader should be told of how that went.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OfferedInvite {
    pub issued: IssuedInvite,
    /// What whoever redeems it may do here, what was left to the Server among
    /// it.
    pub grant: PeerGrant,
    /// What issuing it did to Serving, where it did anything.
    pub serving: Option<ServingChange>,
    /// Each way of the kinds asked for that it does not offer.
    pub left_out: Vec<WayLeftOut>,
    /// The Relays it offers that are not answering now.
    pub not_answering: Vec<Relay>,
    pub expires_in_seconds: u64,
}

/// What came of asking for an Invite by the kinds of way it is to offer. Why none
/// was issued is typed, where it can be, for each Client to word.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InviteOfferAnswer {
    Issued(Box<OfferedInvite>),
    /// A Relay asked for by name cannot be offered. Nothing was changed.
    RelayWithheld {
        why: Vec<WayLeftOut>,
    },
    /// None of the kinds asked for has a way to offer.
    NothingToOffer {
        serving: Option<ServingChange>,
        why: Vec<WayLeftOut>,
    },
    /// Issuing it failed for a reason of Serving's own, as `message` says, in the
    /// words every surface has of it.
    Failed {
        serving: Option<ServingChange>,
        message: String,
        /// Why this Server's identity key could not be got, where that is
        /// why it failed (ADR-0096).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity_problem: Option<Box<IdentityKeyProblem>>,
    },
}

/// The non-secret facts a local Client may show before the reader decides to
/// trust and dial the Serving Server named by a pasted Invite.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InvitePreview {
    pub hostname: String,
    pub fingerprint: String,
    pub ways: Vec<Way>,
    /// Whether that machine already reaches this one, as one of its Peers, so
    /// there is nothing to offer it.
    pub reaches_here: bool,
}

/// A pasted Invite to inspect locally. Inspection validates and decodes the
/// Invite but never dials an offered way or changes Pairing state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PreviewInviteRequest {
    pub invite: InviteText,
}

/// A pasted Invite to prepare via authenticated `EnrollmentPhase::Prepare`
/// before commit. Does not spend the invite or change pairing permissions
/// (#1274, #1292).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PrepareInviteRequest {
    pub invite: InviteText,
    /// Optional priority-ordered ways (same rules as [`RedeemInviteRequest::ways`]).
    #[serde(default)]
    pub ways: Vec<Way>,
}

/// Actual proposed access and sharing choices returned after authenticated
/// `EnrollmentPhase::Prepare`, before the user commits or cancels (#1274,
/// #1292). Never carries the Serving Server's topology.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PreparedInvite {
    pub hostname: String,
    pub fingerprint: String,
    /// Actual proposed grant this machine would hold on Commit (incorporating
    /// retained-identity and mixed-release rules).
    #[serde(flatten)]
    pub grant: StatedGrant,
    /// Serving Server's proposed sharing choice (`Some(true)` = on,
    /// `Some(false)` = off, `None` = older server lacks support).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serving_share: Option<bool>,
    /// Whether the Serving Server supports reviewed network sharing during
    /// pairing (`protocol_version >= PAIRING_SHARING_REVIEW_SINCE`).
    #[serde(default)]
    pub supports_network_sharing_review: bool,
    /// Whether this machine already retains a non-revoked Remote for this
    /// Server's identity.
    #[serde(default)]
    pub retained_identity: bool,
    /// This machine's existing local sharing choice when `retained_identity`
    /// is `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_local_share: Option<bool>,
    /// Initial local sharing choice for the confirmation screen:
    /// `existing_local_share` if retained, `true` if fresh and supported,
    /// `false` otherwise.
    #[serde(default)]
    pub initial_local_share: bool,
}

/// Loopback only. The reference is private to the caller of verify.
#[derive(Clone, Deserialize, Serialize)]
pub struct InviteVerification {
    pub reference: Uuid,
    pub terms: PreparedInvite,
    pub previous: Vec<Remote>,
    pub replaces_offer: bool,
}

/// Confirmation of a private review on this machine only.
#[derive(Serialize, Deserialize)]
pub struct ConfirmInviteReview {
    pub reference: Uuid,
    pub request: RedeemInviteRequest,
}

/// Private loopback outcome. The review reference doubles as a one-use
/// operation capability known to the initiator before dispatch.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum InviteCompletion {
    Saved(Remote),
    RetrySaving(Remote),
}

pub const INVITE_REVIEW_SECONDS: u64 = 120;

/// The connecting user's choices when redeeming an Invite. `ways` must be the
/// Invite's offered ways in the priority order to dial; an empty list keeps
/// the offered order. `name` defaults to the Serving machine's hostname when
/// omitted.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RedeemInviteRequest {
    pub invite: InviteText,
    pub name: Option<String>,
    pub ways: Vec<Way>,
    /// Whether the ceremony also offers to let the Serving Server reach this
    /// one, as a Pairing of its own, should its user accept (ADR-0066).
    pub pair_back: bool,
    /// Explicitly reviewed local network sharing choice for this pairing
    /// (`Some(choice)` when reviewed after Prepare, `None` for unreviewed
    /// flows which stay private for fresh pairings and preserve existing
    /// choices for retained pairings; #1274, #1292).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_sharing: Option<bool>,
    /// Whether the redeemer explicitly completed authenticated `Prepare` and
    /// reviewed the proposed access and sharing choices before commit (#1292).
    #[serde(default)]
    pub network_sharing_reviewed: bool,
    /// The Serving Server's `serving_share` observed during `Prepare`, echoed
    /// on `Commit` so mutual agreement confirms only if it has not changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acked_serving_share: Option<bool>,
    /// A reviewed offer requires explicit capabilities and a posture ceiling.
    /// An unreviewed offer uses fixed private terms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_back_grant: Option<StatedGrant>,
    /// A reviewed offer requires an explicit reverse sharing choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_back_network_sharing: Option<bool>,
    /// Whether the reverse pair-back choices were explicitly reviewed.
    #[serde(default)]
    pub pair_back_reviewed: bool,
}

impl RedeemInviteRequest {
    /// Builds an unreviewed redemption request (private network sharing,
    /// unreviewed pair-back defaults).
    pub fn unreviewed(
        invite: InviteText,
        name: Option<String>,
        ways: Vec<Way>,
        pair_back: bool,
    ) -> Self {
        Self {
            invite,
            name,
            ways,
            pair_back,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        }
    }
}

/// A durable paired Serving Server as the connecting Server knows it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Remote {
    /// Local pairing record and presentation revision. Replaced on pairing,
    /// rename or icon change, never on a connectivity update.
    #[serde(default, skip_serializing_if = "Uuid::is_nil")]
    pub edit_revision: Uuid,
    pub name: String,
    pub fingerprint: String,
    /// The ways of reaching it, in the order to dial them: the direct ways
    /// the Invite offered, and the Relays it Serves through, as it last told
    /// this Server — those the Invite offered until it first does. A Relay
    /// way at a Relay this Server holds no entry for is listed here and never
    /// dialled.
    pub ways: Vec<Way>,
    /// The last status observed by this Server, refreshed by explicit probes
    /// and Remote API use so it survives beyond the request that discovered it.
    pub status: RemoteStatus,
    /// The Icon Catalog name its user chose for it, kept beside its name on
    /// this Server, since both are this Server's own words for the Remote
    /// rather than anything the Remote says of itself. `None` until one is
    /// chosen, and a Remote with none is drawn beside the plain monitor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// The Capabilities the Remote last said this Server holds there, none of
    /// them where it is paused. `None` where it says nothing of them, being
    /// older than Grants, and limits nothing. It says nothing of how the
    /// Remote stands: one that paused this Server is still
    /// [`RemoteStatus::Available`] (ADR-0106).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "grant::known_capabilities_if_stated"
    )]
    pub capabilities: Option<Vec<PeerCapability>>,
    /// How far the Remote last said this Server's work there may run on its
    /// own, `None` as [`Self::capabilities`] is. The two stand here, rather
    /// than as the [`StatedGrant`] they make, since the record a Remote is
    /// stored in is strict of what it does not know, which holds of one
    /// flattened struct and of none within it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posture_ceiling: Option<PostureCeiling>,
    /// Declared strategy and algorithm saved from successful authentication at
    /// pairing for offline details (ADR-0115, #1123). Never updated by a failed
    /// authentication attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<SavedIdentityDetails>,
    /// Per-directed-pairing network sharing consent state for this outgoing
    /// pairing, keyed by directed endpoint identities (Spec #1276 Phase 3,
    /// #1291).
    #[serde(default, skip_serializing_if = "NetworkSharingState::is_default")]
    pub network_sharing: NetworkSharingState,
}

/// Local administration only. A lookup never repeats an edit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteEdit {
    pub revision: Uuid,
    pub id: Uuid,
    pub reviewed_name: String,
    pub fingerprint: String,
    pub reviewed_icon: Option<String>,
    pub name: String,
    pub icon: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum RemoteEditRequest {
    Apply(RemoteEdit),
    Lookup(Uuid),
}

impl RemoteEdit {
    pub fn matches(&self, remote: &Remote) -> bool {
        self.revision == remote.edit_revision
            && self.reviewed_name == remote.name
            && self.fingerprint == remote.fingerprint
            && self.reviewed_icon == remote.icon
    }
}

impl Remote {
    /// What the Remote last said this Server may do there, or `None` where it
    /// says nothing of it and limits nothing.
    pub fn grant(&self) -> Option<PeerGrant> {
        StatedGrant {
            capabilities: self.capabilities.clone(),
            posture_ceiling: self.posture_ceiling,
        }
        .grant()
    }

    /// Takes what the Remote says this Server may do there.
    pub fn hear_grant(&mut self, grant: Option<PeerGrant>) {
        let stated = grant.map(StatedGrant::from).unwrap_or_default();
        self.capabilities = stated.capabilities;
        self.posture_ceiling = stated.posture_ceiling;
    }

    /// Whether the Remote, as it last said, lets this Server do what
    /// `capability` allows. Missing support or missing consent for
    /// [`PeerCapability::NetworkRead`] always stays private.
    pub fn allows(&self, capability: PeerCapability) -> bool {
        match self.grant() {
            Some(grant) => grant.allows(capability),
            None => capability != PeerCapability::NetworkRead,
        }
    }
}

/// The Icon a user chose for one of the Remotes this Server is paired with,
/// named from the Icon Catalog. Refused where the Catalog carries no such
/// Icon, or where this Server is paired with no Remote of that name.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SetRemoteIconRequest {
    pub icon: String,
}

/// A Server as a Client reaches it: its own machine's, or a Remote by name.
/// This is Client state rather than wire state: Remote requests still travel
/// through the local Server's explicit proxy route.
#[derive(Clone, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Origin {
    #[default]
    Local,
    Remote(String),
}

/// The word that names every Server at once wherever an Origin is named —
/// a listing's scope of Everywhere — and so a name no Remote may take,
/// whatever its case.
pub const EVERYWHERE: &str = "everywhere";

/// Whether `name` is [`EVERYWHERE`], in any case.
pub fn names_everywhere(name: &str) -> bool {
    name.eq_ignore_ascii_case(EVERYWHERE)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteNameError {
    Blank,
    OuterWhitespace,
    Reserved,
}

pub fn validate_remote_name(name: &str) -> Result<(), RemoteNameError> {
    if name.trim().is_empty() {
        Err(RemoteNameError::Blank)
    } else if name.trim() != name {
        Err(RemoteNameError::OuterWhitespace)
    } else if names_everywhere(name) {
        Err(RemoteNameError::Reserved)
    } else {
        Ok(())
    }
}

impl Origin {
    pub fn remote_name(&self) -> Option<&str> {
        match self {
            Self::Local => None,
            Self::Remote(name) => Some(name),
        }
    }
}

/// A Client-side reference to one Session together with the Server that owns
/// it. Session IDs are only unique within an origin Server, so callers must
/// retain both even while the current UI presents one Origin at a time.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SessionReference {
    pub origin: Origin,
    pub session_id: SessionId,
}

impl SessionReference {
    pub fn new(origin: Origin, session_id: SessionId) -> Self {
        Self { origin, session_id }
    }
}

/// A durable redeeming Server as the Serving Server knows it. The key itself
/// remains credential material inside the Server; local Clients receive only
/// the stable fingerprint used to identify and remove the Peer, and the name
/// the Peer gave itself when it redeemed its Invite — its machine's hostname —
/// by which what a Sidekick on it sends here is attributed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Peer {
    #[serde(default)]
    pub grant_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_grant: Option<PeerGrant>,
    pub id: String,
    pub fingerprint: String,
    pub name: String,
    /// Whether the Peer last asked as older than this Server still speaks
    /// with, and was refused for it: Shaman there needs updating, and the
    /// Pairing stands meanwhile, so updating it heals the Pairing.
    #[serde(default)]
    pub behind: bool,
    /// Whether it holds a connection to this Server now, by any way.
    #[serde(default)]
    pub connected: bool,
    /// Current serving path(s) this Peer is connected over (distinguishing
    /// overlapping connections when more than one is open; local
    /// administration only, ADR-0124, #1190).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_paths: Vec<PeerActivePath>,
    /// When it last enrolled here, by whichever Invite it did; none for one
    /// enrolled before that was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_at: Option<SessionTimestamp>,
    /// When it was last heard from: as it connected, asked anything, or went.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<SessionTimestamp>,
    /// What it may do here.
    #[serde(flatten)]
    pub grant: StatedGrant,
    /// Declared strategy and algorithm saved from successful authentication at
    /// pairing for offline details (ADR-0115, #1123). Never updated by a failed
    /// authentication attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<SavedIdentityDetails>,
    /// Per-directed-pairing network sharing consent state for this incoming
    /// pairing, keyed by directed endpoint identities (Spec #1276 Phase 3,
    /// #1291).
    #[serde(default, skip_serializing_if = "NetworkSharingState::is_default")]
    pub network_sharing: NetworkSharingState,
}

/// What removing every Peer at once ended.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PeersRemoved {
    /// How many Peers were enrolled.
    pub removed: usize,
    /// Whether an Invite stood, which can no longer be redeemed.
    pub invite_discarded: bool,
}

/// Whether a Remote can serve this Server's protocol. Kept on the successful
/// status response so a Client can present incompatibility without treating
/// the local Server request itself as failed, and stored with the Remote as
/// what it last stood as, which the next probe refreshes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum RemoteStatus {
    Available,
    Revoked,
    /// The Remote is older than this side still speaks with, so nothing
    /// this side asks is done there or read here: Shaman there needs
    /// updating. The Pairing stands, and updating it heals the Pairing.
    Behind,
    /// The Remote no longer speaks with a side as old as this one, and
    /// refuses what it asks: Shaman here needs updating. The Pairing stands,
    /// and updating this side heals the Pairing.
    Ahead,
    /// Not answering just now. A status this build does not know — stored by
    /// another build, `protocol_mismatch` among them, or told by a newer
    /// Server — reads as this one, since it is only what the Remote last
    /// stood as and asking it again finds what it stands as now.
    #[serde(other)]
    Unavailable,
}

/// A new name for one of the Remotes this Server is paired with, which the
/// shared rule must allow and no other Remote may hold. Nothing is asked of
/// the Remote, which never hears what this side calls it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RenameRemoteRequest {
    pub name: String,
}

/// The outcome of removing a Remote. Removal always ends the Pairing on this
/// side; `acknowledged` says whether the Remote answered in time and dropped
/// its Peer record for this Server as well.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoteRemoval {
    pub name: String,
    pub acknowledged: bool,
}

/// What a Serving Server reports about the machine and Shaman build it runs
/// on, carried additively on health probes so Peers can tell Remotes apart by
/// OS, architecture, hardware capacity, version, channel, and user-set
/// description. Every field is optional so older Servers and future additions
/// stay compatible across `PROTOCOL_FLOOR`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoteHostInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_gb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shaman_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

/// Query parameters accepted by `POST /v1/pairing/remotes/{name}/health`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProbeRemoteQuery {
    /// Test each eligible way independently on an isolated client.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub diagnostic: bool,
    /// When `true`, signals explicit user wake intent (such as clicking
    /// `"Try again"` on `[unreachable]`) so a Windows Server's WSL2 supervisor
    /// overrides `ExternallyStopped` / `ManuallyStopped` and re-checks
    /// `Missing` (ADR-0104).
    #[serde(default)]
    pub wake: bool,
}

/// The result of probing a Remote. The protocol version is known only after an
/// authenticated health response.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoteHealth {
    pub protocol_version: Option<u32>,
    pub status: RemoteStatus,
    /// Why the Remote reads Unavailable, where its user can do something
    /// about it rather than wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreachable: Option<UnreachableReason>,
    /// Machine and build metadata reported by the Remote when it answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<RemoteHostInfo>,
    /// Whether this probe observed an endpoint presenting a valid identity
    /// whose full pin differed from the saved pairing (attempt-scoped; never
    /// marks the saved pairing revoked, ADR-0120, #1176).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wrong_pin: bool,
}

/// Why a paired Remote cannot be reached, where its user can do something
/// about it rather than wait: what is said of it beside the Remote reading
/// Unreachable, until it answers again. Any other failure to reach it carries
/// none, and says no more than that it is Unreachable.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum UnreachableReason {
    /// The Relay at `relay`, through which the Remote was tried, joins at
    /// most `limit` connections at once for the Account this Server is
    /// logged in under there — its operator's cap — and has that many joined
    /// for it: it joins this Server to the Remote once one of them ends, and
    /// only its operator can raise the cap.
    RelayCapReached { relay: String, limit: u32 },
    /// The Relay at `relay`, through which the Remote was tried, joins this
    /// Server, logged in there under `account`, to nothing but a Server
    /// logged in there under the same Account, and the Remote's stands under
    /// another (ADR-0046). Logging one of them in there as the other's user,
    /// or pairing the two directly, is what its user can do; trying again
    /// alone cannot help, though the Remote is tried again all the same,
    /// since another way may answer.
    RelayDifferentAccounts {
        relay: String,
        /// Boxed so an error naming it stays small enough to pass about.
        account: Box<RelayAccount>,
    },
    /// The Relay at `relay`, through which the Remote was tried, joins
    /// nothing for this Server until it logs in there: it holds no Login
    /// there, or the Relay refuses the one it holds. Logging in there is
    /// what its user can do; trying again alone cannot help, though the
    /// Remote is tried again all the same, since another way may answer.
    RelayLoginNeeded { relay: String },
    /// The paired WSL2 distro `distro` is no longer registered on this Windows
    /// host; never woken in the background (ADR-0104).
    WslDistroMissing { distro: String },
    /// The Shaman Server inside WSL2 distro `distro` stopped by a manual stop;
    /// woken only on the user's explicit request (ADR-0104).
    WslServerStopped { distro: String },
    /// The WSL2 distro `distro` was stopped externally (e.g. `wsl --shutdown`
    /// or `wsl --terminate`); woken on explicit user demand (ADR-0104).
    WslDistroStopped { distro: String },
    /// WSL itself is unavailable on this Windows host, as `detail` says.
    WslUnavailable { detail: String },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl UnreachableReason {
    /// The Relay address requiring a login when this reason is
    /// [`Self::RelayLoginNeeded`].
    pub fn relay_login_needed(&self) -> Option<&str> {
        match self {
            Self::RelayLoginNeeded { relay } => Some(relay.as_str()),
            Self::RelayCapReached { .. }
            | Self::RelayDifferentAccounts { .. }
            | Self::WslDistroMissing { .. }
            | Self::WslServerStopped { .. }
            | Self::WslDistroStopped { .. }
            | Self::WslUnavailable { .. }
            | Self::Unknown => None,
        }
    }
}

impl Default for ServingSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            listener: true,
            port: 7777,
            udp_port: ServingUdpPort::Auto,
            // Unspecified dual-stack, because an Invite advertises the
            // machine's non-loopback addresses: a listener that cannot answer
            // on them would strand every Invite it issues.
            bind_address: IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            relays: Vec::new(),
            hostnames: Vec::new(),
            discovery: true,
        }
    }
}

/// When a reader copies a Text Selection.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TextSelectionCopy {
    #[cfg_attr(not(windows), default)]
    Release,
    #[cfg_attr(windows, default)]
    Manual,
}

/// What a Text Selection of more than one block offers a text-only paste.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TextSelectionPlainText {
    /// The words as the reader sees them.
    #[default]
    Visible,
    /// The selected Markdown.
    Markdown,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TextSelectionSettings {
    pub copy: TextSelectionCopy,
    pub plain_text: TextSelectionPlainText,
}

/// How the composer takes what the reader puts into it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ComposerSettings {
    /// Whether a large paste stands in the draft as a Collapsed Paste. On by
    /// default; off, every paste goes in as the text it is.
    pub collapse_pastes: bool,
}

impl Default for ComposerSettings {
    fn default() -> Self {
        Self {
            collapse_pastes: true,
        }
    }
}

const fn default_network_map_tailscale() -> bool {
    true
}

/// Desktop network map settings (`#1288`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NetworkMapSettings {
    /// Whether to read local Tailscale status under existing permissions to
    /// identify when a live socket matches a Tailscale peer (`#1288`).
    /// Enabled by default on desktop; turning it off stops reads and clears
    /// derived labels immediately.
    #[serde(default = "default_network_map_tailscale")]
    pub tailscale: bool,
}

impl Default for NetworkMapSettings {
    fn default() -> Self {
        Self { tailscale: true }
    }
}

/// The effective value of every defined Setting: what a Config Document
/// pinned where it did, the built-in default everywhere else.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EffectiveSettings {
    pub text_selection: TextSelectionSettings,
    pub composer: ComposerSettings,
    pub appearance: AppearanceSettings,
    pub transcript: TranscriptSettings,
    pub session: SessionSettings,
    /// How Shaman derives a Session's Title and a Workspace's Icon. A top-level
    /// Setting rather than one scoped under `session`, because a Workspace
    /// outlives any one Session and the Errand this governs derives both.
    pub derivation: DerivationSettings,
    pub sidebar: SidebarSettings,
    pub aside: AsideSettings,
    pub notifications: NotificationSettings,
    pub worktree: WorktreeSettings,
    pub workspace: WorkspaceSettings,
    pub provider: ProviderSettings,
    pub serving: ServingSettings,
    #[serde(default)]
    pub network_map: NetworkMapSettings,
    #[serde(default)]
    pub server: ServerSettings,
    pub broker: BrokerSettings,
    pub compaction: CompactionSettings,
    pub updates: UpdateSettings,
    /// How this Server prepares the managed preview browser for HTML visuals.
    #[serde(default)]
    pub visuals: VisualSettings,
    /// The Forge Hosts this Server reaches, and how (ADR-0109).
    pub forge: ForgeSettings,
    pub source_control: SourceControlSettings,
    /// Whether this Server may participate in experimental interactive pairing
    /// over a shared Relay (ADR-0118). Off by default pending independent
    /// cryptographic review.
    #[serde(default)]
    pub interactive_pairing: bool,
}

/// The Provider-native controls that govern which tool uses require an
/// Approval. Each variant retains the complete tuple its Provider accepts; an
/// ACP Provider, which has none of its own, takes Shaman's (ADR-0093).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum ApprovalPosture {
    Codex {
        approval_policy: CodexApprovalPolicy,
        sandbox_mode: CodexSandboxMode,
    },
    Claude {
        permission_mode: ClaudePermissionMode,
    },
    Copilot {
        permissions: CopilotPermissions,
    },
    /// The posture of the ACP Provider `provider_id`.
    Acp {
        provider_id: ProviderId,
        permissions: AcpPermissions,
    },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl ApprovalPosture {
    /// The posture `settings` give `provider`, a Provider of `kind`: a
    /// Native Provider's own Setting, or an ACP Provider's
    /// `provider.<id>.permissions`, `ask` where nothing pins it. Whether a
    /// Provider is an ACP one is what hosts it, which its ID cannot say
    /// (ADR-0091), so a side that knows the kind gives it. Where it is not
    /// known, it is read from the ID: a Native ID is the Native Provider's,
    /// and any other an ACP Provider may take is an ACP Provider's.
    pub fn for_provider(
        provider: &ProviderId,
        kind: Option<ProviderKind>,
        settings: &EffectiveSettings,
    ) -> Option<Self> {
        let kind = kind.unwrap_or(if provider.is_native() {
            ProviderKind::Native
        } else {
            ProviderKind::Acp
        });
        match kind {
            ProviderKind::Native => match provider.as_str() {
                "codex" => Some(Self::Codex {
                    approval_policy: settings.provider.codex.approval_policy,
                    sandbox_mode: settings.provider.codex.sandbox_mode,
                }),
                "claude" => Some(Self::Claude {
                    permission_mode: settings.provider.claude.permission_mode,
                }),
                "copilot" => Some(Self::Copilot {
                    permissions: settings.provider.copilot.permissions,
                }),
                _ => None,
            },
            ProviderKind::Acp => provider.may_name_an_acp_provider().then(|| Self::Acp {
                provider_id: provider.clone(),
                permissions: settings.acp_permissions(provider),
            }),
            ProviderKind::Unknown => None,
        }
    }

    /// Whether this posture, and each value it sets, is one this build
    /// knows, rather than a newer side's it reads as a fallback.
    pub fn is_known(&self) -> bool {
        match *self {
            Self::Codex {
                approval_policy,
                sandbox_mode,
            } => {
                approval_policy != CodexApprovalPolicy::Unknown
                    && sandbox_mode != CodexSandboxMode::Unknown
            }
            Self::Claude { permission_mode } => permission_mode != ClaudePermissionMode::Unknown,
            Self::Copilot { permissions } => permissions != CopilotPermissions::Unknown,
            Self::Acp { permissions, .. } => permissions != AcpPermissions::Unknown,
            Self::Unknown => false,
        }
    }

    /// Whether this is a posture `provider` can run under: a Native
    /// Provider's own kind of posture for that Provider, or an ACP posture
    /// naming an ACP Provider. Since Native IDs are reserved, an ACP posture
    /// naming one governs nothing (ADR-0091).
    pub fn governs(&self, provider: &ProviderId) -> bool {
        match self {
            Self::Acp { provider_id, .. } => provider_id == provider && !provider_id.is_native(),
            Self::Unknown => false,
            native => native.provider() == *provider,
        }
    }

    pub fn provider(&self) -> ProviderId {
        match self {
            Self::Codex { .. } => ProviderId::new("codex"),
            Self::Claude { .. } => ProviderId::new("claude"),
            Self::Copilot { .. } => ProviderId::new("copilot"),
            Self::Acp { provider_id, .. } => provider_id.clone(),
            Self::Unknown => ProviderId::new("unknown"),
        }
    }

    pub fn cycle_primary(&self) -> Self {
        match *self {
            Self::Codex {
                approval_policy,
                sandbox_mode,
            } => Self::Codex {
                approval_policy: match approval_policy {
                    CodexApprovalPolicy::Untrusted => CodexApprovalPolicy::OnRequest,
                    CodexApprovalPolicy::OnRequest => CodexApprovalPolicy::Never,
                    CodexApprovalPolicy::Never => CodexApprovalPolicy::Untrusted,
                    CodexApprovalPolicy::Unknown => CodexApprovalPolicy::Untrusted,
                },
                sandbox_mode,
            },
            Self::Claude { permission_mode } => Self::Claude {
                permission_mode: match permission_mode {
                    ClaudePermissionMode::Default => ClaudePermissionMode::AcceptEdits,
                    ClaudePermissionMode::AcceptEdits => ClaudePermissionMode::DontAsk,
                    ClaudePermissionMode::DontAsk => ClaudePermissionMode::BypassPermissions,
                    ClaudePermissionMode::BypassPermissions => ClaudePermissionMode::Auto,
                    ClaudePermissionMode::Auto => ClaudePermissionMode::Default,
                    ClaudePermissionMode::Unknown => ClaudePermissionMode::Default,
                },
            },
            Self::Copilot { permissions } => Self::Copilot {
                permissions: match permissions {
                    CopilotPermissions::Ask => CopilotPermissions::Auto,
                    CopilotPermissions::Auto => CopilotPermissions::AllowAll,
                    CopilotPermissions::AllowAll => CopilotPermissions::Ask,
                    CopilotPermissions::Unknown => CopilotPermissions::Ask,
                },
            },
            Self::Acp {
                ref provider_id,
                permissions,
            } => Self::Acp {
                provider_id: provider_id.clone(),
                permissions: permissions.cycled(),
            },
            Self::Unknown => Self::Unknown,
        }
    }

    pub fn summary(&self) -> String {
        match *self {
            Self::Codex {
                approval_policy,
                sandbox_mode,
            } => format!(
                "Codex {} · {}",
                match approval_policy {
                    CodexApprovalPolicy::Untrusted => "untrusted",
                    CodexApprovalPolicy::OnRequest => "on-request",
                    CodexApprovalPolicy::Never => "never",
                    CodexApprovalPolicy::Unknown => "unknown",
                },
                match sandbox_mode {
                    CodexSandboxMode::ReadOnly => "read-only",
                    CodexSandboxMode::WorkspaceWrite => "workspace-write",
                    CodexSandboxMode::DangerFullAccess => "danger-full-access",
                    CodexSandboxMode::Unknown => "unknown",
                }
            ),
            Self::Claude { permission_mode } => {
                format!("Claude {}", permission_mode.as_wire_value())
            }
            Self::Copilot { permissions } => format!(
                "Copilot {}",
                match permissions {
                    CopilotPermissions::Ask => "ask",
                    CopilotPermissions::Auto => "auto",
                    CopilotPermissions::AllowAll => "allowAll",
                    CopilotPermissions::Unknown => "unknown",
                }
            ),
            Self::Acp {
                ref provider_id,
                permissions,
            } => format!("{provider_id} {}", permissions.as_wire_value()),
            Self::Unknown => "a posture this build does not know".to_owned(),
        }
    }
}

/// The effective Approval Posture reported by a Session. `pinned` distinguishes
/// a Session override from a live reading of the Server Setting. A Subagent's
/// `pinned` is its spawner's, since a Subagent's posture is never set on
/// itself.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionApprovalPosture {
    pub value: ApprovalPosture,
    pub pinned: bool,
    pub application: ApprovalPostureApplication,
    /// Whether it is lower than the one its spawner would have it take,
    /// held there by the Posture Ceiling of the Peer owning it (ADR-0107).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clamped: bool,
}

/// How the effective posture has reached the Provider connection that owns
/// this Session. A requested value remains authoritative when native delivery
/// fails, while the status keeps clients from claiming it is already active.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPostureApplication {
    #[default]
    Applied,
    Applying,
    NextTurn,
    Failed,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl EffectiveSettings {
    /// Whether the user has left `provider`, which comes from `source`, on.
    /// This is the one predicate every site consults before asking a Provider
    /// for anything: each says where the Provider it asks of comes from,
    /// since only that says whether one nothing pins is on.
    ///
    /// A Native Provider reads its own `enabled` Setting, and a server-side
    /// test asserts every one has one. Any other reads its
    /// `provider.<id>.enabled` pin, and where nothing pins it, its source's
    /// default: on for one the user installed or defined, off for one Shaman
    /// merely found (CONTEXT.md: Provider Enablement).
    pub fn provider_enabled(&self, provider: &ProviderId, source: ProviderSource) -> bool {
        match provider.as_str() {
            "codex" => self.provider.codex.enabled,
            "copilot" => self.provider.copilot.enabled,
            "claude" => self.provider.claude.enabled,
            _ => self
                .acp_provider(provider)
                .and_then(|pinned| pinned.enabled)
                .unwrap_or(source.enabled_by_default()),
        }
    }

    /// What a Config Document pins of the ACP Provider `provider`, if
    /// anything.
    pub fn acp_provider(&self, provider: &ProviderId) -> Option<&AcpProviderSettings> {
        self.provider.acp.get(provider)
    }

    /// The Approval Posture an ACP Provider's Sessions take unless one
    /// overrides it: its `permissions` pin, or `ask`.
    pub fn acp_permissions(&self, provider: &ProviderId) -> AcpPermissions {
        self.acp_provider(provider)
            .and_then(|pinned| pinned.permissions)
            .unwrap_or_default()
    }
}

/// A typed change to exactly one Setting: the whole surface through which a
/// client edits a Config Document. Every Setting the schema defines has its own
/// variant carrying its own value type, so a client can neither misspell a key
/// path nor pin a value the Setting cannot hold. A `value` pins that value even
/// when it equals the built-in default, so a deliberate choice survives a later
/// change of that default; `null` removes the pin and lets the default resume.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "setting", rename_all = "snake_case")]
pub enum SettingMutation {
    TextSelectionCopy {
        value: Option<TextSelectionCopy>,
    },
    TextSelectionPlainText {
        value: Option<TextSelectionPlainText>,
    },
    ComposerCollapsePastes {
        value: Option<bool>,
    },
    AppearanceTheme {
        value: Option<String>,
    },
    AppearanceMode {
        value: Option<AppearanceMode>,
    },
    AppearanceLandingPage {
        value: Option<LandingPage>,
    },
    AppearanceShowIcons {
        value: Option<bool>,
    },
    TranscriptDefaultFoldPosture {
        value: Option<FoldPosture>,
    },
    TranscriptGroups {
        value: Option<GroupPosture>,
    },
    TranscriptReasoningVisibility {
        value: Option<ReasoningVisibility>,
    },
    TranscriptToolCallVisibility {
        value: Option<ToolCallVisibility>,
    },
    TranscriptCommandAutoExpand {
        value: Option<CommandAutoExpand>,
    },
    TranscriptCompactProgress {
        value: Option<bool>,
    },
    TranscriptImagePreviews {
        value: Option<bool>,
    },
    SessionContentWidth {
        value: Option<SessionContentWidth>,
    },
    DerivationErrand {
        value: Option<DerivationErrand>,
    },
    SidebarInitialVisibility {
        value: Option<SidebarVisibility>,
    },
    SidebarInitialWidth {
        value: Option<u64>,
    },
    SidebarInitialScope {
        value: Option<SidebarScope>,
    },
    SidebarAutoSettle {
        value: Option<AutoSettle>,
    },
    SidebarRowDensity {
        value: Option<SidebarRowDensity>,
    },
    AsideInitialVisibility {
        value: Option<AsideVisibility>,
    },
    AsideInitialWidth {
        value: Option<u64>,
    },
    NotificationsEvents {
        value: Option<NotificationEvents>,
    },
    WorktreeAutoReclaim {
        value: Option<AutoReclaim>,
    },
    WorktreeAfterCreation {
        value: Option<AfterWorktreeCreation>,
    },
    WorktreeNewForIssues {
        value: Option<bool>,
    },
    SourceControlWritingStyle {
        value: Option<WritingStyle>,
    },
    SourceControlWritingStyleInstructions {
        value: Option<String>,
    },
    /// Pins the whole list of Workspace Roots at once, so adding, editing and
    /// removing Roots is one change.
    WorkspaceRoots {
        value: Option<Vec<String>>,
    },
    /// Pins the whole list of Relay addresses at once.
    ServingRelays {
        value: Option<Vec<String>>,
    },
    /// Pins the whole list of configured direct hostnames (`HOST[:PORT]`) at
    /// once (ADR-0119, #1176).
    ServingHostnames {
        value: Option<Vec<String>>,
    },
    /// Pins whether this Server advertises private LAN discovery while the
    /// Serving listener is open and Peers are enrolled (ADR-0120, #1176).
    ServingDiscovery {
        value: Option<bool>,
    },
    /// Pins whether desktop reads local Tailscale status under existing
    /// permissions to identify Tailscale address matches in the network map
    /// (`#1288`).
    NetworkMapTailscale {
        value: Option<bool>,
    },
    /// Pins every Forge Host's configuration at once, by the host's name
    /// (ADR-0109).
    ForgeHosts {
        value: Option<BTreeMap<String, ForgeHostConfig>>,
    },
    ProviderCodexEnabled {
        value: Option<bool>,
    },
    ProviderCodexReasoningSummary {
        value: Option<ReasoningSummaryDetail>,
    },
    ProviderCodexApprovalPolicy {
        value: Option<CodexApprovalPolicy>,
    },
    ProviderCodexSandboxMode {
        value: Option<CodexSandboxMode>,
    },
    ProviderCopilotEnabled {
        value: Option<bool>,
    },
    ProviderCopilotPermissions {
        value: Option<CopilotPermissions>,
    },
    ProviderCopilotFusionTiers {
        value: Option<bool>,
    },
    ProviderClaudeEnabled {
        value: Option<bool>,
    },
    ProviderClaudePermissionMode {
        value: Option<ClaudePermissionMode>,
    },
    /// Pins one of the Settings the ACP Provider `provider` takes under
    /// `provider.<id>`, one for every ID an ACP Provider may take and so none
    /// of them in the schema (ADR-0091).
    ProviderAcp {
        provider: ProviderId,
        pin: AcpProviderPin,
    },
    ServingEnabled {
        value: Option<bool>,
    },
    ServingListener {
        value: Option<bool>,
    },
    ServingPort {
        value: Option<u16>,
    },
    ServingUdpPort {
        value: Option<ServingUdpPort>,
    },
    ServingBindAddress {
        value: Option<IpAddr>,
    },
    ServerDescription {
        value: Option<String>,
    },
    BrokerEnabled {
        value: Option<bool>,
    },
    BrokerCrossWorkspaceSubagents {
        value: Option<bool>,
    },
    BrokerForgeWrites {
        value: Option<BrokerForgeWrites>,
    },
    BrokerMaxDepth {
        value: Option<u32>,
    },
    BrokerSubagentInactivityTimeout {
        value: Option<SubagentInactivityTimeout>,
    },
    BrokerMaxConcurrentSubagents {
        value: Option<u32>,
    },
    CompactionScheduledEnabled {
        value: Option<bool>,
    },
    CompactionScheduledMinimumPenalty {
        value: Option<PenaltyThreshold>,
    },
    CompactionScheduledSessions {
        value: Option<ScheduledCompactionSessions>,
    },
    UpdatesMode {
        value: Option<UpdateMode>,
    },
    InteractivePairing {
        value: Option<bool>,
    },
    VisualsPreviewBrowser {
        value: Option<PreviewBrowserMode>,
    },
    VisualsDisplay {
        value: Option<VisualDisplayMode>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SettingsDiagnosticSeverity {
    /// One key was ignored; the rest of the Config Document applied.
    Warning,
    /// A whole Config Document was ignored.
    Error,
    /// Nothing was ignored: a Config Document edited by something other than
    /// this Server says something else of one key than what is in force, which
    /// goes on until the next start (ADR 0067). It names the key and never the
    /// value, and stands as long as the two differ.
    AtNextStart,
}

/// One thing found while loading Config Documents, carrying enough that the Log
/// alone is sufficient to act on it: the file, the key path when it is scoped to
/// one key, and why the value was ignored or is not in force.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SettingsDiagnostic {
    pub severity: SettingsDiagnosticSeverity,
    pub file: PathBuf,
    pub key: Option<String>,
    pub message: String,
}

/// The effective-settings view the server pushes to every client on connect.
/// Carries the startup diagnostics so a client can surface configuration
/// problems without a side channel.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SettingsSnapshot {
    pub settings: EffectiveSettings,
    /// Dotted schema key paths a Config Document pins, so a client can tell a
    /// deliberate choice from a built-in default without reading the file, and
    /// the document pinning each: the one that wins, where the stack comes to
    /// hold several.
    pub pinned: BTreeMap<String, PathBuf>,
    pub diagnostics: Vec<SettingsDiagnostic>,
}

impl SettingsSnapshot {
    /// The keys pinned, in their order as keys.
    pub fn pinned_keys(&self) -> Vec<&str> {
        self.pinned.keys().map(String::as_str).collect()
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Idle,
    Active,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PromptStatus {
    Pending,
    Delivered,
    Failed,
    Cancelled,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PromptDelivery {
    Steer,
    Queue,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum TurnStatus {
    Active,
    Completed,
    Failed,
    Interrupted,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl TurnStatus {
    /// Whether the Turn has Settled, and so accepts no further Provider output.
    pub const fn is_terminal(self) -> bool {
        !self.is_open()
    }

    /// Whether the Turn may still change: working, or standing in a status a
    /// newer side sent that this build does not know. Such a status holds the
    /// Turn's place rather than settling it, so what that side says of the Turn
    /// next, its settling among it, is taken.
    pub const fn is_open(self) -> bool {
        matches!(self, Self::Active | Self::Unknown)
    }

    /// Whether a Turn standing so may change to `next`: only an open one
    /// changes, and a working one only to something other than working.
    pub fn may_become(self, next: Self) -> bool {
        self.is_open() && !(self == Self::Active && next == Self::Active)
    }
}

impl ActivityStatus {
    /// Whether the Activity may still change: running, or standing in a
    /// status a newer side sent that this build does not know, which holds its
    /// place, as [`TurnStatus::is_open`] says of a Turn.
    pub const fn is_open(self) -> bool {
        matches!(self, Self::Active | Self::Unknown)
    }

    /// Whether an Activity standing so may change to `next`, as
    /// [`TurnStatus::may_become`] says of a Turn.
    pub fn may_become(self, next: Self) -> bool {
        self.is_open() && !(self == Self::Active && next == Self::Active)
    }
}

impl PromptStatus {
    /// Whether the Prompt may still change: waiting, or standing in a status
    /// a newer side sent that this build does not know, which holds its place,
    /// as [`TurnStatus::is_open`] says of a Turn.
    pub const fn is_open(self) -> bool {
        matches!(self, Self::Pending | Self::Unknown)
    }
}

/// Who a Message is from: the user, the Session's own Agent, or — for a
/// Delegation — the Agent that delegated to this Subagent.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(remote = "Self", rename_all = "snake_case")]
pub enum MessageRole {
    User,
    Agent,
    /// A Delegation standing in a Subagent's Transcript: the instruction its
    /// delegating Agent gave it through the Provider, from that Agent rather
    /// than from the user. One opens each Turn a spawn or a resume begins, as
    /// a user Message opens the Turn a Prompt begins. It arrives whole, so it
    /// never streams.
    Delegation(Delegator),
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

reads_unknown_kinds!(MessageRole);

impl MessageRole {
    /// The Agent that sent a Delegation; `None` for every other Message.
    pub const fn delegator(&self) -> Option<&Delegator> {
        match self {
            Self::Delegation(delegator) => Some(delegator),
            Self::User | Self::Agent => None,
            Self::Unknown => None,
        }
    }
}

/// The Agent a Delegation is from, as the Delegation names it wherever it
/// stands: the Subagent's parent, or a sibling Subagent that sent it more.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Delegator {
    /// The delegating Agent's own Session: the Subagent's parent, or another
    /// Subagent's Session when a sibling delegated. A client tells the two
    /// apart against the Subagent's own `parent`, and reaches the delegating
    /// Agent through it.
    pub session_id: SessionId,
    /// The delegating Agent's name as the reader meets it on its Subagent
    /// rows — which kind of agent the Provider ran — when it is a Subagent;
    /// absent for a top-level Session's own Agent, which is named by nothing
    /// but its Session.
    #[serde(default)]
    pub name: Option<String>,
}

/// Who sent a Prompt, or gave a Questionnaire its Answer, on the user's
/// behalf, where the user did not themselves. It is carried on the Prompt and
/// on the user Message the Prompt becomes, and on the Questionnaire beside its
/// Answer, as typed data, so every client draws such words apart from the
/// user's own without reading it out of the text. A Session begun on the
/// user's behalf names it too, as the one that began it.
///
/// An act a Sidekick performs on a Remote travels there with its author, as
/// part of the Session API Servers speak to each other (ADR 0044); the Remote
/// believes nothing of it but that a Sidekick sent it, and names that
/// Sidekick by the Peer it came from.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Author {
    /// A Sidekick of the Server holding the Session: the Agent of the Session
    /// `session_id`, which a reader may follow back to, named by that
    /// Session's Title as it stood when the Sidekick acted. `session_id` names
    /// a Session of that same Server, as everything a Transcript names by its
    /// identity alone does; a Sidekick of another Server is a
    /// [`Self::PeerSidekick`].
    Sidekick {
        session_id: SessionId,
        title: String,
    },
    /// A Sidekick on the Peer `peer`, which acted here through the Pairing:
    /// named by the name the Serving Server knows that Peer by — the one it
    /// gave itself, told apart from every other Peer's — and by the Peer's
    /// key `fingerprint`, which tells it apart from a Peer once known by the
    /// same name, and by nothing the act claimed of the Sidekick's own
    /// Session, which lives on the Peer and is nothing a reader here may
    /// follow back to.
    PeerSidekick {
        peer: String,
        fingerprint: String,
        /// The act it was, as the Peer named it: an identity the Peer chose
        /// for that one act and nothing more, so the Peer can tell its own
        /// Sidekick's act from another's where both stand as its own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        act: Option<ActId>,
    },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// The header an act's author travels between Servers in, as JSON of an
/// [`Author`]: set by a Server carrying its own Sidekick's act to a Remote,
/// and on the Remote by its Serving listener alone, which replaces whatever
/// the Peer claimed with the Peer it authenticated. A Client's request never
/// carries it.
pub const AUTHOR_HEADER: &str = "x-shaman-author";

/// The header a Server carrying its own Sidekick's act to a Remote names that
/// one act in, by an identity it chose for it: the Remote's Serving listener
/// keeps it beside the Peer it authenticated in the act's author, so what the
/// act left there can be told for that act's by the Peer that sent it.
pub const ACT_HEADER: &str = "x-shaman-act";

/// The header a Server says a request it makes of a Remote is for one of its
/// own Agents in, whatever it holds, rather than for a person at a Client: a
/// Forge Host asked for it is asked as an Agent asks, waiting out its rate
/// limit (ADR-0109, ADR-0112). One older than the saying of it is taken for a
/// person's.
pub const FOR_AGENT_HEADER: &str = "x-shaman-for-agent";

/// The header a newly admitted Prompt's answer says how the Session took it
/// in: `new_turn` where it begins a Turn of its own, `steer` where it steers
/// the Turn working, and `queued` where it waits behind that Turn — which a
/// Server carrying its Sidekick's Prompt to a Remote tells its Sidekick. A
/// retried admission that finds its Prompt already admitted says nothing.
pub const PROMPT_ADMISSION_HEADER: &str = "x-shaman-prompt-admission";

/// How a Session took in a Prompt newly admitted to it, which the Session's
/// own state decided as much as the delivery it was sent with, as its answer
/// names it in the [`PROMPT_ADMISSION_HEADER`]. A reader that meets a name it
/// does not know reads nothing of it, as of a retry that admitted nothing.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PromptAdmission {
    /// The Session was running no Turn it could take it into, so it begins a
    /// Turn of its own.
    NewTurn,
    /// It steers the Turn the Session is working in, or, where steers a
    /// completed Turn left wait to begin the next, the Turn they begin.
    Steer,
    /// It waits behind the Turn the Session is working in, to begin the next.
    Queued,
    /// A way of taking it in that this build does not know, from a side newer
    /// than it, which tells it nothing.
    #[serde(other)]
    Unknown,
}

impl PromptAdmission {
    const ALL: [Self; 3] = [Self::NewTurn, Self::Steer, Self::Queued];

    /// The name it is said by, to a Sidekick and in the
    /// [`PROMPT_ADMISSION_HEADER`].
    pub const fn name(self) -> &'static str {
        match self {
            Self::NewTurn => "new_turn",
            Self::Steer => "steer",
            Self::Queued => "queued",
            Self::Unknown => "unknown",
        }
    }

    /// The admission `name` names, where it names one this build knows.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|admitted| admitted.name() == name)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus {
    Streaming,
    Completed,
    /// A completed Message a Route passed over for another Model's work: it
    /// stays where it was written, marked as passed over, and is never its
    /// Turn's final Message.
    Superseded,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum ActivityStatus {
    Active,
    Completed,
    Failed,
    /// Settled because the work was asked to stop — an interrupted Session,
    /// a Subagent stopped on its own, or a Watch stopped before it finished —
    /// rather than because it finished or went wrong. Any Activity still
    /// running when its Turn is interrupted settles this way; one still
    /// running when its Turn settles any other way settles `Failed` (ADR 0039).
    Interrupted,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// What a Watch reported or how it settled, as recorded by its Watch Outcome.
/// A Watch lost with its Provider process wakes nothing and so records no
/// outcome, which is why there is no lost status here.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum WatchOutcomeStatus {
    Completed,
    Failed,
    Stopped,
    /// A Watch the Server runs told of something neither good nor bad — a
    /// comment, say — and may well go on (ADR-0111, added at protocol 145).
    Updated,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl WatchOutcomeStatus {
    /// The one word it is said in, wherever it is.
    pub const fn word(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Updated => "updated",
            Self::Unknown => "ended",
        }
    }
}

/// Whether a Compaction was the Provider's choice, the user's request, or
/// Shaman's own ahead of a Prompt Cache lapse. Shaman alone knows which Turns it
/// began for a request, so this is read from the Turn that holds the
/// Compaction rather than from anything the Provider says (ADR 0041, 0073).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum CompactionTrigger {
    /// The Provider compacted on its own, inside whatever Turn it fell in.
    Automatic,
    /// The user asked for it, and it began a Turn of its own.
    Manual,
    /// Shaman began it of its own accord ahead of the Session's Prompt Cache
    /// lapsing, in a Turn of its own as a manual one is.
    Scheduled,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// Who asked the Provider for the Compaction a Turn was begun for: the user,
/// or Shaman ahead of a Prompt Cache lapse (ADR 0041, 0073).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum CompactionRequest {
    Manual,
    Scheduled,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl CompactionRequest {
    /// The kind of the Compaction a Turn begun for this request holds.
    pub const fn trigger(self) -> CompactionTrigger {
        match self {
            Self::Manual => CompactionTrigger::Manual,
            Self::Scheduled => CompactionTrigger::Scheduled,
            Self::Unknown => CompactionTrigger::Unknown,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FileChange {
    Add {
        path: PathBuf,
    },
    Delete {
        path: PathBuf,
    },
    Update {
        path: PathBuf,
        moved_to: Option<PathBuf>,
    },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// The name every harness knows the Broker by among its MCP servers. It is what
/// an Agent's Broker Tools go by — `mcp__shaman__list_providers` to Claude — what
/// Shaman recognizes the Broker's calls by where a harness asks Shaman to permit
/// them, and the `server` of every Tool Call of a Broker Tool, whichever
/// Provider recorded it. It is the protocol's because a client reads it off a
/// Tool Call, to tell a wait on Subagents from work.
pub const BROKER_SERVER_NAME: &str = "shaman";

/// The Broker Tool an Agent waits on its Subagents through. A Tool Call of it
/// stays open for as long as the wait does.
pub const WAIT_SUBAGENTS_TOOL: &str = "wait_subagents";

/// One thing a Turn's Agent did or was asked, or a Move between Turns, as
/// its Transcript records it.
///
/// It is read tolerantly of a kind this build was built without, which a
/// newer Server may send (ADR-0078): that reads as [`Self::Unknown`], which
/// holds the place the Activity stands in, so a Transcript from a newer
/// Server stays whole. Every kind this build knows is read as strictly as its
/// own shape asks; a known kind whose fields will not read is refused, never
/// taken for an unknown one.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(remote = "Self", tag = "kind", rename_all = "snake_case")]
pub enum Activity {
    Approval {
        id: ActivityId,
        turn_id: TurnId,
        approval: Approval,
        /// The Tool Activity this Approval gates, when orchestration could
        /// resolve the Provider's native identity to an existing row.
        tool_activity_id: Option<ActivityId>,
        /// The durable subject or reason reached Shaman's storage cap. The live
        /// Provider request remains whole and owns Decision translation.
        #[serde(default)]
        detail_truncated: bool,
        outcome: ApprovalOutcome,
        decision: Option<Decision>,
        /// A Provider action that followed definitive Decision delivery failed.
        /// The Decision remains recorded because resending it is unsafe.
        #[serde(default)]
        follow_up_error: Option<String>,
        /// When it was asked, on the Server's own clock — every moment it
        /// stamps is ordered against every other, across all its Sessions.
        /// Filled by the authoritative store when it commits; absent for one
        /// asked before Shaman recorded it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asked_at: Option<SessionTimestamp>,
    },
    Questionnaire {
        id: ActivityId,
        turn_id: TurnId,
        questionnaire: Questionnaire,
        outcome: QuestionnaireOutcome,
        answer: Option<Answer>,
        /// Who answered or declined the Questionnaire on the user's behalf;
        /// absent for the user's own, and while it is neither.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<Author>,
        /// When it was asked, as an Approval's is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asked_at: Option<SessionTimestamp>,
        /// When it settled — its Answer delivered, or otherwise — on the same
        /// clock; absent while it waits, and for one settled before Shaman
        /// recorded it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settled_at: Option<SessionTimestamp>,
    },
    Status {
        id: ActivityId,
        turn_id: TurnId,
        text: String,
    },
    Error {
        id: ActivityId,
        turn_id: TurnId,
        text: String,
    },
    /// The concrete Models attributed to calls in a routed Turn, in the
    /// order the Provider reported them, including calls reported as fixed.
    ModelCalls {
        id: ActivityId,
        turn_id: TurnId,
        calls: Vec<ModelAttribution>,
    },
    Command {
        id: ActivityId,
        turn_id: TurnId,
        status: ActivityStatus,
        command: String,
        cwd: Option<PathBuf>,
        output: String,
        /// Whether Shaman's cap cut the stored output short of what the Provider
        /// sent, so a client can say so without reading it out of `output`.
        output_truncated: bool,
        exit_status: Option<i32>,
        /// The file the command reads, where its Provider says it reads one
        /// whole or in part, so that a Client may draw what it printed as
        /// that file's content. Absent for any other command, and on one
        /// recorded by a Server that did not say (added at protocol 125).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read: Option<FileRead>,
    },
    FileChange {
        id: ActivityId,
        turn_id: TurnId,
        status: ActivityStatus,
        changes: Vec<FileChange>,
        /// What the Server keeps of each file's diff, beside this Activity
        /// and asked for by its id (ADR-0085); absent where it keeps none,
        /// as for one recorded before it kept any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff_summary: Option<FileChangeDiffSummary>,
    },
    /// One use of a Tool that no more specific Activity records. A failure
    /// is a Failed row whose `output` carries the Provider's error text.
    ToolCall {
        id: ActivityId,
        turn_id: TurnId,
        status: ActivityStatus,
        /// The Tool's name as its Provider spells it.
        name: String,
        /// The MCP server hosting the Tool, where it has one.
        server: Option<String>,
        /// The Tool's arguments as one line of display text, rendered when
        /// they were recorded; empty until the Provider has sent them.
        input: String,
        /// Whether Shaman's cap cut the stored input short of the rendering.
        input_truncated: bool,
        /// The text the Tool's result carried.
        output: String,
        /// Whether Shaman's cap cut the stored output short of what the Provider
        /// sent, so a client can say so without reading it out of `output`.
        output_truncated: bool,
        /// How many parts of the result that were not text — images, audio,
        /// resources — were left out of `output`, a Picture among them, so a
        /// Client that draws none still says how much it left out
        /// (ADR-0088).
        omitted_parts: u32,
        /// What became of each picture part the result returned, in the
        /// result's order, kept or not, arriving with the Tool Call's
        /// completion (ADR-0088). Empty while it runs, for a result that
        /// returned none, and for one recorded before a Server kept any; such
        /// a Tool Call reads by its count alone.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pictures: Vec<PictureOutcome>,
        /// The file the Tool reads, where its Provider says the Tool reads
        /// one, so that a Client may draw what it returned as that file's
        /// content. Absent for any other Tool, while the Tool's input is not
        /// yet known, and on one recorded by a Server that did not say
        /// (added at protocol 125).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read: Option<FileRead>,
        /// Ephemeral live progress reported while an Active Tool Call is
        /// preparing or running (for example, downloading the managed preview
        /// browser on first use). Cleared when the Tool Call settles and never
        /// persisted to storage (added at protocol 147).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress: Option<String>,
    },
    /// One block of Reasoning the Provider reported while working the Turn.
    Reasoning {
        id: ActivityId,
        turn_id: TurnId,
        status: ActivityStatus,
        /// The heading the Provider led the block with, once it has sent one.
        /// Carried apart from `content` so a client can head a folded block
        /// with it rather than parsing it back out of the prose.
        title: Option<String>,
        content: String,
        /// Whether Shaman's cap cut the stored content short of what the Provider
        /// sent, so a client can say so without reading it out of `content`.
        content_truncated: bool,
        /// How long the Provider spent on the block, known only once it
        /// settles and only when it settled by completing.
        duration_ms: Option<u64>,
    },
    /// One Subagent the Turn's Agent delegated work to. This row is all its
    /// spawner's Transcript carries of it: the Subagent's work lives in the
    /// child Session the row names, never interleaved here.
    Subagent {
        id: ActivityId,
        turn_id: TurnId,
        status: ActivityStatus,
        /// The Subagent's name — which kind of agent the Provider ran, as the
        /// reader should meet it.
        name: String,
        /// What the Subagent was asked to do, as its spawn described it.
        description: String,
        /// The latest Model the Provider confirmed for this Subagent. It is
        /// independent of the parent's mutable Agent Selection and remains
        /// absent until the Provider supplies evidence.
        #[serde(default)]
        model: Option<ModelId>,
        /// The Subagent's own Session: a child of the Session this row is in,
        /// and the way into everything the Subagent did.
        session_id: SessionId,
        /// Whether Shaman spawned the Subagent through the Broker, on a Provider
        /// actor of its own, rather than the delegating Agent's own Provider
        /// spawning it (ADR 0035). A brokered Subagent may always be stopped
        /// on its own, whatever the delegating Agent's Provider allows for
        /// Subagents of its own, so a client offers its stop from the row
        /// regardless.
        #[serde(default)]
        brokered: bool,
        /// How long the Subagent worked, timed by Shaman from its spawn. Known
        /// only once it settles — by the Provider's own settle event or by a
        /// stop the user asked for — and absent on a row that a lost Provider
        /// connection closed, there being no moment the work truly ended.
        duration_ms: Option<u64>,
        /// When this row set the Subagent working, on the Server's own clock
        /// — every moment it stamps is ordered against every other, across
        /// all its Sessions — so which Turn had most recently set it working
        /// at any moment is known. Filled by the authoritative store when the
        /// row commits; absent on one stood before Shaman recorded it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delegated_at: Option<SessionTimestamp>,
        /// The Remote the Subagent was spawned on, by the name the Server
        /// holding this Transcript knows it by; absent for one of that
        /// Server's own (ADR-0095).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<String>,
        /// The key fingerprint of the Remote `origin` names, as the Server
        /// holding this Transcript is paired with it. `origin` is that
        /// Server's own name, which means nothing to a reader on another
        /// Server; the key tells such a reader which Server it is — the
        /// reader's own, a Remote it knows by a name of its own, or one it
        /// cannot reach. Absent with `origin`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_fingerprint: Option<String>,
        /// The presented root of the Workspace the Subagent was spawned in,
        /// where it differs from the delegating Session's as it stood then,
        /// or where the Subagent lives on a Remote; absent otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_path: Option<PathBuf>,
    },
    /// How a Watch settled, recorded because its settling woke the Agent: it
    /// heads the Turn the Agent woke into, or stands in the Turn that was
    /// active when it arrived, so the reader can see why the Agent worked on.
    /// It is settled from the moment it is recorded, and it is no Command:
    /// the Command that started the Watch already stands where it ran.
    WatchOutcome {
        id: ActivityId,
        turn_id: TurnId,
        status: WatchOutcomeStatus,
        /// What the Watch was doing, in the words its Provider gave it.
        description: String,
        /// The Provider's own account of how the Watch settled, where it gave
        /// one: display text, never parsed.
        summary: Option<String>,
    },
    /// One occasion on which the Provider replaced what its Agent remembers of
    /// this Session with a summary, to free room in its context. It is Active
    /// while the Provider summarises and Settles like any Activity; each
    /// attempt is its own Compaction, so one that failed and was tried again
    /// stands as two. It belongs to the Session whose context was compacted,
    /// so a Subagent's stands in the Subagent's own Transcript.
    Compaction {
        id: ActivityId,
        turn_id: TurnId,
        status: ActivityStatus,
        trigger: CompactionTrigger,
        /// What the user asked the summary to keep, in their own words, where
        /// they asked anything: everything typed after `/compact`, as it was
        /// handed the Provider. Only a manual Compaction carries any, and it
        /// carries them from the moment it opens, however it ends.
        instructions: Option<String>,
        /// The Context Fill before and after, in tokens, where they are known
        /// — never guessed, so either may be absent. Each is the Provider's
        /// own count where it reported one, and otherwise the Session's own
        /// Context Fill as last read before the Compaction began and as first
        /// read once it Settled. `after_tokens` may exceed `before_tokens` on
        /// a short history; it is recorded as it is.
        before_tokens: Option<u64>,
        after_tokens: Option<u64>,
        /// Why a failed Compaction failed, in the Provider's words, where it
        /// gave any. Display text, never parsed.
        error: Option<String>,
        /// The summary a completed Compaction left the Agent with, where its
        /// Provider gave one, less any wrapping the Provider put around it for
        /// the Agent's benefit. Only a completed Compaction carries one.
        summary: Option<String>,
        /// Whether Shaman's cap cut the stored summary short of what the
        /// Provider sent, so a client can say so without reading it out of
        /// `summary`.
        summary_truncated: bool,
    },
    /// One decision of a Route, standing where it was made: the Route chosen,
    /// a verdict, a handoff, a fallback, or its conversation being discarded.
    /// It reports a moment rather than work in progress, so it has no status
    /// to settle.
    Route {
        id: ActivityId,
        turn_id: TurnId,
        decision: RouteDecision,
    },
    /// A Reroute: the Provider switching, within the Turn, from the Model it
    /// was running to another for reasons of its own, standing where the
    /// Provider reported it. Every Provider records the same row, which a
    /// client presents as a Status row. It never changes the Agent
    /// Selection, and it reports a moment rather than work in progress, so
    /// it has no status to settle.
    Reroute {
        id: ActivityId,
        turn_id: TurnId,
        reroute: Reroute,
    },
    /// One Move of the Session: its Execution Directory changing from one
    /// directory to another (ADR 0059), recorded so a reader later knows
    /// where the Tool Calls before it touched files. It belongs to no Turn,
    /// since a Move happens between them. It settles `Completed` once the
    /// Move applies, and `Failed`, with why, where it cannot; a Move pending
    /// until what its Session's process is running settles stands `Active`
    /// until then.
    Move {
        id: ActivityId,
        status: ActivityStatus,
        /// Where the Session worked before the Move.
        from: MoveLocation,
        /// Where the Move takes it.
        to: MoveLocation,
        /// Why a failed Move could not apply, in Shaman's words. Only a failed
        /// Move carries one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// Whether Shaman made the Managed Worktree `to` names for this Move.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        new_worktree: bool,
        /// The Worktree `to` lies in, where it lies in one. While the Move
        /// is pending that Worktree is what it is bound for.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_checkout: Option<CheckoutId>,
        /// How long the Transcript was when a Move that waited settled, which
        /// is where it is read from then on rather than where it was asked, so
        /// what the Turn that held it went on to do reads before it. The
        /// Transcript itself only ever grows at its end; see
        /// [`SessionSnapshot::transcript_in_reading_order`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settled_at: Option<usize>,
    },
    /// An Activity of a kind this build was built without, from a Server
    /// newer than it. It holds the place the Activity stands in — in its
    /// Turn, where it names one — and keeps nothing of it but its identity
    /// and the kind it was sent as, so a reader can say something stands
    /// there that it cannot show. A change to it is of a kind this build
    /// does not know either, and is skipped as one. No Server records one
    /// of its own.
    #[serde(skip)]
    Unknown {
        id: ActivityId,
        turn_id: Option<TurnId>,
        /// The kind it was sent as, as the newer Server spells it.
        kind: String,
    },
}

/// Every kind of [`Activity`] this build knows, as the wire names it: a kind
/// not among them reads as [`Activity::Unknown`]. It names each kind
/// [`Activity`] does, and no other; [`Activity::known_kind`] holds the two in
/// step, a kind of Activity left off this list failing to compile there.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
enum KnownActivityKind {
    Approval,
    Questionnaire,
    Status,
    Error,
    ModelCalls,
    Command,
    FileChange,
    ToolCall,
    Reasoning,
    Subagent,
    WatchOutcome,
    Compaction,
    Route,
    Reroute,
    Move,
    #[serde(other)]
    Unknown,
}

/// What a placeholder keeps of an Activity of a kind this build does not
/// know, and how it is written again.
#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
struct UnknownActivity {
    kind: String,
    id: ActivityId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn_id: Option<TurnId>,
}

impl Activity {
    /// The kind this Activity is of among those this build knows, or `None`
    /// for a placeholder of one it does not. Every kind is named, so a kind
    /// added to [`Activity`] does not compile until [`KnownActivityKind`]
    /// knows it too, and is never read back by its own build as unknown.
    const fn known_kind(&self) -> Option<KnownActivityKind> {
        Some(match self {
            Self::Approval { .. } => KnownActivityKind::Approval,
            Self::Questionnaire { .. } => KnownActivityKind::Questionnaire,
            Self::Status { .. } => KnownActivityKind::Status,
            Self::Error { .. } => KnownActivityKind::Error,
            Self::ModelCalls { .. } => KnownActivityKind::ModelCalls,
            Self::Command { .. } => KnownActivityKind::Command,
            Self::FileChange { .. } => KnownActivityKind::FileChange,
            Self::ToolCall { .. } => KnownActivityKind::ToolCall,
            Self::Reasoning { .. } => KnownActivityKind::Reasoning,
            Self::Subagent { .. } => KnownActivityKind::Subagent,
            Self::WatchOutcome { .. } => KnownActivityKind::WatchOutcome,
            Self::Compaction { .. } => KnownActivityKind::Compaction,
            Self::Route { .. } => KnownActivityKind::Route,
            Self::Reroute { .. } => KnownActivityKind::Reroute,
            Self::Move { .. } => KnownActivityKind::Move,
            Self::Unknown { .. } => return None,
        })
    }
}

impl Serialize for Activity {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match (self.known_kind(), self) {
            // Written as it was read, so a reader passing it on — a Server
            // proxying a newer Remote — hands on the same placeholder.
            (None, Self::Unknown { id, turn_id, kind }) => UnknownActivity {
                kind: kind.clone(),
                id: *id,
                turn_id: *turn_id,
            }
            .serialize(serializer),
            (_, known) => Self::serialize(known, serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Activity {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The kind may stand anywhere among the fields, so the Activity is
        // held whole before it is read: an internally tagged enum's own
        // reading holds it the same way, in a buffer serde keeps private,
        // and no reading of the kind alone could leave the fields unread.
        let value = serde_json::Value::deserialize(deserializer)?;
        let known = value
            .get("kind")
            .and_then(|kind| KnownActivityKind::deserialize(kind).ok())
            .is_some_and(|kind| !matches!(kind, KnownActivityKind::Unknown));
        if known {
            return Self::deserialize(value).map_err(D::Error::custom);
        }
        let UnknownActivity { kind, id, turn_id } =
            UnknownActivity::deserialize(value).map_err(D::Error::custom)?;
        Ok(Self::Unknown { id, turn_id, kind })
    }
}

/// A file a command or a Tool Call reads, as the Provider that ran it says:
/// what a Client draws the output as, that file's content.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FileRead {
    /// The file, as the Provider named it.
    pub path: PathBuf,
    /// How the output lays the file's lines out.
    #[serde(default, skip_serializing_if = "ReadLayout::is_plain")]
    pub layout: ReadLayout,
}

/// How the output of a command or a Tool Call that read a file lays the
/// file's lines out, as its Provider says.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum ReadLayout {
    /// The file's lines as they stand.
    #[default]
    Plain,
    /// Each line led by its number, as `cat -n` numbers it: right-aligned in
    /// spaces, then a tab or an arrow (`→`), before the line itself.
    Numbered,
    /// As a diff that changes nothing: a header, then each hunk's header
    /// naming the lines it holds, then each of those lines led by a space.
    UnchangedDiff,
    /// A layout this build does not know, from a side newer than it: the
    /// output is drawn as it stands, as a plain one is.
    #[serde(other)]
    Unknown,
}

impl ReadLayout {
    pub fn is_plain(&self) -> bool {
        *self == Self::Plain
    }
}

/// One end of a Move: an Execution Directory, and the branch checked out in
/// the Worktree it lies in, where it lies in one on a branch when the Move
/// is recorded.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MoveLocation {
    pub execution_directory: ExecutionDirectory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

/// The one way a surface names an end of a Move: the directory, and the
/// branch beside it where it has one.
impl fmt::Display for MoveLocation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.execution_directory.path.display())?;
        match &self.branch {
            Some(branch) => write!(formatter, " ({branch})"),
            None => Ok(()),
        }
    }
}

impl Activity {
    pub const fn id(&self) -> ActivityId {
        match self {
            Self::Approval { id, .. }
            | Self::Questionnaire { id, .. }
            | Self::Status { id, .. }
            | Self::Error { id, .. }
            | Self::ModelCalls { id, .. }
            | Self::Command { id, .. }
            | Self::FileChange { id, .. }
            | Self::ToolCall { id, .. }
            | Self::Reasoning { id, .. }
            | Self::Subagent { id, .. }
            | Self::WatchOutcome { id, .. }
            | Self::Compaction { id, .. }
            | Self::Route { id, .. }
            | Self::Reroute { id, .. }
            | Self::Move { id, .. }
            | Self::Unknown { id, .. } => *id,
        }
    }

    /// The Turn this Activity was recorded in, or `None` for a
    /// [`Self::Move`], which happens between Turns, and for an
    /// [`Self::Unknown`] sent as belonging to none.
    pub const fn turn_id(&self) -> Option<TurnId> {
        match self {
            Self::Approval { turn_id, .. }
            | Self::Questionnaire { turn_id, .. }
            | Self::Status { turn_id, .. }
            | Self::Error { turn_id, .. }
            | Self::ModelCalls { turn_id, .. }
            | Self::Command { turn_id, .. }
            | Self::FileChange { turn_id, .. }
            | Self::ToolCall { turn_id, .. }
            | Self::Reasoning { turn_id, .. }
            | Self::Subagent { turn_id, .. }
            | Self::WatchOutcome { turn_id, .. }
            | Self::Compaction { turn_id, .. }
            | Self::Route { turn_id, .. }
            | Self::Reroute { turn_id, .. } => Some(*turn_id),
            Self::Move { .. } => None,
            Self::Unknown { turn_id, .. } => *turn_id,
        }
    }

    /// Whether this is the Tool Call an Agent waits on its Subagents in — a
    /// call of the Broker's [`WAIT_SUBAGENTS_TOOL`], whichever Provider
    /// recorded it — which is the wait itself rather than work beside it.
    pub fn is_wait_on_subagents(&self) -> bool {
        matches!(
            self,
            Self::ToolCall {
                server: Some(server),
                name,
                ..
            } if server == BROKER_SERVER_NAME && name == WAIT_SUBAGENTS_TOOL
        )
    }

    /// Whether this is a Tool Call of the Broker's [`PREVIEW_VISUAL_TOOL`],
    /// which renders compact preview status and expandable diagnostics while
    /// keeping raw HTML and unpublished image payloads out of normal tool
    /// details.
    pub fn is_visual_preview(&self) -> bool {
        matches!(
            self,
            Self::ToolCall {
                server: Some(server),
                name,
                ..
            } if server == BROKER_SERVER_NAME && name == PREVIEW_VISUAL_TOOL
        )
    }

    /// Whether this is a Tool Call of the Broker's [`PUBLISH_VISUAL_TOOL`],
    /// which renders a compact publication activity with expandable metadata
    /// and an action to open the published visual's still preview.
    pub fn is_visual_publication(&self) -> bool {
        matches!(
            self,
            Self::ToolCall {
                server: Some(server),
                name,
                ..
            } if server == BROKER_SERVER_NAME && name == PUBLISH_VISUAL_TOOL
        )
    }

    /// Parsed compact publication metadata when this Activity is a completed
    /// [`PUBLISH_VISUAL_TOOL`] Tool Call.
    pub fn published_visual(&self) -> Option<PublishVisualResult> {
        let Self::ToolCall {
            status: ActivityStatus::Completed,
            server: Some(server),
            name,
            output,
            ..
        } = self
        else {
            return None;
        };
        if server != BROKER_SERVER_NAME || name != PUBLISH_VISUAL_TOOL {
            return None;
        }
        PublishVisualResult::parse(output)
    }

    /// Whether this is a Tool Call of the Broker's [`EXPORT_VISUAL_TOOL`].
    pub fn is_visual_export(&self) -> bool {
        matches!(
            self,
            Self::ToolCall {
                server: Some(server),
                name,
                ..
            } if server == BROKER_SERVER_NAME && name == EXPORT_VISUAL_TOOL
        )
    }

    /// Parsed compact export metadata when this Activity is a completed
    /// [`EXPORT_VISUAL_TOOL`] Tool Call.
    pub fn exported_visual(&self) -> Option<ExportVisualResult> {
        let Self::ToolCall {
            status: ActivityStatus::Completed,
            server: Some(server),
            name,
            output,
            ..
        } = self
        else {
            return None;
        };
        if server != BROKER_SERVER_NAME || name != EXPORT_VISUAL_TOOL {
            return None;
        }
        ExportVisualResult::parse(output)
    }

    /// The lifecycle this Activity settles through, or `None` for the kinds
    /// that report a moment rather than work in progress.
    pub const fn status(&self) -> Option<ActivityStatus> {
        match self {
            Self::Approval { outcome, .. } => Some(match outcome {
                ApprovalOutcome::Pending
                | ApprovalOutcome::SubmissionRejected
                | ApprovalOutcome::Submitting => ActivityStatus::Active,
                ApprovalOutcome::Decided => ActivityStatus::Completed,
                _ => ActivityStatus::Failed,
            }),
            Self::Questionnaire { outcome, .. } => Some(match outcome {
                QuestionnaireOutcome::Pending
                | QuestionnaireOutcome::SubmissionRejected
                | QuestionnaireOutcome::Submitting => ActivityStatus::Active,
                QuestionnaireOutcome::Answered | QuestionnaireOutcome::Declined => {
                    ActivityStatus::Completed
                }
                _ => ActivityStatus::Failed,
            }),
            Self::Status { .. }
            | Self::Error { .. }
            | Self::ModelCalls { .. }
            | Self::Route { .. }
            | Self::Reroute { .. }
            | Self::Unknown { .. } => None,
            Self::Command { status, .. }
            | Self::FileChange { status, .. }
            | Self::ToolCall { status, .. }
            | Self::Reasoning { status, .. }
            | Self::Subagent { status, .. }
            | Self::Compaction { status, .. }
            | Self::Move { status, .. } => Some(*status),
            Self::WatchOutcome { status, .. } => Some(match status {
                WatchOutcomeStatus::Completed | WatchOutcomeStatus::Updated => {
                    ActivityStatus::Completed
                }
                WatchOutcomeStatus::Failed => ActivityStatus::Failed,
                WatchOutcomeStatus::Stopped => ActivityStatus::Interrupted,
                WatchOutcomeStatus::Unknown => ActivityStatus::Unknown,
            }),
        }
    }
}

/// One decision of a Route, in Provider-neutral terms: what a Transcript says
/// of it wherever it reads one.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RouteDecision {
    /// The plan the Route set out on, in the order its Models act. A Route of
    /// one step is one Model answering alone.
    Chosen { steps: Vec<RouteStep> },
    /// A review of another Model's work reached its verdict. `detail` is the
    /// reviewer's own account: display text, never parsed.
    Verdict {
        reviewer: ModelId,
        verdict: RouteVerdict,
        detail: Option<String>,
    },
    /// The Route passed the work to another Model.
    Handoff { to: ModelId },
    /// Part or all of the Route failed. `failed` names the Model that did,
    /// where one did rather than the routing; `stand_in` the Model running in
    /// its place, where the Provider said; `reason` is the Provider's account,
    /// as display text.
    Fallback {
        failed: Option<ModelId>,
        stand_in: Option<ModelId>,
        reason: Option<String>,
    },
    /// The Route ended without a commit, by an interrupt or a crash: its
    /// Provider kept none of its conversation, though its file changes remain.
    Discarded { provider: ProviderId },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// One Model's part in a Route's plan.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RouteStep {
    pub model: ModelId,
    pub action: RouteAction,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum RouteAction {
    /// Does the work the Prompt asked for.
    Works,
    /// Reviews another Model's work.
    Reviews,
    /// Takes the work over if a review finds it wanting.
    Revises,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum RouteVerdict {
    Accepted,
    Rejected,
    /// The review ended with a verdict Shaman cannot read.
    Unread,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// What a Reroute says: which Provider switched the Turn from which Model to
/// which, and why.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Reroute {
    /// The Provider whose Models `from` and `to` name.
    pub provider: ProviderId,
    /// The Model the Provider was running, where it said.
    pub from: Option<ModelId>,
    /// The Model the Provider runs from here on.
    pub to: ModelId,
    /// Why the Provider switched, in words it gave or Shaman gave its reason,
    /// where it gave one: display text, never parsed.
    pub reason: Option<String>,
}

impl Reroute {
    /// The Reroute in the one line every reader of a Transcript meets it in,
    /// calling a Provider what `provider_name` says it is called and each
    /// Model what `model_name` says.
    pub fn sentence(
        &self,
        provider_name: impl FnOnce(&ProviderId) -> String,
        model_name: impl Fn(&ModelId) -> String,
    ) -> String {
        let provider = provider_name(&self.provider);
        let to = model_name(&self.to);
        let mut sentence = match &self.from {
            Some(from) => format!("{provider} rerouted from {} to {to}", model_name(from)),
            None => format!("{provider} rerouted to {to}"),
        };
        if let Some(reason) = &self.reason {
            sentence.push_str(": ");
            sentence.push_str(reason);
        }
        sentence
    }
}

impl RouteDecision {
    /// The decision in the one line every reader of a Transcript meets it in,
    /// calling a Provider what `provider_name` says it is called.
    pub fn sentence(&self, provider_name: impl FnOnce(&ProviderId) -> String) -> String {
        match self {
            Self::Chosen { steps } => {
                let plan = steps
                    .iter()
                    .enumerate()
                    .map(|(index, step)| match step.action {
                        RouteAction::Works if index == 0 => step.model.to_string(),
                        RouteAction::Works => format!("then {}", step.model),
                        RouteAction::Reviews => format!("reviewed by {}", step.model),
                        RouteAction::Revises => format!("revised by {} if needed", step.model),
                        RouteAction::Unknown => format!("then {}", step.model),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("Route: {plan}")
            }
            Self::Verdict {
                reviewer, verdict, ..
            } => match verdict {
                RouteVerdict::Accepted => format!("{reviewer} accepted the work"),
                RouteVerdict::Rejected => format!("{reviewer} rejected the work"),
                RouteVerdict::Unread => format!("{reviewer} finished reviewing the work"),
                RouteVerdict::Unknown => format!("{reviewer} finished reviewing the work"),
            },
            Self::Handoff { to } => format!("Handed off to {to}"),
            Self::Fallback {
                failed, stand_in, ..
            } => match (failed, stand_in) {
                (None, Some(stand_in)) => format!("Route failed; {stand_in} stood in"),
                (None, None) => "Route failed".to_owned(),
                (Some(failed), Some(stand_in)) => format!("{failed} failed; {stand_in} stood in"),
                (Some(failed), None) => format!("{failed} failed"),
            },
            Self::Discarded { provider } => format!(
                "{} discarded this Route's conversation: its file changes remain, and the Agent \
                 won't remember this work",
                provider_name(provider)
            ),
            Self::Unknown => "Route: a decision this build does not know".to_owned(),
        }
    }

    /// What the Provider said of the decision beyond [`Self::sentence`], where it said anything.
    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Verdict { detail, .. } => detail.as_deref(),
            Self::Fallback { reason, .. } => reason.as_deref(),
            Self::Chosen { .. } | Self::Handoff { .. } | Self::Discarded { .. } => None,
            Self::Unknown => None,
        }
    }
}

/// A measured context occupancy, independent of cumulative Usage and Cost.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ContextFill {
    pub occupied_tokens: u64,
    /// The raw Model window; zero is treated as unknown by consumers.
    pub capacity_tokens: Option<u64>,
}

/// A Session's Prompt Cache as its latest Turn left it: the moment it lapses,
/// leaving the Session cold, the Model whose call wrote it, the Lapse Penalty
/// its next Prompt pays once it has, and when a scheduled Compaction pending
/// ahead of the lapse falls due.
///
/// A reader judges whether each moment has passed against its own wall clock,
/// as it reads every other Session timestamp, so a client on another machine
/// is out by however far the two clocks disagree.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PromptCache {
    pub lapses_at: SessionTimestamp,
    /// The Turn whose output last wrote the cache and set this moment, where
    /// a Turn of the Session's did: one that wrote nothing leaves the cache,
    /// and this, as they stood.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written_in: Option<TurnId>,
    /// The Model whose call last wrote the cache: the Actual Model, where the
    /// Provider named it, and otherwise the Model the Turn selected.
    pub written_by: ModelId,
    /// How long the Provider keeps the cache that call wrote, in
    /// milliseconds, where it said or Shaman infers or assumes it. It says only
    /// when the cache lapses: [`Self::write_price`] says what writing it cost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifetime_ms: Option<u64>,
    /// Which of the Provider's write prices the call that wrote the cache
    /// paid, which writing it afresh pays again.
    #[serde(default, skip_serializing_if = "CacheWritePrice::is_default")]
    pub write_price: CacheWritePrice,
    /// The largest prompt, in tokens, the call that wrote the cache could
    /// send, where the Provider said: a Provider pricing by tier priced that
    /// call at the tier the limit falls in, whatever the context held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_limit_tokens: Option<u64>,
    /// Shaman's forecast, never stored: absent where the Context Fill or the
    /// token prices it is figured from are unknown, never zero for want of
    /// them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lapse_penalty: Option<LapsePenalty>,
    /// When Shaman's scheduled Compaction of the Session falls due, a lead
    /// before the lapse, where one is pending: Shaman would begin it then, as
    /// things stand. Shaman's judgement, never stored, and withdrawn as soon as
    /// anything rules it out or the Compaction begins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_due_at: Option<SessionTimestamp>,
}

/// Which of its cache-write prices a Provider charges a call that writes the
/// Prompt Cache. It is what the Provider's adapter says of the write — read
/// off whatever that Provider states, its lifetime included where that is
/// all it states — and the generic layer never reads it off how long the
/// cache is kept, which there only says when it lapses. A Provider
/// reports [`Self::Default`] unless it says the write paid another price,
/// and [`Self::Unlisted`] only where it names a price Shaman has no rate for.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum CacheWritePrice {
    /// The price for the Provider's default lifetime, which is also what a
    /// write the Provider says nothing more of paid.
    #[default]
    Default,
    /// The Provider's price for a cache kept an hour.
    Hour,
    /// A price the Provider names for the write that no rate is listed for,
    /// so the write is known and its cost is not; never a write of unknown
    /// price, which is [`Self::Default`]. A price a newer side names that
    /// this build does not know reads as one, since it has no rate for it
    /// either.
    #[serde(other)]
    Unlisted,
}

impl CacheWritePrice {
    pub fn is_default(&self) -> bool {
        *self == Self::Default
    }
}

impl PromptCache {
    /// Whether the cache has lapsed by `now`, leaving the Session cold.
    pub fn has_lapsed(&self, now: SessionTimestamp) -> bool {
        now >= self.lapses_at
    }
}

/// Shaman's forecast, in USD, of what a cold Session's next Prompt costs beyond
/// what it would have cost warm. It is a type of its own rather than a
/// [`Cost`] so that it can never be recorded as one, nor reach Usage
/// Metrics. Held in billionths of one USD, as a Cost is, and never negative.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct LapsePenalty(u64);

impl LapsePenalty {
    /// A forecast of `usd`, held at zero where the figure would run negative,
    /// and absent where it is not finite or lies beyond what billionths of a
    /// USD hold.
    pub fn from_usd(usd: f64) -> Option<Self> {
        if !usd.is_finite() {
            return None;
        }
        let nano_usd = (usd.max(0.0) * Cost::NANO_USD_PER_USD).round();
        (nano_usd < u64::MAX as f64).then_some(Self(nano_usd as u64))
    }

    pub const fn from_nano_usd(nano_usd: u64) -> Self {
        Self(nano_usd)
    }

    pub const fn nano_usd(self) -> u64 {
        self.0
    }

    pub fn as_usd(self) -> f64 {
        self.0 as f64 / Cost::NANO_USD_PER_USD
    }
}

impl Serialize for LapsePenalty {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_f64(self.as_usd())
    }
}

impl<'de> Deserialize<'de> for LapsePenalty {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let usd = f64::deserialize(deserializer)?;
        if usd < 0.0 {
            return Err(D::Error::custom("a Lapse Penalty is never negative"));
        }
        Self::from_usd(usd).ok_or_else(|| D::Error::custom("a Lapse Penalty is a USD figure"))
    }
}

travels_as!(LapsePenalty, f64);

#[cfg(test)]
mod newer_kind_tests {
    use serde_json::json;

    use super::*;

    /// A newer side's kind reads as the fallback, whichever way the enum
    /// tells its kinds apart, and a kind this build knows is read as strictly
    /// as its shape asks.
    #[test]
    fn a_kind_this_build_does_not_know_reads_as_the_fallback_of_every_shape() {
        // A kind named alone.
        assert_eq!(
            serde_json::from_value::<TurnStatus>(json!("paused")).unwrap(),
            TurnStatus::Unknown
        );
        // A kind named by its tag, with fields beside it.
        assert_eq!(
            serde_json::from_value::<FileChange>(json!({ "kind": "chmod", "mode": 755 })).unwrap(),
            FileChange::Unknown
        );
        // A kind wrapped as an object's one key, holding data.
        assert_eq!(
            serde_json::from_value::<Way>(json!({ "quic": { "address": "a:1" } })).unwrap(),
            Way::Unknown
        );
        assert_eq!(
            serde_json::from_value::<Way>(json!("quic")).unwrap(),
            Way::Unknown
        );
        let relay = Way::Relay("relay.example".to_owned());
        assert_eq!(
            serde_json::from_value::<Way>(serde_json::to_value(&relay).unwrap()).unwrap(),
            relay
        );
        assert!(
            serde_json::from_value::<Way>(json!({ "direct": "not an address" })).is_err(),
            "a kind this build knows is never taken for one it does not"
        );
    }

    /// A listing passes over an item of a readability this build does not
    /// know, and refuses one of a readability it knows that will not read.
    #[test]
    fn a_listing_passes_over_an_item_of_a_readability_this_build_does_not_know() {
        let unreadable = json!({
            "readability": "unreadable",
            "summary": {
                "id": SessionId::new(),
                "title": "Kept",
                "created_at": 1,
                "updated_at": 2,
            },
        });
        let read: SessionListing = serde_json::from_value(json!([
            unreadable,
            { "readability": "partly_readable", "summary": { "anything": true } },
        ]))
        .unwrap();
        assert_eq!(read.0.len(), 1);
        assert_eq!(read.0[0].title(), "Kept");
        assert!(
            serde_json::from_value::<SessionListing>(json!([
                { "readability": "unreadable", "summary": { "title": 3 } },
            ]))
            .is_err()
        );
    }

    #[test]
    fn an_activity_of_a_kind_this_build_does_not_know_reads_as_a_placeholder() {
        let id = ActivityId::new();
        let turn_id = TurnId::new();
        let sent = json!({
            "kind": "deploy_preview",
            "id": id,
            "turn_id": turn_id,
            "status": "active",
            "url": "https://preview.example.test",
        });

        let read = serde_json::from_value::<Activity>(sent).expect("an unknown kind still reads");

        assert_eq!(
            read,
            Activity::Unknown {
                id,
                turn_id: Some(turn_id),
                kind: "deploy_preview".to_owned(),
            }
        );
        assert_eq!(read.id(), id);
        assert_eq!(read.turn_id(), Some(turn_id));
        assert_eq!(read.status(), None, "nothing is known of how it settles");
    }

    /// One Activity of every kind this build knows.
    fn one_of_every_kind() -> Vec<Activity> {
        let id = ActivityId::new;
        let turn_id = TurnId::new();
        let at = |path: &str| MoveLocation {
            execution_directory: ExecutionDirectory {
                path: PathBuf::from(path),
            },
            branch: None,
        };
        vec![
            Activity::Approval {
                id: id(),
                turn_id,
                approval: Approval {
                    id: ApprovalId::new(),
                    subject: approval::ApprovalSubject::Read {
                        path: PathBuf::from("notes.txt"),
                    },
                    reason: None,
                },
                tool_activity_id: None,
                detail_truncated: false,
                outcome: ApprovalOutcome::Pending,
                decision: None,
                follow_up_error: None,
                asked_at: None,
            },
            Activity::Questionnaire {
                id: id(),
                turn_id,
                questionnaire: Questionnaire {
                    id: QuestionnaireId::new(),
                    questions: Vec::new(),
                },
                outcome: QuestionnaireOutcome::Pending,
                answer: None,
                author: None,
                asked_at: None,
                settled_at: None,
            },
            Activity::Status {
                id: id(),
                turn_id,
                text: "Planning".to_owned(),
            },
            Activity::Error {
                id: id(),
                turn_id,
                text: "Build failed".to_owned(),
            },
            Activity::ModelCalls {
                id: id(),
                turn_id,
                calls: Vec::new(),
            },
            Activity::Command {
                read: None,
                id: id(),
                turn_id,
                status: ActivityStatus::Active,
                command: "cargo test".to_owned(),
                cwd: None,
                output: String::new(),
                output_truncated: false,
                exit_status: None,
            },
            Activity::FileChange {
                id: id(),
                turn_id,
                status: ActivityStatus::Active,
                changes: Vec::new(),
                diff_summary: None,
            },
            Activity::ToolCall {
                read: None,
                id: id(),
                turn_id,
                status: ActivityStatus::Active,
                name: "search".to_owned(),
                server: None,
                input: String::new(),
                input_truncated: false,
                output: String::new(),
                output_truncated: false,
                omitted_parts: 0,
                pictures: Vec::new(),
                progress: None,
            },
            Activity::Reasoning {
                id: id(),
                turn_id,
                status: ActivityStatus::Active,
                title: None,
                content: String::new(),
                content_truncated: false,
                duration_ms: None,
            },
            Activity::Subagent {
                id: id(),
                turn_id,
                status: ActivityStatus::Active,
                name: "explore".to_owned(),
                description: "Map the seams".to_owned(),
                model: None,
                session_id: SessionId::new(),
                brokered: false,
                duration_ms: None,
                delegated_at: None,
                origin: None,
                origin_fingerprint: None,
                workspace_path: None,
            },
            Activity::WatchOutcome {
                id: id(),
                turn_id,
                status: WatchOutcomeStatus::Completed,
                description: "CI".to_owned(),
                summary: None,
            },
            Activity::Compaction {
                id: id(),
                turn_id,
                status: ActivityStatus::Active,
                trigger: CompactionTrigger::Manual,
                instructions: None,
                before_tokens: None,
                after_tokens: None,
                error: None,
                summary: None,
                summary_truncated: false,
            },
            Activity::Route {
                id: id(),
                turn_id,
                decision: RouteDecision::Handoff {
                    to: ModelId::new("second"),
                },
            },
            Activity::Reroute {
                id: id(),
                turn_id,
                reroute: Reroute {
                    provider: ProviderId::new("copilot"),
                    from: None,
                    to: ModelId::new("second"),
                    reason: None,
                },
            },
            Activity::Move {
                id: id(),
                status: ActivityStatus::Active,
                from: at("before"),
                to: at("after"),
                error: None,
                new_worktree: false,
                to_checkout: None,
                settled_at: None,
            },
        ]
    }

    #[test]
    fn every_kind_this_build_knows_is_written_and_read_back_as_itself() {
        let activities = one_of_every_kind();
        let kinds = activities
            .iter()
            .map(|activity| activity.known_kind().expect("a kind this build knows"))
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(
            kinds.len(),
            activities.len(),
            "one of each kind, none twice"
        );

        for activity in activities {
            let written = serde_json::to_value(&activity).expect("encode the Activity");
            assert_eq!(
                KnownActivityKind::deserialize(&written["kind"]).ok(),
                activity.known_kind(),
                "{written} is written under the kind it is"
            );
            assert_eq!(
                serde_json::from_value::<Activity>(written).expect("decode the Activity"),
                activity,
                "a kind this build knows is never read back as a placeholder"
            );
        }
    }

    #[test]
    fn a_placeholder_is_written_again_as_the_same_placeholder() {
        let placeholder = Activity::Unknown {
            id: ActivityId::new(),
            turn_id: None,
            kind: "deploy_preview".to_owned(),
        };

        let written = serde_json::to_value(&placeholder).expect("a placeholder is written");

        assert_eq!(
            written,
            json!({ "kind": "deploy_preview", "id": placeholder.id() }),
            "it belongs to no Turn, so it names none"
        );
        assert_eq!(
            serde_json::from_value::<Activity>(written).expect("read again"),
            placeholder
        );
    }

    #[test]
    fn a_kind_this_build_knows_is_never_taken_for_an_unknown_one() {
        let status = Activity::Status {
            id: ActivityId::new(),
            turn_id: TurnId::new(),
            text: "Thinking".to_owned(),
        };
        let written = serde_json::to_value(&status).expect("encode a Status");
        assert_eq!(written["kind"], json!("status"));
        assert_eq!(
            serde_json::from_value::<Activity>(written).expect("decode a Status"),
            status
        );

        let malformed = json!({
            "kind": "status",
            "id": ActivityId::new(),
            "turn_id": TurnId::new(),
        });
        assert!(
            serde_json::from_value::<Activity>(malformed).is_err(),
            "a known kind missing what it requires is refused, not passed over"
        );
        assert!(
            serde_json::from_value::<Activity>(json!({ "kind": "deploy_preview" })).is_err(),
            "even an unknown kind names the Activity it is"
        );
    }

    #[test]
    fn a_change_of_a_kind_this_build_does_not_know_reads_as_unknown_on_every_stream() {
        let sent = json!({ "type": "session_mood_changed", "mood": "sunny" });

        assert_eq!(
            serde_json::from_value::<SessionChange>(sent.clone()).expect("a Session change"),
            SessionChange::Unknown
        );
        assert_eq!(
            serde_json::from_value::<SessionCatalogChange>(sent.clone()).expect("a catalog change"),
            SessionCatalogChange::Unknown
        );
        assert_eq!(
            serde_json::from_value::<SubagentTreeChange>(sent).expect("a tree change"),
            SubagentTreeChange::Unknown
        );
        assert!(
            serde_json::from_value::<SessionChange>(json!({ "type": "title_changed" })).is_err(),
            "a known change missing what it requires is refused, not passed over"
        );
    }

    #[test]
    fn an_update_says_whether_it_skips_a_change() {
        let update = serde_json::from_value::<SessionUpdate>(json!({
            "session_id": SessionId::new(),
            "revision": 4,
            "changes": [
                { "type": "title_changed", "title": "Map the seams", "icon": null },
                { "type": "session_mood_changed", "mood": "sunny" },
            ],
        }))
        .expect("an update carrying an unknown change still reads");

        assert!(update.skips_a_change());
        assert!(
            !SessionUpdate {
                changes: update.changes[..1].to_vec(),
                ..update
            }
            .skips_a_change()
        );
    }

    fn tree() -> SubagentTreeSnapshot {
        SubagentTreeSnapshot {
            revision: SubagentTreeRevision(1),
            top_level: SubagentTreeTopLevel {
                session_id: SessionId::new(),
                title: "Map the seams".to_owned(),
                title_pending: false,
                working_since: None,
                monitoring_since: None,
                status: None,
                worked_ms: None,
                own_working_since: None,
                workspace_path: PathBuf::from("workspace"),
                workspace_icon: None,
                provider: None,
                model: None,
                needs_intervention: false,
                waiting: Default::default(),
                remote_parent: None,
            },
            subagents: Vec::new(),
        }
    }

    fn entry(
        session_id: SessionId,
        origin: Option<&str>,
        parent_session_id: SessionId,
        parent_origin: Option<&str>,
    ) -> SubagentTreeEntry {
        SubagentTreeEntry {
            session_id,
            origin: origin.map(str::to_owned),
            origin_fingerprint: origin.map(|_| "fingerprint".to_owned()),
            unanswered: false,
            parent_session_id,
            parent_origin: parent_origin.map(str::to_owned),
            spawn_order: 0,
            name: "explore".to_owned(),
            title: "Map the seams".to_owned(),
            model: None,
            status: ActivityStatus::Active,
            worked_ms: None,
            working_since: None,
            monitoring_since: None,
            needs_intervention: false,
            waiting: Waiting::default(),
            workspace_path: PathBuf::from("workspace"),
            workspace_icon: None,
            brokered: true,
            provider: None,
            queued_delegations: 0,
        }
    }

    #[test]
    fn a_tree_passes_over_a_change_this_build_does_not_know() {
        let mut tree = tree();
        let before = tree.clone();

        tree.apply(SubagentTreeChange::Unknown);

        assert_eq!(tree, before);
    }

    #[test]
    fn a_remote_subagent_removed_takes_what_stands_beneath_it_there_and_nothing_else() {
        let mut tree = tree();
        let top = tree.top_level.session_id;
        let local = SessionId::new();
        let remote = SessionId::new();
        let beneath_remote = SessionId::new();
        // A Session of the tree's own Server sharing the remote one's
        // identity is no part of it.
        let namesake = beneath_remote;
        tree.subagents = vec![
            entry(local, None, top, None),
            entry(remote, Some("studio"), top, None),
            entry(beneath_remote, Some("studio"), remote, Some("studio")),
            entry(namesake, None, local, None),
        ];

        tree.apply(SubagentTreeChange::SubagentRemoved {
            session_id: remote,
            origin: Some("studio".to_owned()),
        });

        assert_eq!(
            tree.subagents
                .iter()
                .map(|entry| (entry.origin.as_deref(), entry.session_id))
                .collect::<Vec<_>>(),
            [(None, local), (None, namesake)]
        );
    }

    #[test]
    fn a_subagent_moving_or_queueing_moves_its_entry_alone() {
        let mut tree = tree();
        let top = tree.top_level.session_id;
        let moved = SessionId::new();
        tree.subagents = vec![
            entry(moved, None, top, None),
            entry(moved, Some("studio"), top, None),
        ];

        tree.apply(SubagentTreeChange::SubagentWorkspaceChanged {
            session_id: moved,
            workspace_path: PathBuf::from("elsewhere"),
            workspace_icon: Some("rocket".to_owned()),
        });
        tree.apply(SubagentTreeChange::SubagentQueuedDelegationsChanged {
            session_id: moved,
            queued_delegations: 2,
        });

        assert_eq!(tree.subagents[0].workspace_path, PathBuf::from("elsewhere"));
        assert_eq!(tree.subagents[0].workspace_icon.as_deref(), Some("rocket"));
        assert_eq!(tree.subagents[0].queued_delegations, 2);
        assert_eq!(tree.subagents[1].workspace_path, PathBuf::from("workspace"));
        assert_eq!(tree.subagents[1].queued_delegations, 0);
    }
}

#[cfg(test)]
mod lapse_penalty_tests {
    use super::LapsePenalty;

    #[test]
    fn a_figure_that_is_no_number_is_no_penalty_rather_than_a_zero_one() {
        assert_eq!(LapsePenalty::from_usd(f64::NAN), None);
        assert_eq!(LapsePenalty::from_usd(f64::INFINITY), None);
        assert_eq!(
            LapsePenalty::from_usd(-0.5),
            Some(LapsePenalty::from_nano_usd(0))
        );
        assert_eq!(
            LapsePenalty::from_usd(1.25).map(LapsePenalty::nano_usd),
            Some(1_250_000_000)
        );
    }
}

/// What occupies a Session's context, as its Provider attributes it: the
/// Context Fill it measures, split by where the tokens came from. Answered live
/// while the Provider is running, or from the Session's last recorded breakdown
/// when it is not.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ContextBreakdown {
    pub fill: ContextFill,
    /// The part of the window the Provider holds back from the Agent, such
    /// as a compaction buffer or an output reserve, where it says.
    pub reserved_tokens: Option<u64>,
    /// The occupied context by source, in the Provider's own order.
    pub parts: Vec<ContextPart>,
    /// True when answered from the Session's last recorded breakdown because
    /// its Provider is not running now, rather than read live from the
    /// Provider. Absent on older wires, which only ever answered live.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recorded: bool,
}

/// One source's share of a [`ContextBreakdown`], with the items it is made
/// of where the Provider names them.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ContextPart {
    pub source: ContextSource,
    pub tokens: u64,
    pub items: Vec<ContextItem>,
}

/// Where tokens occupying a context came from.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ContextSource {
    SystemPrompt,
    /// Definitions of the Tools the Provider builds in.
    SystemTools,
    /// Definitions of the Tools MCP servers offer.
    McpTools,
    /// Instruction files the Provider loads, such as `CLAUDE.md` or
    /// `AGENTS.md`.
    Instructions,
    Skills,
    /// Definitions of the Agents the Provider can delegate to.
    Agents,
    /// The conversation itself.
    Messages,
    /// A source Shaman has no name of its own for, under the Provider's label.
    Other {
        label: String,
    },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// A named contributor to a [`ContextPart`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ContextItem {
    pub label: String,
    pub tokens: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Session {
    /// The latest reported occupancy of this Session alone.
    #[serde(default)]
    pub context_fill: Option<ContextFill>,
    /// When this Session's own Prompt Cache lapses, and what the lapse will
    /// add to its next Prompt. Absent where its Provider has no Cache
    /// Lifetime, or no Turn of it has written the cache yet. It describes
    /// this Session's context alone: a Subagent's is its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache: Option<PromptCache>,
    pub id: SessionId,
    pub workspace: Workspace,
    pub execution_directory: ExecutionDirectory,
    /// Where a Move asked while the Session's Provider process is at work will
    /// take it once that settles: a Turn of its own, run or owed, a native
    /// Subagent, or a Continuation owed (ADR 0059). Absent where none is pending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_move: Option<PendingMove>,
    pub checkout: Option<CheckoutAssociation>,
    pub agent_selection: Option<AgentSelection>,
    pub agent_selection_availability: ModelAvailability,
    /// The effective Approval Posture for this Session's immutable Provider.
    /// A pinned value is the durable Session override; otherwise it is the
    /// latest Server Setting. Sessions without a selected or supported
    /// Provider have no posture.
    #[serde(default)]
    pub approval_posture: Option<SessionApprovalPosture>,
    pub status: SessionStatus,
    /// When this Session's uninterrupted Working interval began, including
    /// work continued by surviving Subagents after its own Turn Settles.
    /// `None` means the whole Session subtree is no longer Working.
    #[serde(default)]
    pub working_since: Option<SessionTimestamp>,
    /// When this Session began Monitoring: nothing in its subtree is Working,
    /// but a Watch is still live and may wake its Agent into a Continuation.
    /// It counts from the later of when Working last ended and when the
    /// earliest live Watch started, so it never overlaps Working. `None`
    /// whenever the Session is Working or has no live Watch — and after every
    /// restart, since no Watch outlives its Provider process and the reading
    /// is never stored.
    #[serde(default)]
    pub monitoring_since: Option<SessionTimestamp>,
    /// The Session whose Turn spawned this one, present exactly when this is a
    /// Subagent's Session. A child is reachable only through its parent: it
    /// joins no Session listing, refuses Prompts, and is deleted along with
    /// the parent it names.
    #[serde(default)]
    pub parent: Option<SessionId>,
    /// The Session on a Peer that spawned this one through the Pairing,
    /// present exactly when this is a peer-owned remote brokered Subagent: a
    /// Subagent whose spawner lives on another Server, so it has no `parent`
    /// here (ADR-0095). It is a Subagent as one with a `parent` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_parent: Option<RemoteParent>,
}

/// What a Serving Server keeps of the Session on a Peer that spawned one of
/// its Sessions as a remote brokered Subagent (ADR-0095): which Peer owns it,
/// the spawner and the tree it stands in there, and the ceilings that tree's
/// own Server set, which this Server holds the Subagent's work to as well as
/// its own.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoteParent {
    /// The owning Peer, by the key fingerprint its Pairing authenticates:
    /// the one Peer that may delegate to, follow, move or delete the
    /// Subagent.
    pub peer_fingerprint: String,
    /// The name this Server knows the owning Peer by.
    pub peer_name: String,
    /// The Session on the Peer whose Turn spawned the Subagent.
    pub parent_session_id: SessionId,
    /// The top-level Session heading the spawner's tree on the Peer.
    pub root_session_id: SessionId,
    /// The name of the Agent that delegated, where the Peer gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegator_name: Option<String>,
    /// The name the Peer's Delegation gave the Subagent itself — which kind
    /// of agent it is, as its row on the Peer names it — where it gave one:
    /// what names the Subagent where it is opened apart from that row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_name: Option<String>,
    /// How many Sessions stand above the Subagent in its tree on the Peer.
    pub ancestor_depth: u32,
    /// The deepest tree the Peer allows.
    pub origin_max_depth: u32,
    /// How many brokered Subagents the Peer allows to work at once in one
    /// tree.
    pub origin_max_concurrent: u32,
    /// How far the spawner, and every Session above it on the Peer, may change
    /// things on a Forge, as the Peer last said: the Subagent, and everything
    /// beneath it here, may never change more (ADR-0112, added at protocol
    /// 145). A Peer that says nothing of it lets it change nothing. Boxed, since
    /// a Session carries this within it wherever it is passed.
    #[serde(default)]
    pub forge: Box<SpawnerForgeReach>,
}

impl Author {
    /// The Sidekick's Session this author names, where it names one of this
    /// Server's: a Sidekick on a Peer names none.
    pub fn sidekick_session(&self) -> Option<SessionId> {
        match self {
            Self::Sidekick { session_id, .. } => Some(*session_id),
            Self::PeerSidekick { .. } => None,
            Self::Unknown => None,
        }
    }
}

impl Session {
    /// Whether the Session works in the Repository `repository` identifies.
    pub fn stands_in_repository(&self, repository: &RepositoryId) -> bool {
        self.workspace
            .repository
            .as_deref()
            .is_some_and(|held| held.id == *repository)
    }

    /// Whether this is a Subagent's Session — a child of the Session whose
    /// Turn spawned it, here or on a Peer. Every property of being one keys
    /// off this single reading: excluded from listings and the catalog,
    /// refusing Prompts, and deleted with its parent.
    pub const fn is_subagent(&self) -> bool {
        self.parent.is_some() || self.remote_parent.is_some()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Session {
    /// An idle top-level Session working at the root of `workspace`, with no
    /// Agent yet, for a test that reads only where a Session is.
    pub fn for_tests(workspace: Workspace) -> Self {
        Self {
            pending_move: None,
            context_fill: None,
            prompt_cache: None,
            id: SessionId::new(),
            execution_directory: ExecutionDirectory {
                path: workspace.path.clone(),
            },
            workspace,
            checkout: None,
            agent_selection: None,
            agent_selection_availability: ModelAvailability::Available,
            approval_posture: None,
            status: SessionStatus::Idle,
            working_since: None,
            monitoring_since: None,
            parent: None,
            remote_parent: None,
        }
    }
}

/// The latest Turn facts a Session listing needs to derive its Standing. The
/// status and Settle moment travel together so a client never combines facts
/// from different Turns.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LatestTurnStatus {
    pub status: TurnStatus,
    pub settled_at: Option<SessionTimestamp>,
}

/// The server facts from which a listed Session's Standing is derived. Kept as
/// one value so every catalog change replaces the reading whole and Viewed
/// can be compared with the matching latest Turn.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionStandingInputs {
    /// Live Questionnaires and Approvals owned by descendants at any depth.
    #[serde(default)]
    pub subagent_interventions: Vec<SubagentInterventions>,
    /// Live Questionnaires awaiting an Answer in this Session.
    #[serde(default)]
    pub pending_questionnaires: Vec<QuestionnaireId>,
    /// Accepted submissions still awaiting Provider delivery; drafts stay disabled.
    #[serde(default)]
    pub submitting_questionnaires: Vec<QuestionnaireId>,
    /// Session revision at which live Questionnaire availability last changed.
    #[serde(default)]
    pub pending_questionnaires_revision: SessionRevision,
    /// Live Approvals awaiting a Decision in this Session.
    #[serde(default)]
    pub pending_approvals: Vec<ApprovalId>,
    /// Accepted Decisions still awaiting Provider delivery.
    #[serde(default)]
    pub submitting_approvals: Vec<ApprovalId>,
    /// Session revision at which live Approval availability last changed.
    #[serde(default)]
    pub pending_approvals_revision: SessionRevision,
    #[serde(default)]
    pub latest_turn: Option<LatestTurnStatus>,
    /// When any Client last reported this Session open in its main view.
    /// Shared server state rather than per-Client presentation.
    #[serde(default)]
    pub viewed_at: Option<SessionTimestamp>,
}

impl SessionStandingInputs {
    pub fn pending_questionnaire_count(&self) -> usize {
        self.pending_questionnaires.len()
            + self
                .subagent_interventions
                .iter()
                .map(|entry| entry.pending_questionnaires.len())
                .sum::<usize>()
    }

    /// What waits on the reader in this Session's own Transcript, by kind,
    /// without its Subagents'.
    pub fn waiting_of_its_own(&self) -> Waiting {
        Waiting::counted(
            self.pending_approvals.len(),
            self.pending_questionnaires.len(),
        )
    }

    pub fn pending_approval_count(&self) -> usize {
        self.pending_approvals.len()
            + self
                .subagent_interventions
                .iter()
                .map(|entry| entry.pending_approvals.len())
                .sum::<usize>()
    }

    pub fn from_turns(turns: &[Turn]) -> Self {
        Self {
            subagent_interventions: Vec::new(),
            pending_questionnaires: Vec::new(),
            submitting_questionnaires: Vec::new(),
            pending_questionnaires_revision: SessionRevision(0),
            pending_approvals: Vec::new(),
            submitting_approvals: Vec::new(),
            pending_approvals_revision: SessionRevision(0),
            latest_turn: turns.last().map(|turn| LatestTurnStatus {
                status: turn.status,
                settled_at: turn.settled_at,
            }),
            viewed_at: None,
        }
    }

    pub fn latest_turn_settled_as(&self, status: TurnStatus) -> bool {
        self.latest_turn.is_some_and(|latest| {
            latest.status == status
                && latest.settled_at.is_some_and(|settled_at| {
                    self.viewed_at.is_none_or(|viewed| settled_at > viewed)
                })
        })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionSummary {
    /// Ephemeral owning-Server reading, absent until checkout observation.
    #[serde(default)]
    pub checkout_state: Option<CheckoutSummary>,
    #[serde(flatten)]
    pub session: Session,
    pub title: String,
    /// Whether the Server is still deriving this Session's initial Title from
    /// its first Prompt. Ephemeral live state: clients render an initialising
    /// placeholder instead of the raw Prompt text while true, and clear it
    /// once derivation settles or the user renames the Session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_pending: bool,
    /// The Icon Catalog name standing beside this Session's Title, derived
    /// with that Title and carried apart from it so a reader searching a
    /// listing matches the words rather than the glyph in front of them.
    /// Absent for every Session whose derivation was skipped, failed, or
    /// predates the feature. Resolved to a glyph only at draw time, and
    /// drawn nowhere at all where the Catalog no longer carries the name.
    #[serde(default)]
    pub icon: Option<String>,
    /// When the user set this Session aside as done for now, and `None` while
    /// it is active. The marker and the moment are one field because a Session
    /// is settled exactly when there is a moment it was settled at — and a
    /// reader ordering the Sessions that were set aside needs that moment as
    /// much as the fact of it.
    #[serde(default)]
    pub settled_at: Option<SessionTimestamp>,
    /// The latest Turn facts used to derive this Session's Standing, and no
    /// latest Turn for a Session whose first Prompt has not begun one. Derived
    /// from the Turns rather than stored beside them, just like Working.
    #[serde(default)]
    pub standing_inputs: SessionStandingInputs,
    /// What this Session and its Subagent subtree have consumed together, and
    /// `None` where nothing has reported anything — which is every Session
    /// stored before Usage recording.
    ///
    /// Derived from the Turns rather than stored beside them, exactly as the
    /// Session's `working_since` is, so a listing can never disagree with the
    /// Session's own Transcript.
    #[serde(default)]
    pub total_usage: Option<UsageTotal>,
    /// This Session's own Cost, read exactly as [`SessionSnapshot::own_cost`]
    /// is, so a listing and an open Session never disagree about it.
    #[serde(default)]
    pub own_cost: Option<CostTotal>,
    /// The pull requests this Session links (Pull Request Links), each with
    /// what was last read of it. Moves with the Session wherever it Moves.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_pull_requests: Vec<SessionPullRequestLink>,
    pub created_at: SessionTimestamp,
    pub updated_at: SessionTimestamp,
    /// The issues this Session is about, as its Issue Links recorded them,
    /// oldest first: none for a Subagent's Session, which holds none
    /// (ADR-0110).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_issues: Vec<SessionIssueLink>,
}

/// One Session as a Server's listing gives it. It takes no fallback of its
/// own: the one list that carries it, [`SessionListing`], passes over an item
/// of a readability its reader does not know.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "readability", content = "summary", rename_all = "snake_case")]
pub enum SessionListItem {
    /// Boxed because a readable summary carries everything a Session states
    /// about itself — its Selection, its Workspace, its total Usage — while
    /// the unreadable one carries what little survived a Session Shaman could
    /// not decode.
    Readable(Box<SessionSummary>),
    Unreadable(UnreadableSessionSummary),
}

/// A Server's listing of its Sessions, as `GET /v1/sessions` answers it. An
/// item of a readability this build does not know is passed over, as of a
/// Session it could not show, and every other item is read as strictly as
/// its own shape asks.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "passed-over")))]
#[serde(transparent)]
pub struct SessionListing(pub Vec<SessionListItem>);

impl SessionListItem {
    /// The readabilities this build knows an item by.
    const READABILITIES: [&str; 2] = ["readable", "unreadable"];
}

impl<'de> Deserialize<'de> for SessionListing {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::<serde_json::Value>::deserialize(deserializer)?
            .into_iter()
            .filter(|item| {
                item.get("readability")
                    .and_then(serde_json::Value::as_str)
                    .is_none_or(|readability| SessionListItem::READABILITIES.contains(&readability))
            })
            .map(|item| SessionListItem::deserialize(item).map_err(serde::de::Error::custom))
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

impl SessionListItem {
    pub const fn id(&self) -> SessionId {
        match self {
            Self::Readable(summary) => summary.session.id,
            Self::Unreadable(summary) => summary.id,
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Self::Readable(summary) => &summary.title,
            Self::Unreadable(summary) => &summary.title,
        }
    }

    /// Whether the Server is still deriving this Session's initial Title from
    /// its first Prompt.
    pub const fn title_pending(&self) -> bool {
        match self {
            Self::Readable(summary) => summary.title_pending,
            Self::Unreadable(_) => false,
        }
    }

    /// The Icon Catalog name standing for this Session, when it has one. A
    /// Session Shaman could not read carries none, because an Icon is stored
    /// beside a Title that only a readable Session has.
    pub fn icon(&self) -> Option<&str> {
        match self {
            Self::Readable(summary) => summary.icon.as_deref(),
            Self::Unreadable(_) => None,
        }
    }

    pub const fn created_at(&self) -> SessionTimestamp {
        match self {
            Self::Readable(summary) => summary.created_at,
            Self::Unreadable(summary) => summary.created_at,
        }
    }

    pub const fn updated_at(&self) -> SessionTimestamp {
        match self {
            Self::Readable(summary) => summary.updated_at,
            Self::Unreadable(summary) => summary.updated_at,
        }
    }

    /// When this Session was set aside as done for now, and `None` while it is
    /// active. A Session Shaman could not read is never settled, because settling
    /// is a judgement about work a reader can still return to and prompting is
    /// what returns to it — neither of which an unreadable Session offers.
    pub const fn settled_at(&self) -> Option<SessionTimestamp> {
        match self {
            Self::Readable(summary) => summary.settled_at,
            Self::Unreadable(_) => None,
        }
    }

    /// When this Session's uninterrupted Working interval began across its
    /// whole Subagent subtree, and `None` where nothing is working. A Session
    /// Shaman could not read is never working, because work it cannot read is
    /// work it cannot run.
    pub const fn working_since(&self) -> Option<SessionTimestamp> {
        match self {
            Self::Readable(summary) => summary.session.working_since,
            Self::Unreadable(_) => None,
        }
    }

    /// When this Session began Monitoring, and `None` where it is Working or
    /// has no live Watch. A Session Shaman could not read is never Monitoring,
    /// for the same reason it is never Working.
    pub const fn monitoring_since(&self) -> Option<SessionTimestamp> {
        match self {
            Self::Readable(summary) => summary.session.monitoring_since,
            Self::Unreadable(_) => None,
        }
    }

    pub const fn readable(&self) -> Option<&SessionSummary> {
        match self {
            Self::Readable(summary) => Some(summary),
            Self::Unreadable(_) => None,
        }
    }

    pub const fn workspace(&self) -> Option<&Workspace> {
        match self {
            Self::Readable(summary) => Some(&summary.session.workspace),
            Self::Unreadable(summary) => summary.workspace.as_ref(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UnreadableSessionSummary {
    pub id: SessionId,
    pub title: String,
    pub created_at: SessionTimestamp,
    pub updated_at: SessionTimestamp,
    pub workspace: Option<Workspace>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionCatalogSnapshot {
    pub workspace_paths: WorkspacePaths,
    pub revision: SessionCatalogRevision,
    pub session_ids: Vec<SessionId>,
    /// One current reading per Worktree represented by the catalog. A client
    /// takes this set whole when it joins or rejoins the stream.
    pub checkout_states: Vec<CheckoutSummary>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionCatalogChange {
    /// Stored content proved unreadable; clients refresh the containing root.
    Invalidated {
        session_id: SessionId,
    },
    /// The owning Server's current reading of one Worktree.
    /// This is live presentation state rather than the recovery revision
    /// retained with the Session, so clients take it whole and may clear it.
    CheckoutStateChanged {
        checkout_id: CheckoutId,
        checkout_state: Option<CheckoutSummary>,
    },
    Created {
        session_id: SessionId,
    },
    Deleted {
        session_id: SessionId,
    },
    /// A Session's Title — and the Icon standing beside it — was replaced by
    /// a derivation. It rides the catalog stream rather than the Session's own,
    /// because a client subscribes only to the Sessions it has open while the
    /// Title it draws is for every Session it lists.
    TitleChanged {
        session_id: SessionId,
        title: String,
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        title_pending: bool,
    },
    /// A Session's initial Title derivation finished without replacing the
    /// Title (or otherwise moved [`SessionSummary::title_pending`]).
    TitlePendingChanged {
        session_id: SessionId,
        title_pending: bool,
    },
    /// A Session was set aside as done for now, or brought back. It rides the
    /// catalog stream for the same reason a Title does: every client lists the
    /// Session, and only some have it open.
    SettlementChanged {
        session_id: SessionId,
        settled_at: Option<SessionTimestamp>,
    },
    /// A Session's uninterrupted subtree Working interval began or ended, so
    /// what [`Session::working_since`] reads changed. It rides the catalog
    /// stream for the same reason the others do — every client lists the
    /// Session, and only some have it open — and it carries the new reading
    /// whole, so a listing in hand says the right thing before the ask that
    /// carries what the commit's own stamp moved.
    WorkingChanged {
        session_id: SessionId,
        working_since: Option<SessionTimestamp>,
    },
    /// A Session began or stopped Monitoring, so what
    /// [`Session::monitoring_since`] reads changed. It rides the catalog
    /// stream beside Working, and for the same reason: a Watch starting or
    /// settling moves no Turn, so nothing else a listing hears says so.
    MonitoringChanged {
        session_id: SessionId,
        monitoring_since: Option<SessionTimestamp>,
    },
    /// The inputs from which a listed Session's Standing is read changed when
    /// its latest Turn Settled or its live Questionnaires changed. It carries
    /// the reading whole so every client
    /// can revise its listing in place without asking for it again first.
    StandingInputsChanged {
        session_id: SessionId,
        inputs: SessionStandingInputs,
    },
    /// A Session's total — its own Turns and its Subagent subtree together —
    /// or its own Cost moved. It rides the catalog stream for the same reason Working does:
    /// every client lists the Session, and only some have it open. It carries
    /// the whole reading, and moves nothing else about the row, so a listing
    /// in hand is current the moment it lands.
    UsageChanged {
        session_id: SessionId,
        total_usage: Option<UsageTotal>,
        own_cost: Option<CostTotal>,
    },
    /// A Workspace's Icon was derived, or — once issue #360 lands a way to
    /// choose one — set. It rides the catalog stream because every client
    /// listing a Session rooted in that Workspace draws the same Icon beside
    /// it, whether or not that Session is open, and the Landing draws it
    /// beside the Workspace the client currently works in.
    WorkspaceIconChanged {
        workspace_id: WorkspaceId,
        icon: Option<String>,
    },
    /// A Workspace's Description was derived, set, or cleared. It rides the
    /// catalog stream for the reason its Icon does: every client may list a
    /// Session rooted in that Workspace, and the Workspace Picker draws the
    /// Description of whichever Workspace the reader is on.
    WorkspaceDescriptionChanged {
        workspace_id: WorkspaceId,
        description: Option<WorkspaceDescription>,
    },
    /// A Session's Issue Links changed (ADR-0110). It rides the catalog
    /// stream for the reason a Title does: every client lists the Session,
    /// and only some have it open. It carries every link the Session holds.
    LinkedIssuesChanged {
        session_id: SessionId,
        linked_issues: Vec<SessionIssueLink>,
    },
    /// Which pull request a Repository's branch has, as the Server last read
    /// it of the Forge, changed. It rides the catalog stream because every
    /// client listing a Session on that branch may draw it.
    BranchPullRequestChanged {
        status: BranchPullRequestStatus,
    },
    /// A Session's Pull Request Links, or what was last read of one, changed.
    /// It rides the catalog stream for the reason a Title does: every client
    /// lists the Session, and only some have it open.
    LinkedPullRequestsChanged {
        session_id: SessionId,
        linked_pull_requests: Vec<SessionPullRequestLink>,
    },
    /// A change of a kind this build was built without, from a Server newer
    /// than it (ADR-0078), passed over as [`SessionChange::Unknown`] is. No
    /// Server sends one of its own.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionCatalogUpdate {
    pub revision: SessionCatalogRevision,
    pub change: SessionCatalogChange,
}

/// The whole tree of Sessions one top-level Session heads, as the per-tree
/// subscription opens with it: that Session, then every Subagent's Session
/// beneath the one that spawned it. Asked for through any Session in the
/// tree, at any depth, it answers for the same tree, and names its top-level
/// Session so a client can tell whether two Sessions share one.
///
/// A Subagent spawned on a Remote stands in the tree with the Subagents
/// beneath it there, as that Remote says of them, each named by that Remote
/// as its `origin` (ADR-0095). A peer-owned remote Subagent asked for on the
/// Server holding it heads a tree of its own there, its `top_level` naming
/// the Peer that spawned it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SubagentTreeSnapshot {
    pub revision: SubagentTreeRevision,
    pub top_level: SubagentTreeTopLevel,
    /// Every Subagent's Session in the tree, depth-first: each follows the
    /// Session that spawned it, its own descendants follow it, and siblings
    /// stand in the order they spawned.
    pub subagents: Vec<SubagentTreeEntry>,
}

/// The top-level Session heading a tree.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SubagentTreeTopLevel {
    pub session_id: SessionId,
    pub title: String,
    /// Whether the top-level Session's initial Title is still being derived;
    /// see [`SessionSummary::title_pending`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_pending: bool,
    /// When the top-level Session's uninterrupted Working interval began —
    /// the reading its Sidebar row's Working duration rises from, work
    /// continued by surviving Subagents included — and `None` while nothing
    /// in the tree is Working.
    #[serde(default)]
    pub working_since: Option<SessionTimestamp>,
    /// When the top-level Session began Monitoring — nothing in the tree
    /// Working, and a Watch live somewhere in it — the reading its Sidebar
    /// row's Monitoring duration rises from; `None` otherwise.
    #[serde(default)]
    pub monitoring_since: Option<SessionTimestamp>,
    /// The Marker of the top-level Session's own work, as the tree's own
    /// entry for it gives it: `Active` while it works, and otherwise the
    /// outcome its latest Turn settled with. `None` for a
    /// Session that has neither worked nor is working.
    #[serde(default)]
    pub status: Option<ActivityStatus>,
    /// How long the top-level Session's own settled Turns worked, summed, as
    /// the tree's own entry for it counts it.
    #[serde(default)]
    pub worked_ms: Option<u64>,
    /// When the work the top-level Session itself is doing now began, while
    /// it does any, and `None` otherwise: what such an entry's time counts up
    /// from [`Self::worked_ms`] from. It may begin later than
    /// [`Self::working_since`], whose interval its Subagents' carrying on
    /// opens too.
    #[serde(default)]
    pub own_working_since: Option<SessionTimestamp>,
    /// Whether the top-level Session's own Transcript holds a live Approval
    /// or Questionnaire. Its Subagents' Interventions are theirs to say.
    #[serde(default)]
    pub needs_intervention: bool,
    /// What waits in the top-level Session's own Transcript, by kind; none
    /// from a Server that says only that something waits.
    #[serde(default, skip_serializing_if = "Waiting::is_empty")]
    pub waiting: Waiting,
    /// The Session on a Peer that spawned the top-level Session, where it is
    /// a peer-owned remote brokered Subagent heading the part of its tree
    /// this Server holds (ADR-0095).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_parent: Option<RemoteParent>,
    /// The presented root of the Workspace the top-level Session works in,
    /// which a client names it by as it names any Workspace.
    pub workspace_path: PathBuf,
    /// The Icon Catalog name of that Workspace's Icon, where it has one.
    #[serde(default)]
    pub workspace_icon: Option<String>,
    /// The Provider of the top-level Session's Agent Selection, where it has
    /// one.
    #[serde(default)]
    pub provider: Option<ProviderId>,
    /// The Model the top-level Session's Agent Selection names, where it
    /// names one.
    #[serde(default)]
    pub model: Option<ModelId>,
}

/// One Subagent's Session in a tree. It stands where the Subagent's spawn
/// left its row in the spawner's Transcript and is named by that row, but its
/// Marker and time are read from the Subagent's own Session's Turns, never
/// from any one row: a resumed Subagent is still one entry, and a resume or a
/// Continuation of its Session sets it Working again (ADR 0031).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SubagentTreeEntry {
    pub session_id: SessionId,
    /// The Remote the Subagent's Session lives on, by the name the Server
    /// heading the tree knows it by: a remote brokered Subagent, or one
    /// spawned beneath it there. Absent for a Session of that Server's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// The key fingerprint of the Remote `origin` names, as the Server
    /// heading the tree is paired with it. `origin` is that Server's own
    /// name, which means nothing to a reader on another Server; the key
    /// tells such a reader which Server it is, so one with a Pairing of its
    /// own to it can open the Subagent there. Absent with `origin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_fingerprint: Option<String>,
    /// Whether what its Remote says of the Subagent is not read now — the
    /// Remote does not answer — so it stands by what last named it, and
    /// nothing of its work is given as current: its Marker, time and
    /// Intervention are the last read, and are not drawn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unanswered: bool,
    /// The Session whose Turn spawned this Subagent: the top-level Session or
    /// another Subagent's, on the Server `parent_origin` names.
    pub parent_session_id: SessionId,
    /// The Remote the spawner's Session lives on, by the name the Server
    /// heading the tree knows it by: present for a Subagent spawned beneath
    /// a remote brokered Subagent there, and absent where the spawner is a
    /// Session of that Server's own — a remote brokered Subagent's own
    /// spawner among them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_origin: Option<String>,
    /// Where this Subagent stands among its spawner's Subagents, counting from
    /// zero in the order they spawned. It never changes once assigned.
    pub spawn_order: u32,
    /// Which kind of agent the Provider ran.
    pub name: String,
    /// What the Subagent was asked to do, as its spawn — or the Provider's
    /// latest update to it — described it. Where that describes nothing, the
    /// Subagent's Session's Title, or the Subagent's name where the Server
    /// holds no such Session.
    pub title: String,
    /// The latest Model the Provider confirmed for this Subagent, read from
    /// its rows in its spawner's Transcript. It is Provider evidence, never
    /// inherited from the parent's Agent Selection, and absent until the
    /// Provider supplies it (ADR 0025).
    #[serde(default)]
    pub model: Option<ModelId>,
    /// The Marker of the Subagent's Session's latest Turn: `Active` while
    /// that Turn works, and otherwise the outcome it settled with.
    pub status: ActivityStatus,
    /// How long the Subagent's settled Turns worked, summed. While it works
    /// this is the total its time counts up from; once it settles, the whole
    /// of it. `None` where it settled without Shaman learning when its work
    /// ended.
    pub worked_ms: Option<u64>,
    /// When the Turn the Subagent works in began, while it works, and `None`
    /// once it settles. A client ticks a working entry's time up from
    /// [`Self::worked_ms`] from here, as it ticks a Sidebar row's Working
    /// duration from its `working_since`.
    pub working_since: Option<SessionTimestamp>,
    /// When the Subagent's Session began Monitoring — a Watch live in its
    /// subtree and nothing there Working — and `None` otherwise. A settled
    /// Subagent whose Watches outlive it reads Monitoring here, which its
    /// entry says in place of its time (ADR 0030).
    #[serde(default)]
    pub monitoring_since: Option<SessionTimestamp>,
    /// Whether this Subagent's own Session holds a live Approval or
    /// Questionnaire. It is never rolled up: a Subagent whose descendant waits
    /// on an Intervention does not say so itself.
    #[serde(default)]
    pub needs_intervention: bool,
    /// What waits in this Subagent's own Session, by kind, rolled up no more
    /// than [`Self::needs_intervention`] is; none from a Server that says only
    /// that something waits.
    #[serde(default, skip_serializing_if = "Waiting::is_empty")]
    pub waiting: Waiting,
    /// The presented root of the Workspace the Subagent works in, on the
    /// Server it lives on, which a client names it by as it names any
    /// Workspace.
    pub workspace_path: PathBuf,
    /// The Icon Catalog name of that Workspace's Icon, where it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_icon: Option<String>,
    /// Whether Shaman spawned the Subagent through the Broker, as
    /// [`Activity::Subagent`]'s `brokered` says it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub brokered: bool,
    /// The Provider the Subagent runs on, where it is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderId>,
    /// How many Delegations wait queued for the Subagent's current work to
    /// end.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub queued_delegations: usize,
}

/// What waits on the reader in one Session of a tree: none where nothing
/// does, and an empty [`Waiting`] where its Server said only that something
/// does.
macro_rules! waits_in_tree {
    ($($kind:ty),*) => {$(
        impl $kind {
            /// What waits on the reader in this Session's own Transcript,
            /// where anything does.
            pub const fn waits(&self) -> Option<Waiting> {
                if self.needs_intervention {
                    Some(self.waiting)
                } else {
                    None
                }
            }
        }
    )*};
}
waits_in_tree!(SubagentTreeTopLevel, SubagentTreeEntry);

impl SubagentTreeEntry {
    /// Whether its own work goes on now, as far as its Server is heard.
    pub fn is_working(&self) -> bool {
        !self.unanswered && self.status == ActivityStatus::Active
    }

    /// Whether its own work has settled with Watches still holding it, or a
    /// Session beneath it, as far as its Server is heard.
    pub fn is_monitoring(&self) -> bool {
        !self.unanswered && self.status != ActivityStatus::Active && self.monitoring_since.is_some()
    }
}

impl SubagentTreeTopLevel {
    /// Whether its own work goes on now.
    pub fn is_working(&self) -> bool {
        self.status == Some(ActivityStatus::Active)
    }

    /// Whether its own work has settled with Watches still holding it, or a
    /// Session beneath it.
    pub fn is_monitoring(&self) -> bool {
        !self.is_working() && self.monitoring_since.is_some()
    }
}

/// One change to a tree after its snapshot. An entry never moves: a spawn
/// joins its spawner's Subagents last, and nothing else reorders them.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(
    clippy::large_enum_variant,
    reason = "each change is applied as soon as it arrives, so boxing a spawned entry would only \
              add an allocation"
)]
pub enum SubagentTreeChange {
    /// A Subagent spawned. Its spawner is already in the tree, and the entry
    /// comes last among that spawner's Subagents. A Subagent on a Remote
    /// that moved is carried whole by this change too, replacing the entry
    /// held for it by its Origin and identity: the changes below that name a
    /// Subagent by its identity alone name one of the tree's own Server.
    SubagentSpawned { entry: SubagentTreeEntry },
    /// A Subagent's latest Turn began or Settled — a resume or a Continuation
    /// setting it Working again, or its work settling as completed, failed,
    /// or interrupted — or its Session began or stopped Monitoring, so its
    /// Marker and time moved, carried whole. A Turn settling with a Watch
    /// still live moves both at once, in one change.
    SubagentWorkingChanged {
        session_id: SessionId,
        status: ActivityStatus,
        worked_ms: Option<u64>,
        working_since: Option<SessionTimestamp>,
        #[serde(default)]
        monitoring_since: Option<SessionTimestamp>,
    },
    /// A Subagent's name or Title changed, carried whole.
    SubagentRetitled {
        session_id: SessionId,
        name: String,
        title: String,
    },
    /// The Provider confirmed a Subagent's Model, or confirmed another one.
    /// It never withdraws one: a Model, once known, stays until replaced.
    SubagentModelChanged {
        session_id: SessionId,
        model: ModelId,
    },
    /// The top-level Session's Title changed.
    TopLevelRetitled {
        title: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        title_pending: bool,
    },
    /// The top-level Session began or stopped Working or Monitoring, or its
    /// own work moved: its new `working_since`, `monitoring_since`, Marker and
    /// time, carried whole, so Working giving way to Monitoring is one change.
    TopLevelWorkingChanged {
        working_since: Option<SessionTimestamp>,
        #[serde(default)]
        monitoring_since: Option<SessionTimestamp>,
        #[serde(default)]
        status: Option<ActivityStatus>,
        #[serde(default)]
        worked_ms: Option<u64>,
        #[serde(default)]
        own_working_since: Option<SessionTimestamp>,
    },
    /// The top-level Session moved to another Workspace, or its Workspace's
    /// Icon changed: where it works now, carried whole.
    TopLevelWorkspaceChanged {
        workspace_path: PathBuf,
        #[serde(default)]
        workspace_icon: Option<String>,
    },
    /// The top-level Session's Agent Selection changed: the Provider and
    /// Model it names now, carried whole.
    TopLevelAgentSelectionChanged {
        #[serde(default)]
        provider: Option<ProviderId>,
        #[serde(default)]
        model: Option<ModelId>,
    },
    /// Whether one Session of the tree — the top-level Session or any
    /// Subagent's — holds a live Intervention of its own changed, or what
    /// kind waits there did. A Server that says only whether one waits
    /// carries no `waiting`.
    NeedsInterventionChanged {
        session_id: SessionId,
        needs_intervention: bool,
        #[serde(default, skip_serializing_if = "Waiting::is_empty")]
        waiting: Waiting,
    },
    /// A Subagent left the tree, and every Subagent's Session beneath it
    /// with it — on the Remote `origin` names, where it lived on one: its
    /// Pairing ended, it was deleted there, or a Session spawned beneath a
    /// remote brokered Subagent is no longer held there.
    SubagentRemoved {
        session_id: SessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<String>,
    },
    /// How many Delegations wait queued for a Subagent's current work to end
    /// changed, carried whole.
    SubagentQueuedDelegationsChanged {
        session_id: SessionId,
        queued_delegations: usize,
    },
    /// A Subagent moved to another Workspace, or its Workspace's Icon
    /// changed: where it works now, carried whole.
    SubagentWorkspaceChanged {
        session_id: SessionId,
        workspace_path: PathBuf,
        #[serde(default)]
        workspace_icon: Option<String>,
    },
    /// The top-level Session was deleted, and every Session in its tree with
    /// it. It is the stream's last word: nothing follows it, and asking for
    /// the tree again finds no Session to answer for.
    TreeDeleted,
    /// A change of a kind this build was built without, from a Server newer
    /// than it (ADR-0078), passed over as [`SessionChange::Unknown`] is. No
    /// Server sends one of its own.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SubagentTreeUpdate {
    pub revision: SubagentTreeRevision,
    pub change: SubagentTreeChange,
}

impl SubagentTreeSnapshot {
    /// Takes up `change`, as every reader of the tree applies it after the
    /// snapshot: an entry is known by its Origin and identity together, so
    /// a Remote's Session or Subagent is never mistaken for one of the tree's
    /// own Server sharing its identity. The revision is the reader's to
    /// keep.
    pub fn apply(&mut self, change: SubagentTreeChange) {
        match change {
            SubagentTreeChange::SubagentSpawned { entry } => {
                match self.subagent_mut(entry.origin.as_deref(), entry.session_id) {
                    Some(held) => *held = entry,
                    None => self.subagents.push(entry),
                }
            }
            SubagentTreeChange::SubagentWorkingChanged {
                session_id,
                status,
                worked_ms,
                working_since,
                monitoring_since,
            } => {
                if let Some(entry) = self.subagent_mut(None, session_id) {
                    entry.status = status;
                    entry.worked_ms = worked_ms;
                    entry.working_since = working_since;
                    entry.monitoring_since = monitoring_since;
                }
            }
            SubagentTreeChange::SubagentRetitled {
                session_id,
                name,
                title,
            } => {
                if let Some(entry) = self.subagent_mut(None, session_id) {
                    entry.name = name;
                    entry.title = title;
                }
            }
            SubagentTreeChange::SubagentModelChanged { session_id, model } => {
                if let Some(entry) = self.subagent_mut(None, session_id) {
                    entry.model = Some(model);
                }
            }
            SubagentTreeChange::TopLevelRetitled {
                title,
                title_pending,
            } => {
                self.top_level.title = title;
                self.top_level.title_pending = title_pending;
            }
            SubagentTreeChange::TopLevelWorkingChanged {
                working_since,
                monitoring_since,
                status,
                worked_ms,
                own_working_since,
            } => {
                self.top_level.working_since = working_since;
                self.top_level.monitoring_since = monitoring_since;
                self.top_level.status = status;
                self.top_level.worked_ms = worked_ms;
                self.top_level.own_working_since = own_working_since;
            }
            SubagentTreeChange::TopLevelWorkspaceChanged {
                workspace_path,
                workspace_icon,
            } => {
                self.top_level.workspace_path = workspace_path;
                self.top_level.workspace_icon = workspace_icon;
            }
            SubagentTreeChange::TopLevelAgentSelectionChanged { provider, model } => {
                self.top_level.provider = provider;
                self.top_level.model = model;
            }
            SubagentTreeChange::NeedsInterventionChanged {
                session_id,
                needs_intervention,
                waiting,
            } => {
                if session_id == self.top_level.session_id {
                    self.top_level.needs_intervention = needs_intervention;
                    self.top_level.waiting = waiting;
                } else if let Some(entry) = self.subagent_mut(None, session_id) {
                    entry.needs_intervention = needs_intervention;
                    entry.waiting = waiting;
                }
            }
            SubagentTreeChange::SubagentRemoved { session_id, origin } => {
                self.remove_subagent(origin.as_deref(), session_id);
            }
            SubagentTreeChange::SubagentQueuedDelegationsChanged {
                session_id,
                queued_delegations,
            } => {
                if let Some(entry) = self.subagent_mut(None, session_id) {
                    entry.queued_delegations = queued_delegations;
                }
            }
            SubagentTreeChange::SubagentWorkspaceChanged {
                session_id,
                workspace_path,
                workspace_icon,
            } => {
                if let Some(entry) = self.subagent_mut(None, session_id) {
                    entry.workspace_path = workspace_path;
                    entry.workspace_icon = workspace_icon;
                }
            }
            // Nothing follows the tree's last word, and a change this build
            // does not know moves nothing it holds.
            SubagentTreeChange::TreeDeleted | SubagentTreeChange::Unknown => {}
        }
    }

    /// Removes the entry of the Subagent `session_id` on the Remote `origin`
    /// names, or on the tree's own Server where it names none, and every
    /// entry beneath it.
    fn remove_subagent(&mut self, origin: Option<&str>, session_id: SessionId) {
        let removed = (origin.map(str::to_owned), session_id);
        let parents = self
            .subagents
            .iter()
            .map(|entry| {
                (
                    (entry.origin.clone(), entry.session_id),
                    (entry.parent_origin.clone(), entry.parent_session_id),
                )
            })
            .collect::<HashMap<_, _>>();
        self.subagents.retain(|entry| {
            let mut at = (entry.origin.clone(), entry.session_id);
            // A Subagent cannot be its own ancestor, so a walk longer than
            // the tree is one round a cycle, and ends there.
            for _ in 0..=parents.len() {
                if at == removed {
                    return false;
                }
                match parents.get(&at) {
                    Some(parent) => at = parent.clone(),
                    None => break,
                }
            }
            true
        });
    }

    /// The entry of the Subagent `session_id` on the Remote `origin` names,
    /// or on the tree's own Server where it names none.
    fn subagent_mut(
        &mut self,
        origin: Option<&str>,
        session_id: SessionId,
    ) -> Option<&mut SubagentTreeEntry> {
        self.subagents
            .iter_mut()
            .find(|entry| entry.session_id == session_id && entry.origin.as_deref() == origin)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Prompt {
    pub id: PromptId,
    pub text: String,
    pub skill_invocations: Vec<SkillInvocation>,
    /// Explicit issue and pull request references in the user's words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<ReferenceBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentBinding>,
    pub delivery: PromptDelivery,
    pub admission_order: PromptOrder,
    pub status: PromptStatus,
    /// Why the Session withdrew a Cancelled Prompt of its own accord, where
    /// that decides whose composer its text returns to. Absent for every
    /// other Prompt, including one withdrawn because someone asked: an
    /// interrupt says so to the client that sent it (ADR 0024).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawal: Option<PromptWithdrawal>,
    /// Who sent the Prompt on the user's behalf; absent for the user's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<Author>,
    /// The Turn that took the Prompt, once one did: absent for one still
    /// waiting, withdrawn, or refused. A Server older than the one that
    /// stopped doing so recorded a steer still waiting as its Turn settled in
    /// that Turn, never taken (ADR 0087).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken: Option<PromptTaking>,
    /// The Turn whose Provider last refused this Prompt as a steer, where one
    /// did. While that Turn works the steer waits for it to end, is not asked
    /// again, and may be taken back by its writer; once it ends the steer
    /// follows the rule every waiting steer does, beginning the next Turn or
    /// withdrawn (ADR 0087). Absent for every Prompt no Provider refused,
    /// and from a Server that never marks one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_in: Option<TurnId>,
}

impl Prompt {
    /// Whether this is a steer its Provider refused that waits for the Turn
    /// that refused it, `active`, the Session's working Turn, to end: the
    /// one steer its writer may take back (ADR 0087).
    pub fn waits_refused(&self, active: Option<TurnId>) -> bool {
        self.status == PromptStatus::Pending
            && self.delivery == PromptDelivery::Steer
            && self.refused_in.is_some()
            && self.refused_in == active
    }
}

/// How a Prompt was taken: by the Turn begun for it, or by the working Turn
/// its Agent took it into as a steer, at the moment the Server committed it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PromptTaking {
    pub turn_id: TurnId,
    /// When the Turn took it, on the Server's own clock — every moment it
    /// stamps is ordered against every other, across all its Sessions.
    /// Filled by the authoritative store when the taking commits.
    pub taken_at: Option<SessionTimestamp>,
}

/// Why the Session withdrew a Prompt no one asked it to give back, recorded
/// on the Prompt so the client that wrote it can tell, whatever it saw of
/// the Session meanwhile, that the text is owed back to its composer.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case", tag = "reason")]
pub enum PromptWithdrawal {
    /// The Prompt was held behind `turn_id`, the Turn a Compaction request
    /// began, which settled without its Compaction completing and without
    /// delivering it. Behind a manual Compaction any such settling withdraws
    /// it, so it never reaches a context its writer expected compacted (ADR
    /// 0041); behind a scheduled one only an interrupt that reached its Turn
    /// before the Compaction completed does, or Shaman stopping with nothing
    /// left to deliver it (ADR 0073).
    CompactionUnfinished { turn_id: TurnId },
    /// The Prompt was a steer `turn_id` ended without taking: the Turn it
    /// was written to steer failed or was interrupted, a lost connection
    /// among the ways, or it completed, leaving the steer to begin or steer
    /// the next Turn, and an interrupt stopped the Session before that Turn
    /// took it. A steer written to join those a completed Turn left waiting
    /// names that Turn too. Written for work that did not go on, it goes back
    /// to its writer, and not to whoever interrupted, to choose again (ADR
    /// 0087). A client that does not know this reason reads the Prompt
    /// cancelled and gives nothing back.
    TurnEndedFirst { turn_id: TurnId },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// What one interrupt actually did. A Session that is Working only because it
/// owes a Turn to a Prompt it has not delivered has no Turn to stop, so
/// interrupting it withdraws that Prompt instead; the client that asked is
/// told which Prompt so it can return the text to its own composer, where
/// every other viewer only sees the Prompt go (ADR 0024).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case", tag = "outcome")]
pub enum InterruptOutcome {
    /// The interrupt stopped work already under way: an active Turn, or the
    /// Subagents that outlived one. So too where it stopped the Turn that
    /// steers a completed Turn left waiting were owed, withdrawing each to
    /// whoever wrote it, which names no Prompt for the client that asked
    /// (ADR 0087).
    StoppedWork,
    /// The interrupt withdrew a Prompt that had been admitted to begin a Turn
    /// and never delivered. The Prompt is carried as it now stands, Cancelled.
    WithdrewPrompt { prompt: Box<Prompt> },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// A request that a Session's Provider compact its context now, which begins
/// a Turn of its own holding that one Compaction (ADR 0041). Only an idle,
/// top-level Session on a Provider that compacts on request accepts it.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CompactSessionRequest {
    /// What the summary should keep, in the user's words: everything typed
    /// after `/compact`. A Provider that takes no instructions refuses a
    /// request carrying them rather than dropping them.
    #[serde(default)]
    pub instructions: Option<String>,
}

/// The disjoint measurements a Provider reported for one Turn. An absent
/// field means the Provider did not state it; a reported zero remains
/// `Some(0)`, so absence is never fabricated into a number.
#[derive(Clone, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Usage {
    pub fresh_input_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    /// A Provider-native usage figure retained for a future Provider-specific
    /// surface. Its unit belongs to that Provider and is deliberately not
    /// interpreted as dollars here.
    pub native_meter: Option<NativeMeter>,
}

/// A non-negative figure in a Provider's own metering unit. Like [`Cost`], it
/// uses billionths internally so a fractional native figure remains exact
/// across protocol and persistence round-trips; unlike Cost, its unit is not
/// assumed to be dollars.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct NativeMeter(u64);

impl NativeMeter {
    const FRACTIONS_PER_UNIT: f64 = 1_000_000_000.0;

    pub fn from_units(units: f64) -> Option<Self> {
        if !units.is_finite() || units < 0.0 || units > u64::MAX as f64 / Self::FRACTIONS_PER_UNIT {
            return None;
        }
        Some(Self((units * Self::FRACTIONS_PER_UNIT).round() as u64))
    }

    pub fn as_units(self) -> f64 {
        self.0 as f64 / Self::FRACTIONS_PER_UNIT
    }

    pub fn checked_add(self, other: Self) -> Option<Self> {
        self.0.checked_add(other.0).map(Self)
    }
}

impl Serialize for NativeMeter {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_f64(self.as_units())
    }
}

impl<'de> Deserialize<'de> for NativeMeter {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let units = f64::deserialize(deserializer)?;
        Self::from_units(units)
            .ok_or_else(|| D::Error::custom("native meter must be a non-negative figure"))
    }
}

travels_as!(NativeMeter, f64);

impl Usage {
    /// The compact figure shown to a reader: fresh input plus output and the
    /// reasoning within it. Cache traffic stays in the stored breakdown but
    /// does not inflate the displayed count.
    pub fn blended_tokens(&self) -> Option<u64> {
        blended_tokens(
            self.fresh_input_tokens,
            self.output_tokens,
            self.reasoning_tokens,
        )
    }
}

/// The one blend every surface states, taken in one place so a Turn's figure
/// and a Session's total can never be blended differently: fresh input plus
/// output and the reasoning within it, and absent where none of the three was
/// measured.
fn blended_tokens(
    fresh_input: Option<u64>,
    output: Option<u64>,
    reasoning: Option<u64>,
) -> Option<u64> {
    [fresh_input, output, reasoning]
        .into_iter()
        .flatten()
        .reduce(u64::saturating_add)
}

/// A non-negative dollar figure stored in billionths of one USD. The integer
/// representation keeps protocol equality and persistence exact while
/// retaining more precision than a compact surface can display.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Cost(u64);

impl Cost {
    const NANO_USD_PER_USD: f64 = 1_000_000_000.0;

    /// Admits a Provider's native USD figure, rejecting unknown, non-finite,
    /// negative, and unrepresentable values at the Provider boundary. A
    /// reported zero remains distinct from an absent, unknown Cost.
    pub fn from_usd(usd: f64) -> Option<Self> {
        if !usd.is_finite() || usd < 0.0 || usd > u64::MAX as f64 / Self::NANO_USD_PER_USD {
            return None;
        }
        Some(Self::from_nano_usd(
            (usd * Self::NANO_USD_PER_USD).round() as u64
        ))
    }

    pub const fn from_nano_usd(nano_usd: u64) -> Self {
        Self(nano_usd)
    }

    pub const fn nano_usd(self) -> u64 {
        self.0
    }

    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    pub fn checked_add(self, other: Self) -> Option<Self> {
        self.0.checked_add(other.0).map(Self)
    }

    /// Adds one Cost to another, holding at the largest representable figure
    /// rather than wrapping. A total that ran past every dollar a Provider
    /// could charge is a figure nobody will read, but it must not turn into a
    /// small one.
    pub const fn saturating_add(self, other: Self) -> Self {
        Self(self.0.saturating_add(other.0))
    }

    pub fn as_usd(self) -> f64 {
        self.nano_usd() as f64 / Self::NANO_USD_PER_USD
    }
}

/// A dollar figure that may run negative — an estimate, never a Cost, such
/// as what caching saved — in billionths of one USD, rounded as a Cost is.
/// Absent where `usd` is not finite or lies beyond what an `i64` of
/// billionths holds, so an estimate worked out from a rate gone wrong never
/// reads as a figure.
pub fn signed_nano_usd(usd: f64) -> Option<i64> {
    let nano_usd = (usd * Cost::NANO_USD_PER_USD).round();
    // `i64::MAX as f64` rounds up past `i64::MAX`, so it bounds from above
    // exclusively.
    (nano_usd.is_finite() && nano_usd >= i64::MIN as f64 && nano_usd < i64::MAX as f64)
        .then_some(nano_usd as i64)
}

impl Serialize for Cost {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_f64(self.as_usd())
    }
}

impl<'de> Deserialize<'de> for Cost {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let usd = f64::deserialize(deserializer)?;
        Self::from_usd(usd)
            .ok_or_else(|| D::Error::custom("Cost must be a non-negative USD figure"))
    }
}

travels_as!(Cost, f64);

/// Who computed a stored Cost. This is independent of whether an account's
/// billing arrangement made the Turn marginally chargeable.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum CostBasis {
    Reported,
    Estimated,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// The work one frozen Cost accounts for. A Turn measurement covers only the
/// Turn carrying it. A Session-subtree measurement is cumulative within one
/// Provider reporting lifetime and includes that Session and every descendant.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum CostCoverage {
    Turn,
    SessionSubtree {
        reporting_lifetime: String,
    },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CostRecord {
    pub cost: Cost,
    pub basis: CostBasis,
    pub coverage: CostCoverage,
    pub recorded_at: SessionTimestamp,
    pub is_partial: bool,
}

/// Attribution accompanying a Turn's current Cost. Earlier independent
/// reporting lifetimes remain as records so reconnecting cannot erase frozen
/// historical amounts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CostDetails {
    pub coverage: CostCoverage,
    pub recorded_at: SessionTimestamp,
    pub is_partial: bool,
    #[serde(default)]
    pub prior: Vec<CostRecord>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CostTotal {
    pub cost: Cost,
    pub is_partial: bool,
}

/// What a set of Turns consumed together: the token parts that add up, and
/// the Cost each Turn froze when it recorded its Usage. It is what a surface
/// states for a whole Session — its own Turns, and its Subagent subtree with
/// them.
///
/// Absence survives the sum, as it does on a Turn's [`Usage`]: a part no Turn
/// in the set reported stays absent rather than becoming a zero nobody
/// measured. Two of that Usage's fields are deliberately not here, because
/// neither is a quantity to add: a model context window belongs to one Turn's
/// model, and a native meter is in a unit only its Provider defines — the one
/// Provider that reports it already counts a whole Session, so summing two
/// would count the same spend twice.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UsageTotal {
    pub fresh_input_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub cost: Option<Cost>,
    #[serde(default)]
    pub cost_is_partial: bool,
}

impl UsageTotal {
    /// What one Turn contributes, or `None` where it recorded nothing at all —
    /// every Turn stored before Usage recording, and every Turn whose Provider
    /// never reported a measurement.
    pub fn of_turn(turn: &Turn) -> Option<Self> {
        let usage = turn.usage.as_ref();
        if usage.is_none() && turn.cost.is_none() {
            return None;
        }
        Some(Self {
            fresh_input_tokens: usage.and_then(|usage| usage.fresh_input_tokens),
            cache_read_tokens: usage.and_then(|usage| usage.cache_read_tokens),
            cache_write_tokens: usage.and_then(|usage| usage.cache_write_tokens),
            output_tokens: usage.and_then(|usage| usage.output_tokens),
            reasoning_tokens: usage.and_then(|usage| usage.reasoning_tokens),
            cost: turn.cost,
            cost_is_partial: turn
                .cost_details
                .as_ref()
                .is_some_and(|details| details.is_partial)
                || usage.is_some() && turn.cost.is_none(),
        })
    }

    /// What every Turn in `turns` consumed together, or `None` where none of
    /// them recorded anything — which is what keeps a Session with no Usage
    /// off every surface that would otherwise state a zero.
    pub fn of_turns<'a>(turns: impl IntoIterator<Item = &'a Turn>) -> Option<Self> {
        turns
            .into_iter()
            .filter_map(Self::of_turn)
            .reduce(Self::saturating_add)
    }

    /// Adds two totals part by part, holding at the largest representable
    /// figure rather than wrapping.
    ///
    /// A summed Cost is over the Turns that had one: a Turn whose price was
    /// never known contributes no dollars rather than voiding the figure
    /// beside it, which is how a Session already totals its own Turns. Only a
    /// total where nothing at all was priced is absent.
    pub fn saturating_add(self, other: Self) -> Self {
        Self {
            fresh_input_tokens: add_parts(self.fresh_input_tokens, other.fresh_input_tokens),
            cache_read_tokens: add_parts(self.cache_read_tokens, other.cache_read_tokens),
            cache_write_tokens: add_parts(self.cache_write_tokens, other.cache_write_tokens),
            output_tokens: add_parts(self.output_tokens, other.output_tokens),
            reasoning_tokens: add_parts(self.reasoning_tokens, other.reasoning_tokens),
            cost: match (self.cost, other.cost) {
                (None, None) => None,
                (held, added) => Some(
                    held.unwrap_or(Cost::from_nano_usd(0))
                        .saturating_add(added.unwrap_or(Cost::from_nano_usd(0))),
                ),
            },
            cost_is_partial: self.cost_is_partial || other.cost_is_partial,
        }
    }

    /// The compact figure a reader is shown, on the same terms as one Turn's
    /// [`Usage::blended_tokens`].
    pub fn blended_tokens(&self) -> Option<u64> {
        blended_tokens(
            self.fresh_input_tokens,
            self.output_tokens,
            self.reasoning_tokens,
        )
    }
}

impl Usage {
    /// Both readings' tokens together, part by part, holding at the largest
    /// representable count rather than wrapping, and keeping a part absent
    /// where neither states it. A native meter is in a unit only its
    /// Provider defines, so the two are added only where both state one.
    pub fn saturating_add(&self, other: &Self) -> Self {
        Self {
            fresh_input_tokens: add_parts(self.fresh_input_tokens, other.fresh_input_tokens),
            cache_read_tokens: add_parts(self.cache_read_tokens, other.cache_read_tokens),
            cache_write_tokens: add_parts(self.cache_write_tokens, other.cache_write_tokens),
            output_tokens: add_parts(self.output_tokens, other.output_tokens),
            reasoning_tokens: add_parts(self.reasoning_tokens, other.reasoning_tokens),
            native_meter: self
                .native_meter
                .zip(other.native_meter)
                .and_then(|(held, added)| held.checked_add(added)),
        }
    }
}

/// Adds one measured part to another, keeping absence where neither side
/// measured anything.
fn add_parts(held: Option<u64>, added: Option<u64>) -> Option<u64> {
    match (held, added) {
        (None, None) => None,
        (held, added) => Some(held.unwrap_or(0).saturating_add(added.unwrap_or(0))),
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(try_from = "TurnWire")]
pub struct Turn {
    pub id: TurnId,
    /// The Prompt whose delivery began this Turn, absent on a Turn no Prompt
    /// began — a Continuation, a Subagent Session's Turn opened by its spawn,
    /// or one a Compaction request began.
    pub prompt_id: Option<PromptId>,
    /// The request for a Compaction that began this Turn, where one did:
    /// the user's, or Shaman's own ahead of a Prompt Cache lapse (ADR 0041,
    /// 0073). Such a Turn has no user Message, its only content is that
    /// Compaction, and it Settles as the Compaction does and accepts no
    /// steer. Only Shaman knows which Turns it began this way, so whether a
    /// Compaction was manual or scheduled is read from here.
    pub compaction_requested: Option<CompactionRequest>,
    pub agent: Option<AgentIdentity>,
    pub status: TurnStatus,
    /// When the commit that delivered this Turn's opening Prompt landed, and
    /// when the commit that settled it landed. Both are absent on a Turn stored
    /// before Shaman recorded Turn timing, so a client states how long a Turn
    /// worked only when it knows.
    pub started_at: Option<SessionTimestamp>,
    pub settled_at: Option<SessionTimestamp>,
    /// Latest durable evidence that this Turn produced substantive output.
    #[serde(default)]
    pub last_output_at: Option<SessionTimestamp>,
    /// Absent on Turns stored before usage recording and on Turns whose
    /// Provider never reported a measurement.
    pub usage: Option<Usage>,
    /// Frozen when Usage is recorded; absent when no reliable dollar figure
    /// was available. A reported zero is known and distinct from absence.
    pub cost: Option<Cost>,
    pub cost_basis: Option<CostBasis>,
    #[serde(default)]
    pub cost_details: Option<CostDetails>,
    /// The parts of its Usage and Cost its Provider's evidence attributes to
    /// each Actual Model, each a running figure on the same terms as the
    /// Turn's own; whatever they leave uncovered stays with its Agent
    /// Selection. Empty where the Provider reported no such evidence, as on
    /// every Turn recorded before Shaman kept them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_shares: Vec<ModelShare>,
}

/// The part of a Turn's Usage and Cost its Provider's evidence attributes to
/// one Actual Model: the Model the work ran on, whether the Agent Selection
/// named it, routed to it, or the Provider rerouted to it.
///
/// A Share's figures are stated on the Turn's own terms. Its Usage is part
/// of the Turn's Usage, for the same work the Turn's Usage covers. Its Cost
/// shares the Turn's Cost Basis and Cost Coverage: where the Turn's Cost is
/// Turn-scoped, the Share's is what that Model's part of this Turn cost;
/// where the Turn's Cost is a running total within a reporting lifetime,
/// the Share's is that Model's running total within the same lifetime — the
/// cumulative figure, never this Turn's increment — and Cost Coverage takes
/// each Share's increments as it takes the Turn's.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModelShare {
    pub model: ModelId,
    pub usage: Usage,
    /// Absent where nothing priced that Model's part, which leaves it
    /// partial; never stated where the Turn states no Cost.
    pub cost: Option<Cost>,
    /// Whether some of that Model's part has no price, so `cost` says less
    /// than it cost.
    #[serde(default)]
    pub cost_is_partial: bool,
}

impl ModelShare {
    /// Whether the Share's work is wholly priced: it states a Cost, and
    /// none of its part is left out of it.
    pub fn is_priced(&self) -> bool {
        self.cost.is_some() && !self.cost_is_partial
    }
}

#[derive(Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
struct TurnWire {
    id: TurnId,
    prompt_id: Option<PromptId>,
    #[serde(default)]
    compaction_requested: Option<CompactionRequest>,
    agent: Option<AgentIdentity>,
    status: TurnStatus,
    started_at: Option<SessionTimestamp>,
    settled_at: Option<SessionTimestamp>,
    #[serde(default)]
    last_output_at: Option<SessionTimestamp>,
    usage: Option<Usage>,
    cost: Option<Cost>,
    cost_basis: Option<CostBasis>,
    #[serde(default)]
    cost_details: Option<CostDetails>,
    #[serde(default)]
    model_shares: Vec<ModelShare>,
}

impl TryFrom<TurnWire> for Turn {
    type Error = &'static str;

    fn try_from(turn: TurnWire) -> Result<Self, Self::Error> {
        if turn.cost.is_some() != turn.cost_basis.is_some() {
            return Err("a Turn Cost requires exactly one Cost Basis");
        }
        let turn = Self {
            id: turn.id,
            prompt_id: turn.prompt_id,
            compaction_requested: turn.compaction_requested,
            agent: turn.agent,
            status: turn.status,
            started_at: turn.started_at,
            settled_at: turn.settled_at,
            last_output_at: turn.last_output_at,
            usage: turn.usage,
            cost: turn.cost,
            cost_basis: turn.cost_basis,
            cost_details: turn.cost_details,
            model_shares: turn.model_shares,
        };
        if !turn.has_valid_opening() {
            return Err("a Turn is begun by a Prompt or a Compaction request, never both");
        }
        Ok(turn)
    }
}

impl Turn {
    pub const fn has_valid_cost_attribution(&self) -> bool {
        self.cost.is_some() == self.cost_basis.is_some()
    }

    /// Whether this Turn names at most one thing that began it: a Prompt or
    /// a Compaction request, never both.
    pub const fn has_valid_opening(&self) -> bool {
        !(self.compaction_requested.is_some() && self.prompt_id.is_some())
    }

    /// Whether a request for a Compaction, the user's or Shaman's, began this
    /// Turn.
    pub const fn begun_for_compaction(&self) -> bool {
        self.compaction_requested.is_some()
    }

    /// Whether this Turn is a Continuation: the one kind of Turn that begins
    /// with nothing asked — no Prompt, and no Compaction request. Named once
    /// here so every place that treats Continuations apart — admission, the
    /// steer sweep — asks the same question. A Subagent Session's Turn also
    /// carries no Prompt, but those Sessions take no Prompts at all, so the
    /// question never arises there.
    pub const fn is_continuation(&self) -> bool {
        self.prompt_id.is_none() && self.compaction_requested.is_none()
    }

    /// Whether a steer Prompt may join this Turn, which only a Turn a Prompt
    /// began accepts. A Continuation is settled by the next delivered Prompt,
    /// and a Turn a Compaction request began accepts no steer (ADR 0041), so
    /// a Prompt admitted while either runs begins a Turn of its own.
    pub const fn accepts_steer(&self) -> bool {
        self.prompt_id.is_some()
    }

    /// A Turn begun by no Prompt — a Continuation, or in a Subagent's Session
    /// the Turn a Delegation opens — run by `agent` where it is known: working,
    /// with nothing measured yet, and untimed until the commit that lands it
    /// stamps when it began.
    pub fn unprompted(agent: Option<AgentIdentity>) -> Self {
        Self {
            id: TurnId::new(),
            prompt_id: None,
            compaction_requested: None,
            agent,
            status: TurnStatus::Active,
            started_at: None,
            settled_at: None,
            last_output_at: None,
            usage: None,
            cost: None,
            cost_basis: None,
            cost_details: None,
            model_shares: Vec::new(),
        }
    }

    /// The Turn `request` begins (ADR 0041, 0073), run by `agent` where it is
    /// known: working, on nothing but the Compaction its Provider is about to
    /// report.
    pub fn requested_compaction(agent: Option<AgentIdentity>, request: CompactionRequest) -> Self {
        Self {
            compaction_requested: Some(request),
            ..Self::unprompted(agent)
        }
    }

    /// How long this Turn worked, from the commit that began it to the one
    /// that settled it; `None` while it works, or where either moment went
    /// unrecorded.
    pub fn worked_ms(&self) -> Option<u64> {
        self.settled_at?.0.checked_sub(self.started_at?.0)
    }
}

/// Provider evidence of the concrete Model used beneath a routed selection.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModelAttribution {
    pub provider: ProviderId,
    pub selected: ModelId,
    pub actual: ModelId,
}

/// Provider evidence of the concrete Model working in a Turn: the one last
/// seen executing, while nothing since contradicts it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkingModel {
    pub turn_id: TurnId,
    pub model: ModelAttribution,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Message {
    pub id: MessageId,
    pub turn_id: TurnId,
    pub role: MessageRole,
    pub status: MessageStatus,
    pub content: String,
    /// The concrete Model the Provider identified for this Agent Message
    /// beneath a routed selection, absent when it reported none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelAttribution>,
    /// Safe invocation records captured with a user Message. Agent Messages
    /// and Delegations always carry an empty list.
    pub skill_invocations: Vec<SkillInvocation>,
    /// Explicit issue and pull request references in the user's words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<ReferenceBinding>,
    /// The Attachments bound to labels in a user Message's content, carried
    /// from the Prompt it was delivered from. Agent Messages and Delegations
    /// always carry an empty list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentBinding>,
    /// What became of each picture an Agent Message names, read once as it
    /// stopped being written (ADR-0086): images first in the order written,
    /// then the links and code spans that yielded a Picture. Empty until
    /// then, and for every other Message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<MessagePicture>,
    /// Whether Shaman's cap cut the stored content short of what the Provider
    /// sent, so a client can say so without reading it out of `content`.
    pub truncated: bool,
    /// Who sent the Prompt a user Message was delivered from, on the user's
    /// behalf, carried from that Prompt; absent for the user's own, and for
    /// every Agent Message and Delegation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<Author>,
}

impl Message {
    /// Whether this Message can be what its Agent answered its Turn with: one
    /// the Agent wrote, with something in it, that no Route passed over. The
    /// last such Message is the Turn's final Message wherever one is read.
    pub fn may_answer_its_turn(&self) -> bool {
        self.role == MessageRole::Agent
            && self.status != MessageStatus::Superseded
            && !self.content.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TranscriptItem {
    Message {
        message_id: MessageId,
    },
    Activity {
        activity_id: ActivityId,
    },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// Live intervention availability from one descendant, without its Approval
/// detail, Questions, Answers, or Decisions. Every ancestor names the
/// immediate child through which it is reached; the revision belongs to the
/// owning descendant Session.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SubagentInterventions {
    pub session_id: SessionId,
    pub via_session_id: SessionId,
    pub revision: SessionRevision,
    pub pending_questionnaires: Vec<QuestionnaireId>,
    pub submitting_questionnaires: Vec<QuestionnaireId>,
    pub pending_approvals: Vec<ApprovalId>,
    pub submitting_approvals: Vec<ApprovalId>,
    /// The Remote the descendant `session_id` lives on, by the name the
    /// Server saying this knows it by; absent for one of that Server's own
    /// (ADR-0095).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// The key fingerprint of the Remote `origin` names, as that Server is
    /// paired with it. Absent with `origin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_fingerprint: Option<String>,
    /// The Remote the immediate child `via_session_id` lives on, where it is
    /// a remote brokered Subagent; absent for one of that Server's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_origin: Option<String>,
}

impl SubagentInterventions {
    /// What waits on the reader in this Subagent's own Session, by kind.
    pub fn waiting(&self) -> Waiting {
        Waiting::counted(
            self.pending_approvals.len(),
            self.pending_questionnaires.len(),
        )
    }

    /// Whether an Intervention of this Subagent still stands open: one
    /// awaiting its reader, or one answered and still being delivered. An
    /// entry stays once a Subagent has had one, with nothing open in it.
    pub fn is_open(&self) -> bool {
        !self.pending_questionnaires.is_empty()
            || !self.submitting_questionnaires.is_empty()
            || !self.pending_approvals.is_empty()
            || !self.submitting_approvals.is_empty()
    }
}

/// What runs a Watch (ADR-0111).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum WatchKind {
    /// The Session's Provider process, which it ends with.
    #[default]
    Provider,
    /// The Server, following a pull request the Session links, however often
    /// it or the Provider restarts.
    PullRequest,
    /// A workflow run followed by the server (ADR-0125).
    WorkflowRun,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

pub const SESSION_WATCHES_PATH: &str = "/v1/sessions/{session_id}/watches";

/// The active server-run watches, including those that are currently quiet.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionWatches {
    pub watches: Vec<ServerWatchSummary>,
    /// The result of asking to watch an attempt that already finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ServerWatchSummary {
    /// Opaque to clients, identifies this registration in this session.
    pub id: String,
    pub kind: WatchKind,
    pub description: String,
    pub status: String,
    pub started_at: SessionTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WatchWorkflowRunRequest {
    pub url: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StopServerWatchRequest {
    pub id: String,
}

/// One Watch holding somewhere in a Session's subtree, as a reader viewing
/// that Session is told what it is Monitoring: one a Provider runs in the
/// words that Provider gave it, since when the Server heard it start, and
/// never stored, since it does not outlive the process that runs it; one the
/// Server runs of a pull request, since it last began to hold.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WatchSummary {
    pub description: String,
    pub started_at: SessionTimestamp,
    /// What runs it: a Provider's, on one told of by a Server that did not
    /// say (added at protocol 145).
    #[serde(default)]
    pub kind: WatchKind,
    /// Whether it is a Subagent's, somewhere beneath the Session told of it,
    /// rather than that Session's own (added at protocol 188): one told of by
    /// a Server that did not say reads as its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subagent: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionSnapshot {
    pub title: String,
    /// Whether the Server is still deriving this Session's initial Title; see
    /// [`SessionSummary::title_pending`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_pending: bool,
    /// The Icon Catalog name standing beside this Session's Title. See
    /// [`SessionSummary::icon`].
    #[serde(default)]
    pub icon: Option<String>,
    pub session: Session,
    pub revision: SessionRevision,
    pub prompts: Vec<Prompt>,
    pub turns: Vec<Turn>,
    pub messages: Vec<Message>,
    pub activities: Vec<Activity>,
    pub transcript: Vec<TranscriptItem>,
    /// What this Session's Subagent subtree consumed, to any depth, and
    /// `None` while it has delegated nothing that reported anything. It is
    /// held apart from the Session's own Turns because only the server can
    /// see across Sessions: a child's Usage lands in the child's own Turns,
    /// and the server rolls it up here so any client reading this Session
    /// states the whole of what its work cost.
    #[serde(default)]
    pub subagent_usage: Option<UsageTotal>,
    /// Authoritative Cost for this Session tree after applying Cost Coverage.
    /// Derived from durable Turn measurements by the owning server.
    #[serde(default)]
    pub total_cost: Option<CostTotal>,
    /// This Session's own Cost: the same Cost Coverage applied to its own
    /// Turns alone, so the Provider's account of its own conversation. A
    /// Claude Session's includes the native Subagents Claude ran inside its
    /// process, since Claude reports no split; a brokered Subagent's is never
    /// in it. Derived beside [`Self::total_cost`] and moved with it.
    #[serde(default)]
    pub own_cost: Option<CostTotal>,
    /// Live Questionnaires and Approvals owned by descendants at any depth.
    #[serde(default)]
    pub subagent_interventions: Vec<SubagentInterventions>,
    /// Answerable Approvals owned by this Session.
    #[serde(default)]
    pub pending_approvals: Vec<ApprovalId>,
    /// Approvals whose accepted Decision is awaiting Provider delivery.
    #[serde(default)]
    pub submitting_approvals: Vec<ApprovalId>,
    /// Revision at which either live Approval list last changed.
    #[serde(default)]
    pub pending_approvals_revision: SessionRevision,
    /// The Watches holding anywhere in this Session's subtree, earliest first —
    /// what the Session is waiting on while it is Monitoring. Derived by the
    /// server beside [`Session::monitoring_since`], so a Session read after a
    /// restart has only those the Server itself runs. Only an open Session needs
    /// them, so they ride the Session's own stream and no listing.
    #[serde(default)]
    pub watches: Vec<WatchSummary>,
    /// How many Subagents beneath this Session, at any depth and on any
    /// Server, work or are Monitoring now: those the Subagent tree's entries
    /// say so of. Derived by the server beside [`Self::watches`], which leave
    /// out those of a Subagent on a Remote, and never stored. None on one told
    /// of by a Server older than protocol 188, which did not count them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub running_subagents: usize,
    /// What the server stores for every Attachment this Session's Prompts
    /// and Messages bind, once each and ordered by id, so a client describes
    /// an Attachment beneath the Message binding it from the snapshot alone.
    /// Never the bytes: a client that wants those fetches them by id.
    #[serde(default)]
    pub attachments: Vec<AttachmentDescriptor>,
    /// The Turn in which this Session's Agent is waiting on its Subagents
    /// through the Broker's `wait_subagents`, while any such call is open —
    /// the latest Turn to have opened one where calls from several Turns are
    /// still open, since a call from a Turn that has settled lingers only
    /// until the Server learns its client has gone. Set and cleared by the
    /// Server, which sees every Provider's calls to the Broker, and never
    /// stored, since no call outlives the process answering it. It moves
    /// neither Working nor Monitoring: read through
    /// [`Self::only_waiting_on_subagents`], it only says what the Working
    /// Indicator's Working is spent on.
    #[serde(default)]
    pub waiting_on_subagents: Option<TurnId>,
    /// The Model the Provider last saw working in the active Turn, held
    /// through the pauses between its calls until evidence contradicts it;
    /// never stored.
    #[serde(default)]
    pub current_model: Option<WorkingModel>,
    /// How many Delegations wait queued for the Session's current work to
    /// end, where it is a brokered Subagent sent them with
    /// `delivery: "queue"`; never stored, since the queue does not outlive
    /// the Server holding it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub queued_delegations: usize,
    /// The issues this Session is about; see
    /// [`SessionSummary::linked_issues`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_issues: Vec<SessionIssueLink>,
    /// The pull requests this Session links; see
    /// [`SessionSummary::linked_pull_requests`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_pull_requests: Vec<SessionPullRequestLink>,
}

impl SessionSnapshot {
    /// Whether the Session's Agent Selection differs from the one the Turn
    /// that last wrote its Prompt Cache ran under, in its Provider, its Model
    /// or any Model Option: a Prompt sent under another may read none of the
    /// cache, since a Provider keys its cache by more than the context — a
    /// change of reasoning effort or thinking, of speed, or of a Routing
    /// Tier, which may route the call to another Model, can leave it cold.
    /// The Selection is compared whole and as chosen, a routing one by its
    /// own name, never with the Model a call actually ran on. `None` where the
    /// Session has no Selection or no cache, or the Turn that wrote it, or
    /// what it ran under, is not known: a caller that spends on the answer
    /// takes that as changed, and one that warns of it as unchanged.
    pub fn selection_changed_since_cache_written(&self) -> Option<bool> {
        let selection = self.session.agent_selection.as_ref()?;
        let written_in = self.session.prompt_cache.as_ref()?.written_in?;
        let written_under = &self
            .turns
            .iter()
            .find(|turn| turn.id == written_in)?
            .agent
            .as_ref()?
            .selection;
        Some(written_under != selection)
    }

    /// The Transcript as it is read, each entry beside its position in
    /// [`Self::transcript`]: in order, but for a Move that waited, which stands
    /// where it settled.
    pub fn transcript_in_reading_order(&self) -> Vec<(usize, &TranscriptItem)> {
        let settled = self
            .activities
            .iter()
            .filter_map(|activity| match activity {
                Activity::Move {
                    id,
                    settled_at: Some(settled_at),
                    ..
                } => Some((*id, *settled_at)),
                _ => None,
            })
            .collect::<HashMap<_, _>>();
        let settled_at = |item: &TranscriptItem| match item {
            TranscriptItem::Activity { activity_id } => settled.get(activity_id).copied(),
            TranscriptItem::Message { .. } => None,
            TranscriptItem::Unknown => None,
        };
        let mut read = Vec::with_capacity(self.transcript.len());
        let mut in_place = self.transcript.iter().enumerate();
        let mut moves = self
            .transcript
            .iter()
            .enumerate()
            .filter_map(|(position, item)| Some((settled_at(item)?, position, item)))
            .collect::<Vec<_>>();
        moves.sort_by_key(|(settled_at, position, _)| (*settled_at, *position));
        let mut moves = moves.into_iter().peekable();
        for (position, item) in &mut in_place {
            while let Some((_, moved, moved_item)) =
                moves.next_if(|(settled_at, _, _)| *settled_at <= position)
            {
                read.push((moved, moved_item));
            }
            if settled_at(item).is_none() {
                read.push((position, item));
            }
        }
        read.extend(moves.map(|(_, moved, moved_item)| (moved, moved_item)));
        read
    }

    /// The descriptor of the Attachment stored under `id`, where this
    /// Session binds it and the server has described it.
    pub fn attachment(&self, id: &AttachmentId) -> Option<&AttachmentDescriptor> {
        self.attachments
            .iter()
            .find(|descriptor| &descriptor.id == id)
    }

    pub fn subagent_questionnaire_count(&self) -> usize {
        self.subagent_interventions
            .iter()
            .map(|entry| entry.pending_questionnaires.len())
            .sum()
    }

    pub fn pending_questionnaires_in_subagent(&self, session_id: SessionId) -> usize {
        self.subagent_interventions
            .iter()
            .filter(|entry| entry.via_session_id == session_id)
            .map(|entry| entry.pending_questionnaires.len())
            .sum()
    }

    pub fn subagent_approval_count(&self) -> usize {
        self.subagent_interventions
            .iter()
            .map(|entry| entry.pending_approvals.len())
            .sum()
    }

    pub fn pending_approvals_in_subagent(&self, session_id: SessionId) -> usize {
        self.subagent_interventions
            .iter()
            .filter(|entry| entry.via_session_id == session_id)
            .map(|entry| entry.pending_approvals.len())
            .sum()
    }

    /// What waits on the reader in the Subagent `session_id` this Session
    /// spawned, and beneath it, by kind.
    pub fn waiting_in_subagent(&self, session_id: SessionId) -> Waiting {
        Waiting::counted(
            self.pending_approvals_in_subagent(session_id),
            self.pending_questionnaires_in_subagent(session_id),
        )
    }

    /// When this Session's uninterrupted Working interval began, using the
    /// server-derived subtree reading carried by the Session itself.
    pub const fn working_since(&self) -> Option<SessionTimestamp> {
        self.session.working_since
    }

    /// When this Session began Monitoring, using the server-derived reading
    /// carried by the Session itself.
    pub const fn monitoring_since(&self) -> Option<SessionTimestamp> {
        self.session.monitoring_since
    }

    /// Whether this Session is Monitoring for its Subagents alone: some of
    /// them run, and no holding Watch is its own.
    pub fn monitors_only_subagents(&self) -> bool {
        self.monitoring_since().is_some()
            && self.running_subagents > 0
            && self.watches.iter().all(|watch| watch.subagent)
    }

    /// Whether the only work open in this Session's current Turn is its
    /// Agent waiting on Subagents: a `wait_subagents` call is open in that
    /// Turn, the Turn still works, and nothing of its own — no Activity and
    /// no streaming Message — is in progress beside the Subagents it waits
    /// on. The Subagent rows are left out because they are what it waits on,
    /// whether spawned through the Broker or by its own Provider, and so is
    /// the Tool Call the Agent's Provider records the `wait_subagents` call
    /// as, because that Tool Call is the wait, not work beside it. Any other
    /// Tool Call still running is the Agent's own work, as a Command is.
    pub fn only_waiting_on_subagents(&self) -> bool {
        let Some(turn_id) = self.waiting_on_subagents else {
            return false;
        };
        let turn_works = self
            .turns
            .iter()
            .any(|turn| turn.id == turn_id && turn.status == TurnStatus::Active);
        let own_work = self.activities.iter().any(|activity| {
            activity.turn_id() == Some(turn_id)
                && !matches!(activity, Activity::Subagent { .. })
                && !activity.is_wait_on_subagents()
                && activity.status() == Some(ActivityStatus::Active)
        }) || self.messages.iter().any(|message| {
            message.turn_id == turn_id && message.status == MessageStatus::Streaming
        });
        turn_works && !own_work
    }

    /// Everything this Session has consumed: its own Turns — failed and
    /// interrupted ones included — and the Subagent subtree rolled up beneath
    /// them. It is the one reading [`SessionSummary::total_usage`] carries,
    /// taken here so a listing and an open Session can never tell a reader
    /// different things about the same spend.
    pub fn total_usage(&self) -> Option<UsageTotal> {
        let mut total = match (UsageTotal::of_turns(&self.turns), self.subagent_usage) {
            (Some(own), Some(delegated)) => Some(own.saturating_add(delegated)),
            (own, delegated) => own.or(delegated),
        };
        if let Some(cost) = self.total_cost {
            let total = total.get_or_insert_with(UsageTotal::default);
            total.cost = Some(cost.cost);
            total.cost_is_partial = cost.is_partial;
        }
        total
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionUpdate {
    pub session_id: SessionId,
    pub revision: SessionRevision,
    pub changes: Vec<SessionChange>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionChange {
    WorkspaceChanged {
        workspace: Workspace,
        checkout: Option<CheckoutAssociation>,
    },
    /// The Session Moved: it works in `execution_directory` from now on,
    /// grouped under the Workspace holding it and associated with the
    /// Worktree it lies in, if any.
    Moved {
        execution_directory: ExecutionDirectory,
        workspace: Workspace,
        checkout: Option<CheckoutAssociation>,
    },
    /// The pending Move `activity_id` records settled: applied, failed, or
    /// given up for another, in the words of `error`. Each end reads as the
    /// Move last found it, and the Session no longer waits on it.
    MoveSettled {
        activity_id: ActivityId,
        status: ActivityStatus,
        from: MoveLocation,
        to: MoveLocation,
        error: Option<String>,
    },
    /// A Prompt still waiting was bound anew to `skill_invocations`, the same
    /// Skills as a Move's destination identifies them.
    PromptSkillsRebound {
        prompt_id: PromptId,
        skill_invocations: Vec<SkillInvocation>,
    },
    TitleChanged {
        title: String,
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        title_pending: bool,
    },
    /// The Session's initial Title derivation finished without changing its
    /// Title text.
    TitlePendingChanged {
        title_pending: bool,
    },
    ContextFillChanged {
        context_fill: Option<ContextFill>,
    },
    /// The Session's Prompt Cache was written afresh, or its Lapse Penalty
    /// forecast again; see [`Session::prompt_cache`].
    PromptCacheChanged {
        prompt_cache: Option<PromptCache>,
    },
    AgentSelectionChanged {
        selection: AgentSelection,
    },
    AgentSelectionAvailabilityChanged {
        availability: ModelAvailability,
    },
    ApprovalPostureChanged {
        approval_posture: Option<SessionApprovalPosture>,
    },
    /// The Session's Issue Links changed: every one it holds now
    /// (ADR-0110).
    LinkedIssuesChanged {
        linked_issues: Vec<SessionIssueLink>,
    },
    /// Descriptors of Attachments a Prompt about to be added binds, carried
    /// ahead of the Prompt so no client ever holds a binding it cannot
    /// describe. A descriptor the Session already carries may arrive again,
    /// and changes nothing when it does.
    AttachmentsDescribed {
        attachments: Vec<AttachmentDescriptor>,
    },
    PromptAdded {
        prompt: Prompt,
    },
    PromptDeliveryChanged {
        prompt_id: PromptId,
        delivery: PromptDelivery,
    },
    PromptStatusChanged {
        prompt_id: PromptId,
        status: PromptStatus,
    },
    /// The Session withdrew a Pending Prompt of its own accord, for the
    /// reason `withdrawal` gives: the Prompt is Cancelled and carries it.
    PromptWithdrawn {
        prompt_id: PromptId,
        withdrawal: PromptWithdrawal,
    },
    /// The Provider of the working Turn `turn_id` refused the Pending steer
    /// `prompt_id`, which waits for that Turn to end and is not asked again
    /// (ADR 0087). The Error saying why stands in the Turn beside it.
    PromptRefused {
        prompt_id: PromptId,
        turn_id: TurnId,
    },
    /// A Turn took a delivered Prompt: the Turn begun for it, or the working
    /// Turn its Agent took it into as a steer. A Prompt a Server older than
    /// ADR 0087 recorded in a Turn as it settled is never taken.
    PromptTaken {
        prompt_id: PromptId,
        taking: PromptTaking,
    },
    TurnAdded {
        turn: Turn,
    },
    TurnAgentChanged {
        turn_id: TurnId,
        agent: AgentIdentity,
    },
    /// Provider-confirmed identity for a Subagent's prompt-less Turn. Unlike
    /// an Agent Selection change, this is observation and is valid only for a
    /// child Session.
    SubagentAgentChanged {
        turn_id: TurnId,
        agent: AgentIdentity,
    },
    TurnUsageChanged {
        turn_id: TurnId,
        usage: Usage,
        cost: Option<Cost>,
        cost_basis: Option<CostBasis>,
        cost_coverage: Option<CostCoverage>,
        cost_is_partial: bool,
        /// Filled by the authoritative store when the change commits.
        cost_recorded_at: Option<SessionTimestamp>,
        /// The reading split by Actual Model, replacing the Turn's Shares
        /// whole: see [`Turn::model_shares`].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        model_shares: Vec<ModelShare>,
    },
    /// Filled by the authoritative store when Provider output commits.
    TurnOutputObserved {
        turn_id: TurnId,
        observed_at: SessionTimestamp,
    },
    /// Live intervention availability in this Session's Subagent subtree,
    /// rolled up whole by the server. It carries the new reading entire rather
    /// than a delta, because a client holding it must never have to reconstruct
    /// a descendant lifecycle it may have joined too late to observe.
    SubagentInterventionsChanged {
        subagent_interventions: Vec<SubagentInterventions>,
    },
    SubagentUsageChanged {
        subagent_usage: Option<UsageTotal>,
    },
    /// The Session's tree Cost or its own Cost moved; both are carried
    /// whole, since one Turn's Cost can move either.
    TotalCostChanged {
        total_cost: Option<CostTotal>,
        own_cost: Option<CostTotal>,
    },
    /// The whole Working reading derived by the server across this Session's
    /// Subagent subtree. It is carried as one value so a client joining an
    /// update stream never has to reconstruct work it did not observe begin.
    SessionWorkingChanged {
        working_since: Option<SessionTimestamp>,
    },
    /// The whole Monitoring reading derived by the server. Like Working it is
    /// never a Provider's or a reader's to set, and a Watch starting or
    /// settling can move it without any Turn moving.
    SessionMonitoringChanged {
        monitoring_since: Option<SessionTimestamp>,
    },
    /// The whole set of Watches live across this Session's subtree, derived
    /// by the server whenever a Watch starts or settles anywhere below it.
    /// Carried entire, like the Monitoring reading it explains, so a client
    /// joining the stream late never has to reconstruct a Watch it did not
    /// see start.
    SessionWatchesChanged {
        watches: Vec<WatchSummary>,
    },
    /// How many Subagents beneath the Session work or are Monitoring now,
    /// derived by the server as any of them begins or stops; see
    /// [`SessionSnapshot::running_subagents`].
    SessionRunningSubagentsChanged {
        running_subagents: usize,
    },
    /// The Turn in which the Session's Agent now waits on its Subagents, or
    /// `None` once no such wait is open: set by the server as a
    /// `wait_subagents` call begins waiting and cleared however it ends.
    /// Like the Watches, it moves without any Turn moving.
    SessionWaitingOnSubagentsChanged {
        waiting_on_subagents: Option<TurnId>,
    },
    /// Evidence of the Model working in this Turn, or its withdrawal.
    CurrentModelChanged {
        turn_id: TurnId,
        model: Option<ModelAttribution>,
    },
    MessageAdded {
        message: Message,
    },
    MessageContentAppended {
        message_id: MessageId,
        content: String,
    },
    /// Provider evidence of the Model that wrote an Agent Message, or its retraction.
    MessageModelChanged {
        message_id: MessageId,
        model: Option<ModelAttribution>,
    },
    MessageTruncated {
        message_id: MessageId,
    },
    MessageCompleted {
        message_id: MessageId,
    },
    /// The Server read the pictures a completed Agent Message names, once,
    /// and says what became of each (ADR-0086).
    MessagePicturesRead {
        message_id: MessageId,
        pictures: Vec<MessagePicture>,
    },
    /// A Route passed a completed Agent Message over for another Model's work.
    MessageSuperseded {
        message_id: MessageId,
    },
    /// One more reported call belonging to an existing Model Calls Activity.
    ModelCallRecorded {
        activity_id: ActivityId,
        model: ModelAttribution,
    },
    QuestionnaireAccepted {
        activity_id: ActivityId,
    },
    QuestionnaireSettled {
        activity_id: ActivityId,
        outcome: QuestionnaireOutcome,
        answer: Option<Answer>,
        /// Who answered or declined the Questionnaire on the user's behalf,
        /// where the user did not.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<Author>,
        /// Filled by the authoritative store when the settling commits.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settled_at: Option<SessionTimestamp>,
    },
    DecisionAccepted {
        activity_id: ActivityId,
    },
    ApprovalSettled {
        activity_id: ActivityId,
        outcome: ApprovalOutcome,
        decision: Option<Decision>,
    },
    ApprovalFollowUpFailed {
        activity_id: ActivityId,
        error: String,
    },
    ActivityAdded {
        activity: Activity,
    },
    CommandOutputAppended {
        activity_id: ActivityId,
        content: String,
    },
    CommandOutputTruncated {
        activity_id: ActivityId,
    },
    CommandStatusChanged {
        activity_id: ActivityId,
        status: ActivityStatus,
        exit_status: Option<i32>,
    },
    FileChangeUpdated {
        activity_id: ActivityId,
        changes: Vec<FileChange>,
    },
    FileChangeStatusChanged {
        activity_id: ActivityId,
        status: ActivityStatus,
    },
    /// What a File Change's Activity says of its diffs, in place of what it
    /// said before: the diffs the Server keeps for it have changed, and a
    /// Client holding them asks again.
    FileChangeDiffSummaryChanged {
        activity_id: ActivityId,
        diff_summary: FileChangeDiffSummary,
    },
    /// A Tool Call's input, rendered once the Provider sent it, in place of
    /// whatever the row held before.
    ToolCallInputChanged {
        activity_id: ActivityId,
        input: String,
        input_truncated: bool,
        /// The file the Tool reads, as its Provider says once the input names
        /// it, in place of whatever the row held before (added at protocol
        /// 125).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read: Option<FileRead>,
    },
    /// Ephemeral live progress shown on an Active Tool Call row (such as
    /// preview browser download and verification progress), replacing any prior
    /// progress text; `None` clears it (added at protocol 147).
    ToolCallProgressChanged {
        activity_id: ActivityId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress: Option<String>,
    },
    ToolCallOutputAppended {
        activity_id: ActivityId,
        content: String,
    },
    ToolCallOutputTruncated {
        activity_id: ActivityId,
    },
    ToolCallStatusChanged {
        activity_id: ActivityId,
        status: ActivityStatus,
        omitted_parts: u32,
        /// What became of each picture part the result returned, kept before
        /// this change is published, so no Client is handed an id it cannot
        /// fetch (ADR-0088). Absent where it returned none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pictures: Vec<PictureOutcome>,
    },
    ReasoningTitleChanged {
        activity_id: ActivityId,
        title: String,
    },
    ReasoningContentAppended {
        activity_id: ActivityId,
        content: String,
    },
    ReasoningContentTruncated {
        activity_id: ActivityId,
    },
    ReasoningStatusChanged {
        activity_id: ActivityId,
        status: ActivityStatus,
        duration_ms: Option<u64>,
    },
    SubagentDescriptionChanged {
        activity_id: ActivityId,
        description: String,
    },
    SubagentModelChanged {
        activity_id: ActivityId,
        model: ModelId,
    },
    SubagentStatusChanged {
        activity_id: ActivityId,
        status: ActivityStatus,
        duration_ms: Option<u64>,
    },
    /// An Active Compaction Settles, carrying its record as it stands once
    /// settled: the Context Fill before and after where known, why it failed
    /// where the Provider said, and the summary it left where the Provider
    /// gave one.
    CompactionSettled {
        activity_id: ActivityId,
        status: ActivityStatus,
        before_tokens: Option<u64>,
        after_tokens: Option<u64>,
        error: Option<String>,
        summary: Option<String>,
        summary_truncated: bool,
    },
    /// A completed Compaction whose Provider reported no Context Fill after
    /// it takes the Session's first reading since it Settled instead, however
    /// long after that reading comes. It never replaces a count already known.
    CompactionAfterMeasured {
        activity_id: ActivityId,
        after_tokens: u64,
    },
    TurnStatusChanged {
        turn_id: TurnId,
        status: TurnStatus,
        /// Stamped by the settle commit itself, so every client settles the
        /// Turn at the moment the server did rather than when it read the
        /// change.
        settled_at: Option<SessionTimestamp>,
    },
    SessionStatusChanged {
        status: SessionStatus,
    },
    /// How many Delegations wait queued for the Session's current work to
    /// end changed: one was queued, began its Turn, or was dropped. Carried
    /// whole.
    QueuedDelegationsChanged {
        queued_delegations: usize,
    },
    /// The Session's Pull Request Links, or what was last read of one,
    /// changed. Carried whole.
    LinkedPullRequestsChanged {
        linked_pull_requests: Vec<SessionPullRequestLink>,
    },
    /// A change of a kind this build was built without, from a Server newer
    /// than it (ADR-0078). It moves nothing a reader holds and is passed
    /// over; a reader that meets one may say the Server is newer and some
    /// things may not show. No Server sends one of its own.
    #[serde(other)]
    Unknown,
}

impl SessionChange {
    /// Whether this is a change this build does not know, passed over.
    pub const fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown)
    }
}

impl SessionUpdate {
    /// Whether this update carries a change this build does not know, which
    /// a reader passes over while the rest lands.
    pub fn skips_a_change(&self) -> bool {
        self.changes.iter().any(SessionChange::is_unknown)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InitialPrompt {
    pub id: PromptId,
    pub text: String,
    pub skill_invocations: Vec<SkillInvocation>,
    /// Explicit issue and pull request references in the user's words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<ReferenceBinding>,
    /// Each Attachment, already uploaded, bound to its label in `text`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentBinding>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CreateSessionRequest {
    #[serde(default)]
    pub preparation_id: Option<PreparationId>,
    pub agent_selection: Option<AgentSelection>,
    pub execution_directory: ExecutionDirectory,
    pub prompt: InitialPrompt,
    /// The identity the Session is to have, where whoever begins it chose
    /// one before asking, so the beginning can be read after — and asked
    /// again — before its answer arrives. A Session the Prompt already began
    /// answers as any retry of the same creation does; an identity another
    /// Session holds, or not the one a Worktree preparation intends, is
    /// refused. Absent, the Server chooses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// An Approval Posture to pin as this Session's override from its first
    /// moment, before its Provider opens. Must belong to the Provider the
    /// Session begins on and be one the Server knows; absent, the Session
    /// begins following its Provider's Setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_posture: Option<ApprovalPosture>,
    /// Issues the Session is started from, linked to it as it is created
    /// (ADR-0110): its first Turn carries what they say ahead of its Prompt,
    /// which itself stays as written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_issues: Vec<IssueLinkRequest>,
    /// The pull requests the Session is begun linked to — the one it was
    /// checked out to work on, say — recorded with it as it is created. The
    /// first Turn of a Session begun on a checked-out pull request carries
    /// what it is about to its Agent, unseen in its Transcript.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_pull_requests: Vec<SessionPullRequestLink>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AdmitPromptRequest {
    pub prompt: InitialPrompt,
    pub delivery: PromptDelivery,
}

/// Whether a Session is being set aside as done for now, or brought back. The
/// intent is carried rather than a toggle so a client that has been looking at
/// a stale listing cannot flip a Session it meant to leave alone.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SettleSessionRequest {
    pub settled: bool,
}

/// The user's own choice of a Session's Icon, by Icon Catalog name. Refused
/// where the Catalog does not carry that name, so a Session never stores an
/// Icon that would only ever draw as absent. Unlike a derived Icon, which only
/// ever fills an absence, a chosen Icon replaces whatever the Session already
/// carried — a user's choice always stands.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SetSessionIconRequest {
    pub icon: String,
}

/// A Title the user wrote for a Session. Folded to one line and trimmed
/// before it stands; refused where nothing is left or more than a Title may
/// carry is. A Title set this way replaces whatever stood, and a derivation
/// still in flight never overwrites it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SetSessionTitleRequest {
    pub title: String,
}

/// Where a Session is asked to Move (CONTEXT.md: Move). It names the
/// destination alone: the Session it Moves is the one the request is sent to.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MoveSessionRequest {
    pub destination: MoveDestination,
}

/// Where a Move takes a Session.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MoveDestination {
    /// A directory that exists on the Session's Server, named as the
    /// Directory Browser's path field names one: relative to the Session's
    /// current Execution Directory, or beginning with `~` for the Server's
    /// home. One that does not exist, is not a directory or cannot be read
    /// is refused before anything changes.
    Directory { path: PathBuf },
    /// A new Managed Worktree of the Repository `directory` lies in, named
    /// as a [`Self::Directory`] path is, made as this asks and named from the
    /// Session's Title. It starts from the commit the Session's Worktree
    /// stands at where the Session works in that Repository, and otherwise
    /// from the one `directory` stands at, which may be a bare Repository's
    /// root. Uncommitted changes stay where they are. A Repository that
    /// cannot make one, and a directory in none, are refused before anything
    /// changes.
    NewWorktree { directory: PathBuf },
}

/// What came of a Move the Session's Server took.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum MoveOutcome {
    /// The Session works in its destination from now on, as its summary
    /// says; its Provider follows at its next Turn.
    Moved {
        session: SessionSummary,
        /// What the Repository would have had run as the new Worktree it Moved
        /// into was made and was not, each in words; see
        /// [`SpawnedWorktree::not_run`] (added at protocol 145).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        not_run: Vec<String>,
    },
    /// The Session already works in its destination, and nothing changed.
    AlreadyThere { session: SessionSummary },
    /// The Session's Provider process is at work, on a Turn of its own, a
    /// native Subagent or a Continuation owed, so the Move waits for that to
    /// settle: its summary names the destination, and its Transcript the Move's
    /// Activity, Active until the Move applies or fails.
    Pending {
        session: SessionSummary,
        /// As [`Self::Moved`] says it (added at protocol 145).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        not_run: Vec<String>,
    },
    /// The Session already works in its destination, and the Move pending
    /// to elsewhere is cancelled.
    PendingCancelled { session: SessionSummary },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// A Move waiting for what the Session's Provider process is running to settle:
/// the Activity recording it, and where it will take the Session (ADR 0059).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PendingMove {
    pub activity_id: ActivityId,
    pub destination: ExecutionDirectory,
    /// The Worktree the destination lies in, where it lies in one, as it was
    /// read when the Move was asked. It references that Worktree exactly, and
    /// none whose root merely contains the destination, as the main Worktree's
    /// contains every Managed Worktree's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<CheckoutId>,
}

/// Whether the Session's Origin would derive a Title proposal for it if
/// asked: as the derivation Setting in force there decides, and only where
/// that Setting has a Provider to derive with.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionTitleProposalOffer {
    pub offered: bool,
}

/// A Title derived anew from a Session's Prompts so far, at the user's
/// asking. Only a proposal: nothing about the Session changes until the user
/// keeps it by setting it as the Title.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionTitleProposal {
    pub title: String,
}

/// The user's own choice of a Workspace's Icon, by Icon Catalog name and the
/// Workspace's identity — carried in the body rather than a URL path segment,
/// since a [`WorkspaceId`]'s inner string may itself contain path characters.
/// Refused where the Catalog does not carry the named Icon, or where this
/// server knows no such Workspace at all. Unlike a derived Icon, which only
/// ever fills an absence, a chosen Icon replaces whatever the Workspace
/// already carried — a user's choice always stands.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SetWorkspaceIconRequest {
    pub workspace_id: WorkspaceId,
    pub icon: String,
}

/// The user's — or a Sidekick's — own Description for a Workspace, by the
/// Workspace's identity, carried in the body for the reason
/// [`SetWorkspaceIconRequest`] carries it there. It is kept as
/// [`one_line_description`] keeps it; text left blank by that clears the
/// Description, so the next Session created in the Workspace may derive one
/// again. Refused where this server cannot tell the Workspace is one of its
/// own, or where the text runs longer than a Description may.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SetWorkspaceDescriptionRequest {
    pub workspace_id: WorkspaceId,
    /// Where the Workspace is presented — its [`Workspace::path`] — for one
    /// this server has begun no Session in and holds nothing of yet, such as
    /// a fresh Landing's. The server resolves it as it resolves any
    /// Workspace, and takes the Workspace as its own only where that
    /// resolution names `workspace_id`.
    #[serde(default)]
    pub path: Option<PathBuf>,
    pub description: String,
}

/// A Clone a Sidekick on a Peer asks of a Serving Server, as
/// `POST /v1/workspaces/clone` takes it: the Repository URL to Clone from,
/// the Workspace Root it goes in where it names one, the directory to make
/// there where it names one, and the branch to check out where it names one —
/// what that Server's own Sidekick's `clone_workspace` takes, and nothing
/// else. The Server Clones it as its own Sidekick's Clone is done, by its own
/// Roots and its own rules, and refuses it — by
/// [`SessionErrorCode::CloneRefused`], or the Sidekick Workspace's own code —
/// in its own words.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CloneWorkspaceRequest {
    pub repository_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

/// What a Clone a Peer's Sidekick asked for answers: the Workspace made, as
/// the Server's own Workspace listing gives it, with the paths it is spelled
/// in, so the Peer names it in the owning Server's own syntax as a listing
/// lets it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ClonedWorkspace {
    pub workspace_paths: WorkspacePaths,
    pub workspace: Workspace,
}

/// Every Workspace a Server knows, as `GET /v1/workspaces` answers — a
/// Peer's request included — with the paths they are spelled in, so a reader
/// on another machine names each in the owning Server's own syntax, as the
/// Session catalog's snapshot lets it name the Workspaces Sessions work in.
/// The Workspaces are its Workspace Registry's entries: those its Sessions
/// work in, most recently worked in first, then the rest, by path. The same
/// listing is pushed on its Session catalog stream (ADR 0052), and its
/// revision says which of the two a Client heard last is the newer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkspaceListing {
    pub revision: WorkspaceListingRevision,
    pub workspace_paths: WorkspacePaths,
    pub workspaces: Vec<Workspace>,
}

/// Where a Workspace listing stands among those its Server gives during one
/// run: the run, told apart from every other by an identity it draws as it
/// starts, and how many times the listing had changed during that run when
/// it was given. Within a run, a listing at a later revision is the newer,
/// and two at the same revision list the same; between runs the count says
/// nothing, so a Client takes the run its Server's Session catalog stream
/// speaks for.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkspaceListingRevision {
    pub run: Uuid,
    pub changes: u64,
}

impl WorkspaceListingRevision {
    /// Whether a listing at this revision is no older than one at `held`:
    /// given during the same run, once the listing had changed as often or
    /// more.
    pub fn is_no_older_than(&self, held: &Self) -> bool {
        self.run == held.run && self.changes >= held.changes
    }
}

/// One Session as its Server holds it, as
/// `GET /v1/sessions/{session_id}/with-summary` answers — a Peer's request
/// included: its snapshot, and the summary its listing reads it by, taken
/// together in one moment. A reader on another machine reads how the Session
/// stands from the same instant as what it says, as this Server's own reads
/// do, so no Turn settling between two requests can set one against the
/// other. A Subagent's Session, which no listing carries, has its summary
/// too.
/// The tree a Session belongs to, as one reading at one moment gives it, cut
/// to what follows the work done in it: each Session's Turns — with the first
/// Message of each, saying who opened it, and nothing it said — its Prompts
/// and the Turns that took them, its rows leading into Subagents, and its
/// Questionnaires and Approvals with when each was asked and how it stands.
/// Nothing anyone wrote in it is carried, so it is small however long the
/// work ran; what a Peer's Server follows its Sidekick's work there by.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionTreeOutline {
    /// When it was read, on the Server's own clock: everything it says
    /// happened at or before that moment, and nothing after.
    pub read_at: SessionTimestamp,
    /// The top-level Session heading the tree first, then each Subagent's
    /// Session beneath it, each after the Session that spawned it.
    pub sessions: Vec<SessionSnapshot>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SnapshotWithSummary {
    pub snapshot: SessionSnapshot,
    pub summary: SessionSummary,
}

/// One report that a Client has a root Session open in its main view. The
/// identity makes transport retries one operation rather than later Views.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ViewSessionRequest {
    pub operation_id: ViewSessionOperationId,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UpdateAgentSelectionRequest {
    pub operation_id: AgentSelectionOperationId,
    pub selection: AgentSelection,
}

/// Pins one Provider-native Approval Posture on a Session, or resets it to
/// follow the current Server Setting when `posture` is absent.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UpdateApprovalPostureRequest {
    pub posture: Option<ApprovalPosture>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum SessionErrorCode {
    InvalidCommand,
    EmptyPrompt,
    InvalidWorkspace,
    /// A chosen Icon named a Catalog entry the Icon Catalog does not carry.
    InvalidIcon,
    /// A set Description runs longer than a Description may.
    InvalidDescription,
    /// A Title a user wrote is blank, or runs longer than a Title may.
    InvalidTitle,
    /// A Title proposal was asked of a Session Shaman derives none for: the
    /// derivation Setting is off, or follows a Session with no Provider.
    TitleProposalWithheld,
    /// A Title proposal's Errand failed, timed out, or answered with nothing
    /// usable.
    TitleProposalFailed,
    SessionNotFound,
    /// The request named a Subagent's Session, which takes no Prompt of its
    /// own, or a native Subagent's, which no Move reaches since it runs in
    /// its parent's Provider process.
    SubagentSession,
    /// The request is one only the Peer that spawned a remote brokered
    /// Subagent may make of it — spawning, following, delegating to, moving
    /// or deleting it — and came from another Peer, or from a Client where
    /// only a Peer spawns one (ADR-0095).
    NotOwningPeer,
    /// A brokered Subagent was not spawned, or not set working again, because
    /// it would pass a cap on how deep brokered Subagents nest or how many
    /// work at once in one tree: the Serving Server's own, or the one the
    /// Peer asking passed on. Nothing of it was made, and nothing waits for
    /// room.
    SubagentCapReached,
    /// The request needs the Session idle — deleting it, or compacting its
    /// context — and it or a Subagent below it is still Working: running a
    /// Turn, owing one to a Prompt it admitted, or waiting on Subagents.
    WorkingSession,
    /// A Compaction was requested of a Session that owes its reader an
    /// Intervention, its own or one of a Subagent below it.
    PendingIntervention,
    /// A Compaction was requested of a Session whose Provider compacts only
    /// when it chooses to.
    CompactionUnsupported,
    /// A Compaction request carried instructions for its summary, and the
    /// Session's Provider takes none.
    CompactionInstructionsUnsupported,
    /// A Context Breakdown was requested of a Session whose Provider
    /// attributes none.
    ContextBreakdownUnsupported,
    /// A Context Breakdown was requested of a Session whose Provider is not
    /// running for it — none has started since Shaman did — or whose
    /// conversation rides another Session's Provider, which cannot single
    /// it out.
    ContextBreakdownUnavailable,
    /// The Provider was asked for a Context Breakdown and gave none.
    ContextBreakdownFailed,
    /// A Usage Metrics query asked for more buckets than one may, or for
    /// buckets out of order or overlapping; or an Insights query's interval
    /// ends before it begins.
    InvalidUsageMetricsQuery,
    PromptConflict,
    PromptNotFound,
    PromptNotPending,
    /// A queued Prompt was to be promoted to steer while a requested
    /// Compaction runs, whose Turn takes no steer; it stays queued.
    CompactionInProgress,
    /// An interrupt found nothing running: no active Turn, and no working
    /// Subagent anywhere below the Session.
    NothingToInterrupt,
    InterruptionFailed,
    QuestionnaireSubmissionFailed,
    DecisionSubmissionFailed,
    /// A per-Subagent stop named a Subagent whose Provider offers none.
    SubagentStopUnsupported,
    /// A Move named a Session whose Provider cannot Move one of its
    /// Sessions, since it fixes the directory a session works in as it opens.
    MoveUnsupported,
    /// An act a Sidekick sent named a Session of the Sidekick Workspace, on
    /// which no Sidekick acts; or a Move named one, or a destination there,
    /// since that Workspace is a Sidekick's identity.
    SidekickWorkspaceSession,
    /// A Clone of a Repository URL was refused, as its message says: no
    /// Workspace Root took it, something stood where it would go, or Git
    /// failed it or ran out of time, leaving nothing behind.
    CloneRefused,
    AgentSelectionOperationConflict,
    AgentSelectionProviderConflict,
    InvalidSkillInvocation,
    /// An upload's bytes are not a PNG, JPEG, GIF, or WebP image whose
    /// header can be read.
    UnsupportedAttachment,
    /// An upload's bytes exceed the per-image cap.
    AttachmentTooLarge,
    /// No stored Attachment has the named id.
    AttachmentNotFound,
    /// A Prompt's Attachment binding names a span outside its text, or a
    /// label the text does not carry at that span.
    InvalidAttachmentBinding,
    /// A Prompt binds more Attachments than one Prompt may carry.
    TooManyAttachments,
    ConfigRootUnavailable,
    ConfigDocumentNotEditable,
    ConfigDocumentWriteFailed,
    ServingListenerFailed,
    InvalidInvite,
    UnsupportedInviteVersion,
    InviteExpired,
    InviteSpent,
    InviteSuperseded,
    InvalidInviteWays,
    /// This Server could not offer to pair back as asked: it has no way to
    /// offer, or the other machine can reach it already.
    PairBackNotOfferable,
    /// No offer to pair back stands under the id asked of.
    OfferNotFound,
    /// An offer to pair back is being redeemed, so its answer cannot change.
    OfferBeingRedeemed,
    InvalidRemoteName,
    RemoteNameConflict,
    RemoteNotFound,
    PeerNotFound,
    PairingConnectionFailed,
    PairingAuthenticationFailed,
    /// The Serving Server refused the Peer as older than it still speaks
    /// with: Shaman on the Peer needs updating. The Pairing stands, and
    /// updating the Peer heals it (ADR-0078).
    PairingPeerBehind,
    /// The Serving Server is older than the redeeming side still speaks
    /// with: Shaman on the Serving Server needs updating. A Serving Server
    /// sends it, refusing what a Peer asks before doing any of it, where it
    /// is below the floor the Peer states; the redeeming side says it itself
    /// where it finds the Serving Server's answer, or its side of the
    /// ceremony, below that floor. The Pairing stands, and updating that
    /// Server heals it (ADR-0078).
    PairingServerBehind,
    /// As many requests await the Remote's answer as this Server asks of it
    /// at once, so this one was not asked; asked again shortly, once some
    /// are answered, it may be.
    RemoteBusy,
    /// The Server holds the Session but could not read what it stored of it.
    SessionUnreadable,
    /// A request carried through a Pairing reached the Server it was for,
    /// and its answer was lost on the way back, so whether what it asked was
    /// done is not known — and it is not asked again anywhere else.
    PairingOutcomeUnknown,
    /// A reading of a Session would answer with more than its asker said it
    /// reads of one answer, so it was not sent.
    ReadingTooLarge,
    /// A Relay's address is not one a Relay is reached at: an `http` or
    /// `https` URL naming a host, with no credentials, query or fragment.
    InvalidRelayAddress,
    /// The Server already holds an entry for the Relay at that address.
    RelayAlreadyAdded,
    RelayNotFound,
    /// A Config Document pins the Relay, so removing it here would only have
    /// it come back: it is taken out of the document first.
    RelayPinned,
    /// The Relay did not answer.
    RelayUnreachable,
    /// The Server and the Relay share no version of the protocol between
    /// them.
    RelayProtocolMismatch,
    /// The Relay refused what the Server asked of it.
    RelayRefused,
    /// The Server has begun no login at the Relay since it started.
    RelayLoginNotFound,
    /// The Server could not store its Relays.
    RelayRecordsUnwritable,
    /// A Serving Server was to be reached through a Relay at which this
    /// Server holds no Login that stands, so it was not asked there; logging
    /// in at that Relay lets it be.
    RelayLoginNeeded,
    /// A Relay would not join this Server to a Serving Server logged in
    /// there under another Account: a Relay joins only Servers whose Logins
    /// stand under one (ADR-0046).
    RelayDifferentAccounts,
    /// A Relay would join no more connections just now for the Account this
    /// Server is logged in under there, which has as many joined at once as
    /// the Relay's operator allows; one ending makes room.
    RelayCapReached,
    /// The Server already Serves through as many Relays as it tells the
    /// Servers paired with it of, so it Serves through no other until it
    /// stops Serving through one.
    RelayServeThroughLimitReached,
    /// The Server could not get its identity key from where it is kept — the
    /// platform credential store did not answer, say — so nothing needing
    /// the key was done; none was made in its place, and the next use tries
    /// again.
    IdentityKeyUnavailable,
    /// The Server's identity, or what its machine allows of it, could not be
    /// read or changed as asked — what records it could not be written, say
    /// — and nothing was changed. The message says why.
    IdentityAdministrationFailed,
    /// Replacing the Server's identity, or starting again without it, ended
    /// every Pairing and Relay Login, but could not then change the key, so
    /// the old one stands. The message says how far it got.
    IdentityPartlyChanged,
    /// The Server a request was for could not be reached: nothing answered
    /// where it was looked for, or the connection to it broke before it
    /// answered. No Server sends it; a Client's transport answers it in the
    /// Server's place, and what was asked may be asked again.
    ServerUnreachable,
    /// The Server an attached Session stream was opened against has been
    /// replaced by another, or nothing is left to name its successor, so
    /// the stream ends rather than carry on against a Server it did not
    /// open on. No Server sends it; a Client's transport answers it.
    ServerReplaced,
    /// The Server answered that it knows no such thing as what was asked of
    /// it, with no Session error saying what was not found: it is older than
    /// what was asked, and updating Shaman there lets it be asked
    /// (ADR-0078). No Server sends it; a Client reads such a not-found so.
    ServerTooOld,
    /// What was asked came from a Client too old to have meant it: one that
    /// read something a newer Server said as a kind it does not know, and
    /// sent that back. Only this command is refused, and its message names
    /// the side to update; the Pairing stands, and everything else the
    /// Client asks is answered (ADR-0091).
    ClientTooOld,
    /// The Peer asking does not hold the Capability what it asked takes:
    /// `required_capability` names it. The Pairing stands, and asking again
    /// is refused again until this Server's user gives it the Capability
    /// (ADR-0106).
    PeerCapabilityRequired,
    /// What the Peer asked would run past how far its work may run on its
    /// own here: `posture_ceiling` says how far that is. The Pairing stands,
    /// and asking again is refused again until it asks for less, or this
    /// Server's user raises it (ADR-0107).
    PeerPostureCeilingExceeded,
    /// A Forge Host could not do what was asked of it: the error's `forge`
    /// says why (ADR-0109).
    ForgeUnavailable,
    /// A Forge's image could not be proxied: its URL is none the Server
    /// fetches, it is not one of the image formats Shaman shows, or it is
    /// larger than one may be. Nothing was asked of the host, or what it
    /// answered was not passed on.
    ForgeMediaRefused,
    /// An Issue Tracker could not do what was asked of it: the error's
    /// `issue` says why (ADR-0110).
    IssueRefused,
    /// A Session asked to link an issue cannot hold Issue Links: it is a
    /// Subagent's, or a Sidekick's own (ADR-0110).
    IssueLinkRefused,
    /// A Saved View named is none the Server keeps.
    SavedViewNotFound,
    /// A pull request could not be resolved against the Repository named,
    /// or was not checked out there: no remote names its repository, the
    /// Worktree has tracked changes or a Session working in it, untracked
    /// files stand in its way, or its branch is checked out where it may not
    /// be. The message says which, and what to do.
    PullRequestCheckoutRefused,
    /// A stacked git action, or the copy written for one, was refused before
    /// anything was done, as its `git_action` says.
    GitActionRefused,
    /// No published visual with the named id belongs to the named Session.
    VisualNotFound,
    /// A published visual's document, still preview, or captured asset exceeds
    /// the published visual size bound (added at protocol 148).
    VisualTooLarge,
    /// A code this reader does not know, from a Server newer than it: what
    /// went wrong is whatever the message beside it says (ADR-0078). No
    /// Server sends it; a reader reads every code it was built without as
    /// this one.
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionError {
    pub code: SessionErrorCode,
    pub message: String,
    /// Why a Remote the request was carried to could not be reached, where
    /// its user can do something about it rather than wait. A reason this
    /// reader does not know reads as none, so the error is still read and
    /// its message shown (ADR-0078).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "known_unreachable_reason"
    )]
    pub unreachable: Option<UnreachableReason>,
    /// Why this Server's identity key, which what was asked needed, could
    /// not be got, and what can be done about it (ADR-0096). One this reader
    /// cannot read reads as none, so the error is still read and its message
    /// shown (ADR-0078).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "readable_identity_problem"
    )]
    pub identity_problem: Option<Box<IdentityKeyProblem>>,
    /// Why a Forge Host could not do what was asked of it, where that is why
    /// the request failed (ADR-0109). One this reader cannot read reads as
    /// none, so the error is still read and its message shown (ADR-0078).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "forge::readable_forge_error"
    )]
    pub forge: Option<Box<ForgeErrorKind>>,
    /// Why an Issue Tracker could not do what was asked of it, where that is
    /// why the request failed (ADR-0110). One this reader cannot read reads
    /// as none, so the error is still read and its message shown (ADR-0078).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "issues::readable_issue_error"
    )]
    pub issue: Option<Box<IssueErrorKind>>,
    /// Why a stacked git action was refused, where that is why the request
    /// failed. One this reader cannot read reads as none, so the error is
    /// still read and its message shown (ADR-0078).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "git_actions::readable_git_action_error"
    )]
    pub git_action: Option<Box<GitActionError>>,
    /// The Capability the Peer asking was refused for want of. One this
    /// reader does not know reads as none, its message standing for it
    /// (ADR-0078).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "grant::known_capability"
    )]
    pub required_capability: Option<PeerCapability>,
    /// How far the Peer asking may have its work run on its own, where it was
    /// refused for asking past it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posture_ceiling: Option<PostureCeiling>,
}

impl SessionError {
    /// The error `message` says under `code`, and nothing more.
    pub fn new(code: SessionErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            unreachable: None,
            identity_problem: None,
            required_capability: None,
            posture_ceiling: None,
            forge: None,
            issue: None,
            git_action: None,
        }
    }

    /// What a Peer asking past the `ceiling` its work is held to is refused
    /// with, `message` saying what it asked too much of.
    pub fn posture_ceiling_exceeded(ceiling: PostureCeiling, message: impl Into<String>) -> Self {
        Self {
            posture_ceiling: Some(ceiling),
            ..Self::new(SessionErrorCode::PeerPostureCeilingExceeded, message)
        }
    }

    /// What a Peer that does not hold `capability` is refused with, asking
    /// for what takes it.
    pub fn capability_required(capability: PeerCapability) -> Self {
        Self {
            required_capability: Some(capability),
            ..Self::new(
                SessionErrorCode::PeerCapabilityRequired,
                capability.refusal(),
            )
        }
    }
}

/// An [`IdentityKeyProblem`] where this reader can read it, and `None` where
/// a newer Server gave one in a shape this reader was built without.
fn readable_identity_problem<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Box<IdentityKeyProblem>>, D::Error> {
    Ok(Option::<serde_json::Value>::deserialize(deserializer)?
        .and_then(|problem| serde_json::from_value(problem).ok()))
}

/// An [`UnreachableReason`] where it is one this reader knows, and `None`
/// where a newer Server gave one this reader was built without.
fn known_unreachable_reason<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<UnreachableReason>, D::Error> {
    Ok(Option::<serde_json::Value>::deserialize(deserializer)?
        .and_then(|reason| serde_json::from_value(reason).ok())
        .filter(|reason| *reason != UnreachableReason::Unknown))
}

impl SessionErrorCode {
    /// The name this code travels under, in a Session error's body and in its
    /// [`SESSION_ERROR_CODE_HEADER`].
    pub fn wire_name(self) -> String {
        match serde_json::to_value(self) {
            Ok(serde_json::Value::String(name)) => name,
            _ => unreachable!("a unit variant serializes as its name"),
        }
    }
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SessionError {}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    Starting,
    Ready,
    Stopping,
    Failed,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ServerIdentity {
    pub instance_id: Uuid,
    pub pid: u32,
    pub protocol_version: u32,
    pub build_identity: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Health {
    pub workspace_paths: WorkspacePaths,
    pub lifecycle: LifecycleState,
    /// The Agent Selection last confirmed here for a Session naming none, as
    /// a Peer confirms one, whatever has become of its Provider since. What
    /// this Server's own user chose on the Landing is no part of Health.
    pub landing_agent_selection: Option<AgentSelection>,
    /// What beginning a Session with no Agent Selection would get right now:
    /// what this Server's own user last chose, where this Server offers it;
    /// or the one last confirmed here, where its Provider is still hosted and
    /// enabled; or the first enabled, available Provider's default. None where
    /// that is none, as where no Provider can serve or the Model Catalog is
    /// not known yet. [`Health::new_session_agent`] reads it.
    pub new_session_agent_selection: Option<AgentSelection>,
    /// Whether a Client has taken this Server's Onboarding, finishing it or
    /// leaving it. A Server's own fact, kept in its storage rather than any
    /// Config Document.
    pub onboarded: bool,
    #[serde(flatten)]
    pub identity: ServerIdentity,
}

impl Health {
    pub fn new(identity: ServerIdentity, lifecycle: LifecycleState) -> Self {
        Self {
            lifecycle,
            workspace_paths: WorkspacePaths::default(),
            landing_agent_selection: None,
            new_session_agent_selection: None,
            onboarded: false,
            identity,
        }
    }

    pub fn with_onboarded(mut self, onboarded: bool) -> Self {
        self.onboarded = onboarded;
        self
    }

    pub fn with_workspace_paths(mut self, workspace_paths: WorkspacePaths) -> Self {
        self.workspace_paths = workspace_paths;
        self
    }

    pub fn with_landing_agent_selection(
        mut self,
        landing_agent_selection: Option<AgentSelection>,
    ) -> Self {
        self.landing_agent_selection = landing_agent_selection;
        self
    }

    pub fn with_new_session_agent_selection(
        mut self,
        new_session_agent_selection: Option<AgentSelection>,
    ) -> Self {
        self.new_session_agent_selection = new_session_agent_selection;
        self
    }

    /// The Agent a Session begun with none would get, as this Server says
    /// it.
    pub fn new_session_agent(&self) -> NewSessionAgent {
        match &self.new_session_agent_selection {
            None => NewSessionAgent::NoAgent,
            Some(selection) => NewSessionAgent::Agent(selection.clone()),
        }
    }
}

/// The Agent a Session begun with none would get, as a Server's [`Health`]
/// says it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NewSessionAgent {
    /// A Session begun now would get none: no Provider can serve, or the
    /// Model Catalog is not known yet.
    NoAgent,
    /// A Session begun now would get this.
    Agent(AgentSelection),
}

impl std::ops::Deref for Health {
    type Target = ServerIdentity;

    fn deref(&self) -> &Self::Target {
        &self.identity
    }
}

impl std::ops::DerefMut for Health {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.identity
    }
}

#[derive(Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
struct HealthWire {
    workspace_paths: WorkspacePaths,
    instance_id: Uuid,
    pid: u32,
    lifecycle: LifecycleState,
    protocol_version: u32,
    build_identity: String,
    #[serde(default)]
    landing_agent_selection: Option<AgentSelection>,
    /// Null where no Provider can serve.
    #[serde(default)]
    new_session_agent_selection: Option<AgentSelection>,
    onboarded: bool,
}

impl<'de> Deserialize<'de> for Health {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = HealthWire::deserialize(deserializer)?;
        Ok(Self::new(
            ServerIdentity {
                instance_id: wire.instance_id,
                pid: wire.pid,
                protocol_version: wire.protocol_version,
                build_identity: wire.build_identity,
            },
            wire.lifecycle,
        )
        .with_landing_agent_selection(wire.landing_agent_selection)
        .with_new_session_agent_selection(wire.new_session_agent_selection)
        .with_onboarded(wire.onboarded)
        .with_workspace_paths(wire.workspace_paths))
    }
}

travels_as!(Health, HealthWire);

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RuntimeDescriptor {
    pub base_url: String,
    pub token: String,
    #[serde(flatten)]
    pub identity: ServerIdentity,
}

impl RuntimeDescriptor {
    pub fn new(base_url: String, token: String, identity: ServerIdentity) -> Self {
        Self {
            base_url,
            token,
            identity,
        }
    }

    pub fn health(&self, lifecycle: LifecycleState) -> Health {
        Health::new(self.identity.clone(), lifecycle)
    }
}

impl std::ops::Deref for RuntimeDescriptor {
    type Target = ServerIdentity;

    fn deref(&self) -> &Self::Target {
        &self.identity
    }
}

impl std::ops::DerefMut for RuntimeDescriptor {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.identity
    }
}

/// How `runtime.json` spells a descriptor. Only a machine's own Clients read
/// it, so it crosses no Pairing and stays strict.
#[derive(Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct RuntimeDescriptorWire {
    base_url: String,
    token: String,
    instance_id: Uuid,
    pid: u32,
    protocol_version: u32,
    build_identity: String,
}

impl<'de> Deserialize<'de> for RuntimeDescriptor {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = RuntimeDescriptorWire::deserialize(deserializer)?;
        Ok(Self::new(
            wire.base_url,
            wire.token,
            ServerIdentity {
                instance_id: wire.instance_id,
                pid: wire.pid,
                protocol_version: wire.protocol_version,
                build_identity: wire.build_identity,
            },
        ))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ShutdownReason {
    Manual,
    Replacement,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ServerShutdown {
    pub instance_id: Uuid,
    pub reason: ShutdownReason,
}

/// A Session joined the catalog, carried to every client listing Sessions
/// whether or not it made the Session itself. It names the Session and no
/// more: what a row draws — a Title, a Workspace, when the work was made —
/// comes with the listing a client asks for in answer, because the catalog
/// carries the changes to a body of work rather than the work itself.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionCreated {
    pub session_id: SessionId,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionDeleted {
    pub session_id: SessionId,
}

/// A Session set aside as done for now, or brought back, carried to a client
/// that may be listing that Session without having it open.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionSettlementChanged {
    pub session_id: SessionId,
    pub settled_at: Option<SessionTimestamp>,
}

/// A Session's uninterrupted subtree Working interval began or ended, carried
/// to a client that may be listing that Session without having it open: what a
/// listing says live work has been running for is only true while someone
/// announces it changing.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionWorkingChanged {
    pub session_id: SessionId,
    pub working_since: Option<SessionTimestamp>,
}

/// A Session began or stopped Monitoring, carried to a client that may be
/// listing that Session without having it open.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionMonitoringChanged {
    pub session_id: SessionId,
    pub monitoring_since: Option<SessionTimestamp>,
}

/// The owning Server's current reading of one Worktree, carried independently
/// of whether any listing surface is open.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckoutStateChanged {
    pub checkout_id: CheckoutId,
    pub checkout_state: Option<CheckoutSummary>,
}

/// A Session's complete Standing input, carried to a client that may be
/// listing that Session without having it open.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionStandingInputsChanged {
    pub session_id: SessionId,
    pub inputs: SessionStandingInputs,
}

/// A Session's total Usage — its own Turns and its Subagent subtree together
/// — as the server rolled it up, carried to a client that may be listing that
/// Session without having it open.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionUsageChanged {
    pub session_id: SessionId,
    pub total_usage: Option<UsageTotal>,
    pub own_cost: Option<CostTotal>,
}

/// A Session's Title — and the Icon beside it — as a derivation left them,
/// carried to a client that may be listing that Session without having it open.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionTitleChanged {
    pub session_id: SessionId,
    pub title: String,
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_pending: bool,
}

/// A Session's initial Title derivation settled without changing the Title
/// itself, carried on the catalog stream so every client clears its
/// initialising placeholder.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionTitlePendingChanged {
    pub session_id: SessionId,
    pub title_pending: bool,
}

/// A Session's Issue Links as they stand after a change, carried to every
/// client listing it (ADR-0110).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionLinkedIssuesChanged {
    pub session_id: SessionId,
    pub linked_issues: Vec<SessionIssueLink>,
}

/// A Workspace's Icon as a derivation — or, later, a choice — left it, carried
/// to every client that may list a Session rooted there without having any of
/// them open.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkspaceIconChanged {
    pub workspace_id: WorkspaceId,
    pub icon: Option<String>,
}

/// A Workspace's Description as a derivation, a setting, or a clearing left
/// it, carried to every client the way [`WorkspaceIconChanged`] is.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkspaceDescriptionChanged {
    pub workspace_id: WorkspaceId,
    pub description: Option<WorkspaceDescription>,
}

#[cfg(test)]
mod wsl_wire_tests {
    use super::*;

    #[test]
    fn way_wsl_roundtrips_and_displays_human_readably() {
        let way = Way::Wsl { port: 0x5348_0042 };
        let json = serde_json::to_value(&way).expect("Way::Wsl encodes");
        assert_eq!(
            json,
            serde_json::json!({ "wsl": { "port": 0x5348_0042u32 } })
        );
        let decoded: Way = serde_json::from_value(json).expect("Way::Wsl decodes");
        assert_eq!(decoded, way);
        assert_eq!(way.to_string(), format!("WSL vsock {}", 0x5348_0042u32));

        let future: Way =
            serde_json::from_value(serde_json::json!({ "future_transport": { "id": 7 } }))
                .expect("unknown Way variant reads as Unknown");
        assert_eq!(future, Way::Unknown);
    }

    #[test]
    fn unreachable_reason_wsl_variants_roundtrip_and_tolerate_unknown() {
        let cases = [
            (
                UnreachableReason::WslDistroMissing {
                    distro: "Ubuntu".to_owned(),
                },
                serde_json::json!({ "reason": "wsl_distro_missing", "distro": "Ubuntu" }),
            ),
            (
                UnreachableReason::WslServerStopped {
                    distro: "Ubuntu".to_owned(),
                },
                serde_json::json!({ "reason": "wsl_server_stopped", "distro": "Ubuntu" }),
            ),
            (
                UnreachableReason::WslDistroStopped {
                    distro: "Debian".to_owned(),
                },
                serde_json::json!({ "reason": "wsl_distro_stopped", "distro": "Debian" }),
            ),
            (
                UnreachableReason::WslUnavailable {
                    detail: "WSL is not installed".to_owned(),
                },
                serde_json::json!({
                    "reason": "wsl_unavailable",
                    "detail": "WSL is not installed",
                }),
            ),
        ];
        for (variant, expected_json) in cases {
            let encoded = serde_json::to_value(&variant).expect("UnreachableReason encodes");
            assert_eq!(encoded, expected_json);
            let decoded: UnreachableReason =
                serde_json::from_value(encoded).expect("UnreachableReason decodes");
            assert_eq!(decoded, variant);
        }

        let future: UnreachableReason = serde_json::from_value(serde_json::json!({
            "reason": "wsl_future_condition",
            "extra": true,
        }))
        .expect("unknown UnreachableReason reads as Unknown");
        assert_eq!(future, UnreachableReason::Unknown);
    }
}
